// SPDX-License-Identifier: GPL-3.0-or-later
//! Subscriptions and feed refresh (03). Refresh writes only `cache.db`; listening state in
//! `userdata.db` is never touched by it (L2).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{OptionalExtension, params};

use crate::artwork::{ArtworkError, Stored, file_name, store};
use crate::db::{Db, DbError};
use crate::download::{self, DownloadError, Pace, PartInfo};
use crate::feed::{self, FeedError, ParsedFeed};
use crate::net::{Fetched, Http, NetError, Validators};
use crate::policy::{EpisodeInfo, EpisodeOrder, effective_order, in_order, next_episode};
use crate::stream::{Cancel, End, Frontier, PartFileSource};

/// A fetched feed (parsed, validators, URL), or why it isn't one and the feed a web page
/// names.
type FeedOrPage = Result<(ParsedFeed, Validators, String), (FeedError, Option<String>)>;

mod housekeeping;
mod smart_skip;
pub use housekeeping::{DownloadSettings, DownloadStatus, PlanReport};
pub use smart_skip::PodcastSkip;

/// `subscription.id`.
pub type SubscriptionId = i64;

/// Why a library operation failed. The message is safe to show to the user.
#[derive(Debug, thiserror::Error)]
pub enum LibraryError {
    #[error(transparent)]
    Net(#[from] NetError),
    #[error(transparent)]
    Feed(#[from] FeedError),
    #[error(transparent)]
    Db(#[from] DbError),
    #[error(transparent)]
    Download(#[from] DownloadError),
    #[error(transparent)]
    Artwork(#[from] ArtworkError),
    #[error("no such podcast")]
    NotFound,
}

impl From<rusqlite::Error> for LibraryError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(e.into())
    }
}

/// What a refresh found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refreshed {
    /// The server said nothing changed (304).
    NotModified,
    Updated {
        new_episodes: usize,
    },
}

/// What refreshing every podcast did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RefreshReport {
    /// Podcasts whose feed changed.
    pub updated: usize,
    pub new_episodes: usize,
    /// Podcasts that couldn't be refreshed, with the reason (safe to show).
    pub failed: Vec<(SubscriptionId, String)>,
}

/// Feeds refreshed at the same time (03).
const REFRESH_CONCURRENCY: usize = 4;

/// Downloads at the same time, and attempts per download before it counts as failed (04).
const DOWNLOAD_CONCURRENCY: usize = 2;
const DOWNLOAD_ATTEMPTS: u32 = 3;

/// Wait before the second attempt; doubled for each one after.
const RETRY_BASE: std::time::Duration = if cfg!(test) {
    std::time::Duration::from_millis(5)
} else {
    std::time::Duration::from_secs(2)
};

/// A playback download on mobile data stops reading this far ahead of the reader, in
/// seconds of audio, and reads again when the reader is this close (D27).
const PACE_AHEAD_S: u64 = if cfg!(test) { 2 } else { 300 };
const PACE_RESUME_S: u64 = if cfg!(test) { 1 } else { 240 };
/// A waiting download with no reader for this long ends (the player moved on).
const PACE_ALONE: std::time::Duration = if cfg!(test) {
    std::time::Duration::from_millis(100)
} else {
    std::time::Duration::from_secs(5)
};

/// Bytes per second of audio, to turn [`PACE_AHEAD_S`] into bytes: from the file's size
/// and the feed's duration, within 64–320 kbit/s; 128 kbit/s without them.
fn bytes_per_s(total: Option<u64>, duration_ms: Option<i64>) -> u64 {
    match (total, duration_ms.and_then(|d| u64::try_from(d).ok())) {
        (Some(t), Some(d)) if d >= 1000 => (t.saturating_mul(1000) / d).clamp(8_000, 40_000),
        _ => 16_000,
    }
}

/// Paces a playback download on mobile data (D27): it stays a few minutes ahead of the
/// furthest reader, so a short listen doesn't fetch the whole episode. Waiting keeps the
/// connection; asking the server again could bring a different file (D55).
struct Pacer<'a> {
    /// A playback download (others run at full speed).
    playback: bool,
    episode: i64,
    library: &'a Library,
    frontier: &'a Frontier,
    duration_ms: Option<i64>,
    waiting: bool,
    alone_since: Option<std::time::Instant>,
}

impl<'a> Pacer<'a> {
    fn new(
        playback: bool,
        episode: i64,
        library: &'a Library,
        frontier: &'a Frontier,
        duration_ms: Option<i64>,
    ) -> Self {
        Self {
            playback,
            episode,
            library,
            frontier,
            duration_ms,
            waiting: false,
            alone_since: None,
        }
    }

    /// Paced now: a playback download, on mobile data, that nobody wants whole now.
    fn paced(&self) -> bool {
        self.playback
            && self.library.metered.load(Ordering::Relaxed)
            && !self
                .library
                .full_speed
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key(&self.episode)
    }

    fn pace(&mut self, written: u64) -> Pace {
        let s = self.frontier.snapshot();
        // The rate from the file's size as the response gave it.
        let rate = bytes_per_s(s.total, self.duration_ms);
        let read = s.furthest_read().unwrap_or(0);
        let reach = if self.waiting {
            PACE_RESUME_S
        } else {
            PACE_AHEAD_S
        };
        if !self.paced() || written <= read + reach * rate {
            self.waiting = false;
            self.alone_since = None;
            return Pace::Go;
        }
        self.waiting = true;
        if s.readers() > 0 {
            self.alone_since = None;
            return Pace::Wait;
        }
        let since = *self.alone_since.get_or_insert_with(std::time::Instant::now);
        if since.elapsed() >= PACE_ALONE {
            Pace::Stop
        } else {
            Pace::Wait
        }
    }
}

/// Marks an episode as wanted whole now while it lives: pacing is off for it (a tapped or
/// automatic download of an episode that's also playing).
struct FullSpeed<'a> {
    library: &'a Library,
    episode: i64,
}

impl<'a> FullSpeed<'a> {
    fn new(library: &'a Library, episode: i64) -> Self {
        *library
            .full_speed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(episode)
            .or_default() += 1;
        Self { library, episode }
    }
}

impl Drop for FullSpeed<'_> {
    fn drop(&mut self) {
        let mut map = self
            .library
            .full_speed
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(n) = map.get_mut(&self.episode) {
            *n -= 1;
            if *n == 0 {
                map.remove(&self.episode);
            }
        }
    }
}

/// What a download needs from an episode's row.
struct DownloadRow {
    url: String,
    state: String,
    path: Option<String>,
    known: PartInfo,
    duration_ms: Option<i64>,
}

/// An episode in a [`Listing`], with its podcast's title.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub id: i64,
    pub title: String,
    pub podcast_title: String,
    /// Unix seconds.
    pub published_at: Option<i64>,
    pub duration_ms: Option<i64>,
    /// Where listening stopped; 0 if never started.
    pub position_ms: u64,
}

/// Lists of episodes across podcasts (the browse tree, 05).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listing {
    /// Started and not played, most recently listened first.
    InProgress,
    /// Published within the `new` window ([`NewList::days`], D83), never listened to and not
    /// played, newest first (D66).
    New,
}

/// A podcast's feed read without subscribing: search's details view (06).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    pub title: String,
    pub author: Option<String>,
    /// Plain text (feeds put HTML here).
    pub description: Option<String>,
    pub artwork_url: Option<String>,
    /// The newest episodes, newest first.
    pub episodes: Vec<PreviewEpisode>,
}

/// An episode in a [`Preview`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewEpisode {
    pub title: String,
    /// Unix seconds.
    pub published_at: Option<i64>,
    pub duration_ms: Option<i64>,
}

/// What an episode's details page shows (D67).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeDetails {
    pub id: i64,
    pub podcast: SubscriptionId,
    pub podcast_title: String,
    pub title: String,
    /// Plain text (feeds put HTML here).
    pub description: Option<String>,
    /// Unix seconds.
    pub published_at: Option<i64>,
    pub duration_ms: Option<i64>,
    pub download: DownloadState,
    pub position_ms: u64,
    pub played: bool,
}

/// How recent an episode is to count as new, by default (D66).
pub const NEW_DAYS: i64 = 14;

/// The `new` list's settings (D83): how many it shows, and how recent counts as new.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewList {
    pub count: u32,
    pub days: u32,
}

impl Default for NewList {
    /// 30 episodes from the last 14 days (D66, D73).
    fn default() -> Self {
        Self {
            count: 30,
            days: NEW_DAYS.unsigned_abs().try_into().unwrap_or(14),
        }
    }
}

/// A podcast in the library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Podcast {
    pub id: SubscriptionId,
    pub feed_url: String,
    /// Empty until the first successful fetch fills the cache.
    pub title: String,
    /// Its episodes on the `new` list (D70): what the podcasts page marks as new.
    pub new_episodes: u32,
    /// Its episodes in progress (D87): started and not played.
    pub in_progress: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeSummary {
    pub id: i64,
    pub guid: String,
    pub title: String,
    pub published_at: Option<i64>,
    pub duration_ms: Option<i64>,
    pub enclosure_url: String,
    pub download: DownloadState,
    /// Where listening stopped; 0 if never started.
    pub position_ms: u64,
    pub played: bool,
}

/// An episode with a download, for the downloads view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Downloaded {
    pub id: i64,
    pub title: String,
    pub podcast_title: String,
    pub download: DownloadState,
    /// The file's length once known (the server's total).
    pub bytes: Option<u64>,
    /// How much of an unfinished download (partial or failed) is on the device.
    pub on_disk: Option<u64>,
    /// Where listening stopped; 0 if never started.
    pub position_ms: u64,
}

/// The episode played last, for playback resumption (05).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastPlayed {
    pub episode: i64,
    pub title: String,
    pub podcast_title: String,
    pub position_ms: u64,
}

/// `cache.episode.download_state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadState {
    None,
    Queued,
    /// Started; may be running or waiting for a resume.
    Partial,
    Complete,
    Failed,
}

impl DownloadState {
    fn from_stored(s: &str) -> Self {
        match s {
            "queued" => Self::Queued,
            "partial" => Self::Partial,
            "complete" => Self::Complete,
            "failed" => Self::Failed,
            _ => Self::None,
        }
    }
}

/// The podcast library: databases plus the network.
#[derive(Debug)]
pub struct Library {
    db: Mutex<Db>,
    http: Http,
    /// Where episode files go (the app's downloads dir).
    downloads: PathBuf,
    /// Where artwork goes (in the app's data dir; never backed up).
    artwork: PathBuf,
    /// Artwork fetched and decoded at once: decoding a large original takes memory.
    artwork_slots: tokio::sync::Semaphore,
    /// A lock per artwork URL: one fetch and store at a time for it.
    artwork_locks: Mutex<std::collections::HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    download_slots: tokio::sync::Semaphore,
    /// A lock per episode being downloaded (or done; they're small and few).
    downloading: Mutex<std::collections::HashMap<i64, Arc<tokio::sync::Mutex<()>>>>,
    /// Each download's progress, for streaming readers (D23).
    frontiers: Mutex<std::collections::HashMap<i64, Arc<Frontier>>>,
    /// Search results' artwork this session (D65): url → its files in the scratch folder.
    search_artwork: Mutex<std::collections::HashMap<String, Stored>>,
    /// The network is metered (mobile data): playback downloads are paced (D27).
    metered: AtomicBool,
    /// Episodes a non-playback download wants whole now: not paced (count per episode).
    full_speed: Mutex<std::collections::HashMap<i64, usize>>,
}

/// Artwork fetched and decoded at once.
const ARTWORK_CONCURRENCY: usize = 2;
/// Artwork that couldn't be fetched or read isn't tried again for this long.
const ARTWORK_RETRY_AFTER_S: i64 = 24 * 60 * 60;

/// Ends a download's frontier as failed if its writer stops before the end (its task was
/// aborted), so readers and progress don't wait on a download that isn't running.
struct StoppedOnDrop<'a> {
    frontier: &'a Frontier,
    armed: bool,
}

impl Drop for StoppedOnDrop<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.frontier
                .finish(End::Failed("the download stopped".into()));
        }
    }
}

/// SQL for "in progress" (05, D87): started and not played. Over `s` (`episode_state`).
const IN_PROGRESS: &str = "coalesce(s.played, 0) = 0 AND coalesce(s.position_ms, 0) > 0";

/// SQL for "on the `new` list" (D66, D67): not played, never listened to, published (or,
/// undated, first seen) within the last `days`. Over `e` (episode) and `s` (`episode_state`).
fn new_filter(days: u32) -> String {
    // An integer of our own: no injection.
    format!(
        "coalesce(s.played, 0) = 0 AND s.last_listened_at IS NULL
         AND coalesce(e.published_at, e.first_seen_at) >= {}",
        now() - i64::from(days) * 86_400
    )
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

impl Library {
    /// A library on `db`, downloading into `downloads` (created when needed).
    #[must_use]
    pub fn new(db: Db, http: Http, downloads: PathBuf, artwork: PathBuf) -> Self {
        Self {
            db: Mutex::new(db),
            http,
            downloads,
            artwork,
            artwork_slots: tokio::sync::Semaphore::new(ARTWORK_CONCURRENCY),
            artwork_locks: Mutex::new(std::collections::HashMap::new()),
            download_slots: tokio::sync::Semaphore::new(DOWNLOAD_CONCURRENCY),
            downloading: Mutex::new(std::collections::HashMap::new()),
            frontiers: Mutex::new(std::collections::HashMap::new()),
            search_artwork: Mutex::new(std::collections::HashMap::new()),
            metered: AtomicBool::new(false),
            full_speed: Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// Whether the network is metered (from Android): playback downloads are paced (D27).
    pub fn set_metered(&self, metered: bool) {
        self.metered.store(metered, Ordering::Relaxed);
    }

    /// Downloads an episode (04): into `<id>.part`, resumed with `If-Range` across attempts
    /// and restarts, then renamed to its final name and recorded as complete. Already
    /// downloaded: returns its file at once. At most two run at a time; three attempts,
    /// then the episode is marked `failed` (the partial file stays for a later resume).
    ///
    /// # Errors
    /// [`LibraryError`] if the episode doesn't exist, the download fails, or the database
    /// fails.
    pub async fn download(&self, episode: i64) -> Result<PathBuf, LibraryError> {
        self.download_with(episode, false).await
    }

    /// [`Library::download`] for an episode being played: it starts at once, outside the
    /// two-download limit (02: playback's download has top priority).
    ///
    /// # Errors
    /// As [`Library::download`].
    pub async fn download_for_playback(&self, episode: i64) -> Result<PathBuf, LibraryError> {
        self.download_with(episode, true).await
    }

    async fn download_with(&self, episode: i64, priority: bool) -> Result<PathBuf, LibraryError> {
        let frontier = self.frontier(episode);
        // Wanted whole: a playback download of it holding the writer stops pacing.
        let _full = (!priority).then(|| FullSpeed::new(self, episode));
        let result = self.download_inner(episode, priority, &frontier).await;
        if let Err(e) = &result {
            // Every failure ends the stream, also the early ones (no file, no database).
            frontier.finish(End::Failed(e.to_string()));
        }
        result
    }

    /// Fetches into `part` (04): up to [`DOWNLOAD_ATTEMPTS`] tries with backoff, paced on
    /// mobile data (D27). A final failure marks the episode `failed`. `known` follows the response that began the file.
    async fn fetch_attempts(
        &self,
        episode: i64,
        url: &str,
        part: &Path,
        known: &mut PartInfo,
        frontier: &Frontier,
        pacer: &mut Pacer<'_>,
    ) -> Result<u64, LibraryError> {
        let mut attempt = 0;
        loop {
            let mut started = None;
            let result = download::fetch(
                &self.http,
                url,
                part,
                known,
                |info| {
                    // Stored before any byte is written, so a resume after a crash is checked
                    // against the response that began the file; if it can't be, stop.
                    self.set_download(episode, "partial", Some(part), info)
                        .map_err(|e| DownloadError::Record(e.to_string()))?;
                    frontier.restart(info.total);
                    started = Some(info.clone());
                    Ok(())
                },
                |written| frontier.progress(written),
                |written| pacer.pace(written),
            )
            .await;
            if let Some(info) = started {
                *known = info;
            }
            match result {
                Ok(bytes) => return Ok(bytes),
                // Ended while waiting with no reader: not a failure, the `.part` stays.
                Err(DownloadError::Paused) => return Err(DownloadError::Paused.into()),
                // A web page won't turn into the episode: no point trying again.
                Err(_)
                    if attempt + 1 < DOWNLOAD_ATTEMPTS
                        && !matches!(result, Err(DownloadError::NotAudio)) =>
                {
                    tokio::time::sleep(RETRY_BASE * 2_u32.pow(attempt)).await;
                    attempt += 1;
                }
                Err(e) => {
                    self.set_download(episode, "failed", Some(part), known)?;
                    return Err(e.into());
                }
            }
        }
    }

    async fn download_inner(
        &self,
        episode: i64,
        priority: bool,
        frontier: &Frontier,
    ) -> Result<PathBuf, LibraryError> {
        let (_slot, _writer) = self.writer(episode, priority).await?;
        let row = self.download_row(episode)?;
        let (url, state, path, mut known) = (row.url, row.state, row.path, row.known);
        if let (true, Some(p)) = (state == "complete", path.as_deref())
            && Path::new(p).exists()
        {
            return Ok(PathBuf::from(p));
        }
        tokio::fs::create_dir_all(&self.downloads)
            .await
            .map_err(DownloadError::from)?;
        let part = self.downloads.join(format!("{episode}.part"));
        if !matches!(state.as_str(), "partial" | "failed") {
            known = PartInfo::default();
        }
        self.set_download(episode, "partial", Some(&part), &known)?;
        frontier.begin();
        frontier.set_total(known.total);
        // The writer's task stopped (aborted) before the end: readers learn it isn't running.
        let mut stopped = StoppedOnDrop {
            frontier,
            armed: true,
        };
        let finish = |end: End| frontier.finish(end);
        let mut pacer = Pacer::new(priority, episode, self, frontier, row.duration_ms);
        let bytes = self
            .fetch_attempts(episode, &url, &part, &mut known, frontier, &mut pacer)
            .await?;
        // From here every path ends the frontier itself.
        stopped.armed = false;
        let file = self
            .downloads
            .join(format!("{episode}.{}", extension(&url)));
        if let Err(e) = tokio::fs::rename(&part, &file).await {
            // The `.part` stays, whole: the next call completes it without a request.
            // Readers that opened it can finish it.
            finish(End::Complete);
            self.set_download(episode, "failed", Some(&part), &known)?;
            return Err(DownloadError::from(e).into());
        }
        let recorded = self.with_db(|db| {
            db.conn().execute(
                "UPDATE cache.episode SET download_state = 'complete', file_path = ?2,
                   file_bytes = ?3, downloaded_at = ?4 WHERE id = ?1",
                params![
                    episode,
                    file.to_string_lossy(),
                    i64::try_from(bytes).unwrap_or(i64::MAX),
                    now()
                ],
            )
        });
        // Readers that opened the `.part` keep reading it (renaming doesn't close files).
        finish(End::Complete);
        match recorded {
            Err(e) => {
                // Put the file back where the database says it is, so it isn't fetched again.
                let _ = tokio::fs::rename(&file, &part).await;
                Err(e.into())
            }
            // Unsubscribed while it downloaded: nothing refers to the file any more.
            Ok(0) => {
                let _ = tokio::fs::remove_file(&file).await;
                Err(LibraryError::NotFound)
            }
            Ok(_) => Ok(file),
        }
    }

    /// The right to write `episode`'s download: a slot (not for playback, which skips the
    /// queue), then the episode's writer lock (D23: one writer per `.part`; a second caller
    /// waits, then sees what the first did). In that order, so a download queued for a slot
    /// never holds the lock that playing the episode needs.
    ///
    /// # Errors
    /// If the database fails (marking it queued).
    async fn writer(
        &self,
        episode: i64,
        priority: bool,
    ) -> Result<
        (
            Option<tokio::sync::SemaphorePermit<'_>>,
            tokio::sync::OwnedMutexGuard<()>,
        ),
        LibraryError,
    > {
        let slot = if priority {
            None
        } else {
            // Waiting for a slot: listed as queued (only one not started: a partial or
            // failed download keeps its state, and with it its resume info).
            self.with_db(|db| {
                db.conn().execute(
                    "UPDATE cache.episode SET download_state = 'queued'
                     WHERE id = ?1 AND download_state = 'none'",
                    [episode],
                )
            })?;
            // Never closed, so acquiring only waits.
            self.download_slots.acquire().await.ok()
        };
        let lock = Arc::clone(
            self.downloading
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(episode)
                .or_default(),
        );
        Ok((slot, lock.lock_owned().await))
    }

    /// A tapped or automatic download of `episode` is under way, or waiting for a slot.
    #[must_use]
    pub fn download_pending(&self, episode: i64) -> bool {
        self.full_speed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(&episode)
    }

    /// Something (the player) is reading `episode`'s download as it grows.
    fn download_read(&self, episode: i64) -> bool {
        self.frontiers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&episode)
            .is_some_and(|f| f.snapshot().readers() > 0)
    }

    /// The download progress of `episode`, shared with readers.
    #[must_use]
    pub fn frontier(&self, episode: i64) -> Arc<Frontier> {
        Arc::clone(
            self.frontiers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(episode)
                .or_default(),
        )
    }

    /// Every episode with a download: those under way (queued, partial, failed) first, latest
    /// added first, then the finished ones, newest first.
    ///
    /// # Errors
    /// If the database fails.
    pub fn downloads(&self) -> Result<Vec<Downloaded>, LibraryError> {
        self.with_db(|db| {
            let conn = db.conn();
            let mut stmt = conn.prepare(
                "SELECT e.id, e.title, coalesce(nullif(f.title, ''), sub.feed_url),
                        e.download_state, e.file_bytes, coalesce(s.position_ms, 0),
                        e.file_path
                 FROM cache.episode e
                 JOIN subscription sub ON sub.id = e.subscription_id
                 LEFT JOIN cache.feed f ON f.subscription_id = e.subscription_id
                 LEFT JOIN episode_state s
                   ON s.subscription_id = e.subscription_id AND s.guid = e.guid
                 WHERE e.download_state != 'none'
                 ORDER BY e.download_state = 'complete', e.downloaded_at DESC, e.id DESC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    Downloaded {
                        id: r.get(0)?,
                        title: r.get(1)?,
                        podcast_title: r.get(2)?,
                        download: DownloadState::from_stored(&r.get::<_, String>(3)?),
                        bytes: r
                            .get::<_, Option<i64>>(4)?
                            .and_then(|n| u64::try_from(n).ok()),
                        on_disk: None,
                        position_ms: u64::try_from(r.get::<_, i64>(5)?).unwrap_or(0),
                    },
                    r.get::<_, Option<String>>(6)?,
                ))
            })?;
            rows.collect::<Result<Vec<_>, _>>()
        })?
        .into_iter()
        // Read outside the database lock: a file's size, for an unfinished one.
        .map(|(mut d, path)| {
            if matches!(d.download, DownloadState::Partial | DownloadState::Failed) {
                d.on_disk = path
                    .and_then(|p| std::fs::metadata(p).ok())
                    .map(|m| m.len());
            }
            Ok(d)
        })
        .collect()
    }

    /// How far a download of `episode` has got: bytes on disk, and the total if known.
    /// `None` when it isn't known to the library (never started this run), or has ended
    /// (finished, failed, or its task stopped). A reader waiting for it makes it known,
    /// at 0 bytes, just before it starts.
    #[must_use]
    pub fn download_progress(&self, episode: i64) -> Option<(u64, Option<u64>)> {
        let frontier = self
            .frontiers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&episode)
            .cloned()?;
        let state = frontier.snapshot();
        state.end.is_none().then_some((state.written, state.total))
    }

    /// Something to decode `episode` from: its file when downloaded, else a reader behind
    /// its download (which the caller starts with [`Library::download`]; D23). `cancel`
    /// stops the reader's waits.
    ///
    /// # Errors
    /// If the episode doesn't exist, its file can't be opened, or the database fails.
    pub fn source(
        &self,
        episode: i64,
        cancel: Cancel,
    ) -> Result<Box<dyn symphonia_core::io::MediaSource>, LibraryError> {
        self.open_source(episode, cancel, false)
    }

    /// Like [`Library::source`], for silence analysis (10): behind a download it follows
    /// the player's reader, without counting for pacing, and fails once nobody listens.
    ///
    /// # Errors
    /// As [`Library::source`].
    pub fn follow_source(
        &self,
        episode: i64,
        cancel: Cancel,
    ) -> Result<Box<dyn symphonia_core::io::MediaSource>, LibraryError> {
        self.open_source(episode, cancel, true)
    }

    fn open_source(
        &self,
        episode: i64,
        cancel: Cancel,
        follower: bool,
    ) -> Result<Box<dyn symphonia_core::io::MediaSource>, LibraryError> {
        let (url, state, path) = self
            .with_db(|db| {
                db.conn()
                    .query_row(
                        "SELECT enclosure_url, download_state, file_path FROM cache.episode
                         WHERE id = ?1",
                        [episode],
                        |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                r.get::<_, String>(1)?,
                                r.get::<_, Option<String>>(2)?,
                            ))
                        },
                    )
                    .optional()
            })?
            .ok_or(LibraryError::NotFound)?;
        if let (true, Some(p)) = (state == "complete", path.as_deref())
            && let Ok(file) = std::fs::File::open(p)
        {
            // symphonia reads a `File` as a seekable source directly.
            return Ok(Box::new(file));
        }
        let frontier = self.frontier(episode);
        match frontier.snapshot().end {
            // A follower starts nothing: an ended download has nothing more to follow.
            Some(_) if follower => return Err(LibraryError::NotFound),
            // A previous download's failure is history: the caller just started a new one.
            Some(End::Failed(_)) => frontier.begin(),
            // "Complete" for a file that isn't here (deleted, or an id reused): stale.
            Some(End::Complete) => frontier.restart(None),
            None => {}
        }
        let part = self.downloads.join(format!("{episode}.part"));
        let complete = self
            .downloads
            .join(format!("{episode}.{}", extension(&url)));
        Ok(Box::new(if follower {
            PartFileSource::follower(part, complete, frontier, cancel)
        } else {
            PartFileSource::new(part, complete, frontier, cancel)
        }))
    }

    /// An episode's enclosure URL, download state, file and resume info.
    fn download_row(&self, episode: i64) -> Result<DownloadRow, LibraryError> {
        self.with_db(|db| {
            db.conn()
                .query_row(
                    "SELECT enclosure_url, download_state, file_path, file_etag, file_bytes,
                            duration_ms
                         FROM cache.episode WHERE id = ?1",
                    [episode],
                    |r| {
                        Ok(DownloadRow {
                            url: r.get(0)?,
                            state: r.get(1)?,
                            path: r.get(2)?,
                            known: PartInfo {
                                validator: r.get(3)?,
                                total: r
                                    .get::<_, Option<i64>>(4)?
                                    .and_then(|n| u64::try_from(n).ok()),
                            },
                            duration_ms: r.get(5)?,
                        })
                    },
                )
                .optional()
        })?
        .ok_or(LibraryError::NotFound)
    }

    /// Records a download's state, file and resume info.
    fn set_download(
        &self,
        episode: i64,
        state: &str,
        path: Option<&Path>,
        info: &PartInfo,
    ) -> Result<(), LibraryError> {
        self.with_db(|db| {
            db.conn().execute(
                "UPDATE cache.episode SET download_state = ?2, file_path = ?3, file_etag = ?4,
                   file_bytes = ?5,
                   -- When it was last written: a failed one is retried a day later, an
                   -- unfinished one cleaned up like a finished one.
                   downloaded_at = CASE WHEN ?2 IN ('failed', 'partial') THEN ?6
                                        ELSE downloaded_at END
                 WHERE id = ?1",
                params![
                    episode,
                    state,
                    path.map(|p| p.to_string_lossy().into_owned()),
                    info.validator,
                    info.total.and_then(|n| i64::try_from(n).ok()),
                    now()
                ],
            )
        })?;
        Ok(())
    }

    /// Runs `f` on the database. Never held across an `await`.
    fn with_db<T>(&self, f: impl FnOnce(&mut Db) -> T) -> T {
        f(&mut self.db.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Subscribes to the feed at `url` and fills its episodes. A web page instead of a feed
    /// (a podcast's site) subscribes to the feed it names (03). Subscribing to a feed
    /// already in the library returns its id. Nothing is stored if the feed can't be
    /// fetched or read.
    ///
    /// # Errors
    /// [`LibraryError`] if the feed can't be fetched or parsed, or the database fails.
    pub async fn subscribe(&self, url: &str) -> Result<SubscriptionId, LibraryError> {
        if let Some(id) = self.with_db(|db| find(db, url))? {
            return Ok(id);
        }
        let (parsed, validators, fetched_url) = match self.fetch_feed(url).await? {
            Ok(found) => found,
            // A web page that names its feed (03): that feed, once; one already here is it.
            Err((_, Some(feed_url))) => {
                if let Some(id) = self.with_db(|db| find(db, &feed_url))? {
                    return Ok(id);
                }
                match self.fetch_feed(&feed_url).await? {
                    Ok(found) => found,
                    Err((e, _)) => return Err(e.into()),
                }
            }
            Err((e, None)) => return Err(e.into()),
        };
        let feed_url = match self.announced_move(&parsed, &fetched_url).await {
            Some(to) => to,
            None => fetched_url,
        };
        // How many it keeps downloaded: the default for new subscriptions (D84).
        let keep = self.download_settings()?.keep_default;
        self.with_db(|db| {
            if let Some(id) = find(db, &feed_url)? {
                return Ok(id);
            }
            // userdata first (03): a crash before the cache write leaves a subscription
            // that the next refresh fills, never cache rows without a subscription.
            let conn = db.conn();
            conn.execute(
                "INSERT INTO subscription (feed_url, added_at, keep_downloaded) VALUES (?1, ?2, ?3)",
                params![feed_url, now(), keep],
            )?;
            let id = conn.last_insert_rowid();
            // Ids can be reused: cache rows of an earlier podcast with this id go first.
            conn.execute("DELETE FROM cache.feed WHERE subscription_id = ?1", [id])?;
            if let Err(e) = write_cache(db, id, &parsed, &validators) {
                // Keep the promise: nothing stored when subscribing fails.
                let _ = db
                    .conn()
                    .execute("DELETE FROM subscription WHERE id = ?1", [id]);
                return Err(e);
            }
            Ok(id)
        })
    }

    /// Fetches and parses the feed at `url`: the feed, its validators and the URL it lives
    /// at (after permanent redirects). Not a feed: the error, and the feed a web page names,
    /// if any (resolved against where the page really came from).
    ///
    /// # Errors
    /// If it can't be fetched.
    async fn fetch_feed(&self, url: &str) -> Result<FeedOrPage, LibraryError> {
        let Fetched::Body {
            body,
            validators,
            moved_to,
            url: fetched_from,
        } = self
            .http
            .get_conditional(url, &Validators::default())
            .await?
        else {
            // Without validators a 304 makes no sense: treat it as the error it is.
            return Err(NetError::Status(304).into());
        };
        let fetched_url = moved_to.unwrap_or_else(|| url.to_owned());
        Ok(match feed::parse(&body) {
            Ok(parsed) => Ok((parsed, validators, fetched_url)),
            Err(e) => Err((e, feed::discover(&body, &fetched_from))),
        })
    }

    /// The feed's `itunes:new-feed-url`, if it names another http(s) URL that serves a feed
    /// right now. Moving to anything else could break the subscription for good.
    async fn announced_move(&self, feed: &ParsedFeed, current: &str) -> Option<String> {
        let to = feed.new_feed_url.as_deref()?;
        let url = reqwest::Url::parse(to).ok()?;
        if !matches!(url.scheme(), "http" | "https") || to == current {
            return None;
        }
        match self.http.get_conditional(to, &Validators::default()).await {
            Ok(Fetched::Body { body, moved_to, .. }) if feed::parse(&body).is_ok() => {
                Some(moved_to.unwrap_or_else(|| to.to_owned()))
            }
            _ => None,
        }
    }

    /// Refreshes one podcast with a conditional GET; follows feed moves (301/308 and
    /// `itunes:new-feed-url`).
    ///
    /// # Errors
    /// [`LibraryError`] if the podcast doesn't exist, the feed can't be fetched or parsed,
    /// or the database fails.
    pub async fn refresh(&self, id: SubscriptionId) -> Result<Refreshed, LibraryError> {
        let (url, validators) = self
            .with_db(|db| {
                db.conn()
                    .query_row(
                        "SELECT s.feed_url, f.http_etag, f.http_last_modified
                     FROM subscription s LEFT JOIN cache.feed f ON f.subscription_id = s.id
                     WHERE s.id = ?1",
                        [id],
                        |r| {
                            Ok((
                                r.get::<_, String>(0)?,
                                Validators {
                                    etag: r.get(1)?,
                                    last_modified: r.get(2)?,
                                },
                            ))
                        },
                    )
                    .optional()
            })?
            .ok_or(LibraryError::NotFound)?;
        match self.http.get_conditional(&url, &validators).await? {
            Fetched::NotModified {
                validators,
                moved_to,
            } => self.with_db(|db| {
                if let Some(to) = moved_to {
                    move_feed(db, id, &to)?;
                }
                // A server may rotate validators on a 304: keep the newest it sent.
                db.conn().execute(
                    "UPDATE cache.feed SET last_checked_at = ?2,
                       http_etag = coalesce(?3, http_etag),
                       http_last_modified = coalesce(?4, http_last_modified)
                     WHERE subscription_id = ?1",
                    params![id, now(), validators.etag, validators.last_modified],
                )?;
                Ok(Refreshed::NotModified)
            }),
            Fetched::Body {
                body,
                validators,
                moved_to,
                ..
            } => {
                let parsed = feed::parse(&body)?;
                let current = moved_to.unwrap_or(url);
                let to = match self.announced_move(&parsed, &current).await {
                    Some(to) => to,
                    None => current,
                };
                self.with_db(|db| {
                    move_feed(db, id, &to)?;
                    let new_episodes = write_cache(db, id, &parsed, &validators)?;
                    Ok(Refreshed::Updated { new_episodes })
                })
            }
        }
    }

    /// The podcast's episode order: the user's choice, else the feed's `itunes:type` (03).
    ///
    /// # Errors
    /// If the podcast doesn't exist or the database fails.
    pub fn episode_order(&self, id: SubscriptionId) -> Result<EpisodeOrder, LibraryError> {
        let (chosen, itunes_type) = self
            .with_db(|db| {
                db.conn()
                    .query_row(
                        "SELECT s.episode_order, f.itunes_type
                         FROM subscription s LEFT JOIN cache.feed f ON f.subscription_id = s.id
                         WHERE s.id = ?1",
                        [id],
                        |r| {
                            Ok((
                                r.get::<_, Option<String>>(0)?,
                                r.get::<_, Option<String>>(1)?,
                            ))
                        },
                    )
                    .optional()
            })?
            .ok_or(LibraryError::NotFound)?;
        Ok(effective_order(
            chosen.as_deref().and_then(EpisodeOrder::from_stored),
            itunes_type.as_deref(),
        ))
    }

    /// Sets the podcast's order, or `None` to follow the feed again. Refresh never changes it.
    ///
    /// # Errors
    /// If the podcast doesn't exist or the database fails.
    pub fn set_episode_order(
        &self,
        id: SubscriptionId,
        order: Option<EpisodeOrder>,
    ) -> Result<(), LibraryError> {
        let changed = self.with_db(|db| {
            db.conn().execute(
                "UPDATE subscription SET episode_order = ?2 WHERE id = ?1",
                params![id, order.map(EpisodeOrder::as_str)],
            )
        })?;
        if changed == 0 {
            return Err(LibraryError::NotFound);
        }
        Ok(())
    }

    /// Refreshes every podcast, four at a time (03). One failing feed doesn't stop the rest.
    ///
    /// # Errors
    /// Only if the list of podcasts can't be read.
    pub async fn refresh_all(self: Arc<Self>) -> Result<RefreshReport, LibraryError> {
        let podcasts = self.podcasts()?;
        let permits = Arc::new(tokio::sync::Semaphore::new(REFRESH_CONCURRENCY));
        // Per-host politeness (03): one request at a time to each host.
        let mut hosts: std::collections::HashMap<String, Arc<tokio::sync::Semaphore>> =
            std::collections::HashMap::new();
        let mut tasks = tokio::task::JoinSet::new();
        let mut task_podcast = std::collections::HashMap::new();
        for p in podcasts {
            let host = reqwest::Url::parse(&p.feed_url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_owned))
                .unwrap_or_default();
            let host = Arc::clone(
                hosts
                    .entry(host)
                    .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(1))),
            );
            let library = Arc::clone(&self);
            let permits = Arc::clone(&permits);
            let handle = tasks.spawn(async move {
                // Host first, so a task waiting for its host doesn't hold a global slot.
                // Never closed, so acquiring only waits.
                let _host = host.acquire().await;
                let _permit = permits.acquire().await;
                library.refresh(p.id).await
            });
            task_podcast.insert(handle.id(), p.id);
        }
        let mut report = RefreshReport::default();
        while let Some(done) = tasks.join_next_with_id().await {
            match done {
                Ok((_, Ok(Refreshed::NotModified))) => {}
                Ok((_, Ok(Refreshed::Updated { new_episodes }))) => {
                    report.updated += 1;
                    report.new_episodes += new_episodes;
                }
                Ok((task, Err(e))) => report.failed.push((task_podcast[&task], e.to_string())),
                // A refresh panicked: a bug, not a feed problem; report it like a failure.
                Err(e) => report.failed.push((task_podcast[&e.id()], e.to_string())),
            }
        }
        report.failed.sort();
        Ok(report)
    }

    /// Unsubscribes: the subscription and its listening state go (userdata first, 03),
    /// then its cached feed and episodes, then its downloaded files.
    ///
    /// # Errors
    /// If the podcast doesn't exist or the database fails.
    pub fn unsubscribe(&self, id: SubscriptionId) -> Result<(), LibraryError> {
        // Reading the files and deleting the rows under one lock: a download finishing now
        // either is in the list or finds its row gone and deletes its own file.
        let (episodes, files) = self.with_db(|db| {
            let tx = db.conn().transaction()?;
            let mut episodes = Vec::new();
            let mut files = Vec::new();
            {
                let mut stmt = tx.prepare(
                    "SELECT id, file_path FROM cache.episode WHERE subscription_id = ?1",
                )?;
                let rows = stmt.query_map([id], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?))
                })?;
                for row in rows {
                    let (episode, path) = row?;
                    episodes.push(episode);
                    files.extend(path.map(PathBuf::from));
                    files.push(self.downloads.join(format!("{episode}.part")));
                }
            }
            if tx.execute("DELETE FROM subscription WHERE id = ?1", [id])? == 0 {
                return Err(LibraryError::NotFound);
            }
            tx.execute("DELETE FROM cache.feed WHERE subscription_id = ?1", [id])?;
            tx.commit()?;
            Ok((episodes, files))
        })?;
        for file in files {
            let _ = std::fs::remove_file(file);
        }
        // Episode ids can be reused now: forget their downloads' progress.
        let mut frontiers = self
            .frontiers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut locks = self
            .downloading
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for episode in episodes {
            frontiers.remove(&episode);
            locks.remove(&episode);
        }
        Ok(())
    }

    /// Saves where listening of `episode` stopped (02: while playing, and on pause, seek,
    /// switch and shutdown). Listening state is keyed by `(subscription, guid)`, so it
    /// survives a cache rebuild (03). An episode no longer in the library is skipped, and so
    /// is a played one: marked played while it plays, it still starts over (D50).
    ///
    /// # Errors
    /// If the database fails.
    pub fn save_position(&self, episode: i64, position_ms: u64) -> Result<(), LibraryError> {
        let at = now();
        self.with_db(|db| {
            db.conn().execute(
                "INSERT INTO episode_state (subscription_id, guid, position_ms, last_listened_at,
                                            state_updated_at)
                 SELECT subscription_id, guid, ?2, ?3, ?3 FROM cache.episode WHERE id = ?1
                 ON CONFLICT (subscription_id, guid) DO UPDATE SET
                   position_ms = excluded.position_ms,
                   last_listened_at = excluded.last_listened_at,
                   state_updated_at = excluded.state_updated_at
                 WHERE played = 0",
                params![episode, i64::try_from(position_ms).unwrap_or(i64::MAX), at],
            )
        })?;
        Ok(())
    }

    /// Where listening of `episode` stopped; 0 if never started or unknown.
    ///
    /// # Errors
    /// If the database fails.
    pub fn position(&self, episode: i64) -> Result<u64, LibraryError> {
        let ms: Option<i64> = self.with_db(|db| {
            db.conn()
                .query_row(
                    "SELECT s.position_ms FROM cache.episode e
                     JOIN episode_state s ON s.subscription_id = e.subscription_id AND s.guid = e.guid
                     WHERE e.id = ?1",
                    [episode],
                    |r| r.get(0),
                )
                .optional()
        })?;
        Ok(ms.and_then(|m| u64::try_from(m).ok()).unwrap_or(0))
    }

    /// Marks an episode played or unplayed (03: an explicit action, or the played rule).
    /// Played also moves its position back to the start, so playing it again starts over.
    ///
    /// # Errors
    /// If the database fails.
    pub fn mark_played(&self, episode: i64, played: bool) -> Result<(), LibraryError> {
        let at = now();
        self.with_db(|db| {
            db.conn().execute(
                "INSERT INTO episode_state (subscription_id, guid, played, played_at, position_ms,
                                            state_updated_at)
                 SELECT subscription_id, guid, ?2, CASE WHEN ?2 THEN ?3 END, 0, ?3
                 FROM cache.episode WHERE id = ?1
                 ON CONFLICT (subscription_id, guid) DO UPDATE SET
                   played = excluded.played,
                   played_at = excluded.played_at,
                   position_ms = CASE WHEN excluded.played THEN 0 ELSE position_ms END,
                   state_updated_at = excluded.state_updated_at",
                params![episode, played, at],
            )
        })?;
        Ok(())
    }

    /// A played episode played again is in progress again (D50): it's marked unplayed, so
    /// its position is saved as it plays. The end, or the tail, marks it played again.
    ///
    /// # Errors
    /// If the database fails.
    pub fn begin_listening(&self, episode: i64) -> Result<(), LibraryError> {
        let at = now();
        self.with_db(|db| {
            db.conn().execute(
                "UPDATE episode_state SET played = 0, played_at = NULL, state_updated_at = ?2
                 WHERE played = 1 AND (subscription_id, guid) =
                   (SELECT subscription_id, guid FROM cache.episode WHERE id = ?1)",
                params![episode, at],
            )
        })?;
        Ok(())
    }

    /// What the played rule needs about an episode: its podcast's tail (`played_tail_s`)
    /// and whether its file is a verified complete download (03, 04).
    ///
    /// # Errors
    /// If the episode doesn't exist or the database fails.
    pub fn played_rule_inputs(&self, episode: i64) -> Result<(u32, bool), LibraryError> {
        self.with_db(|db| {
            db.conn()
                .query_row(
                    "SELECT s.played_tail_s, e.download_state = 'complete'
                     FROM cache.episode e JOIN subscription s ON s.id = e.subscription_id
                     WHERE e.id = ?1",
                    [episode],
                    |r| Ok((u32::try_from(r.get::<_, i64>(0)?).unwrap_or(0), r.get(1)?)),
                )
                .optional()
        })?
        .ok_or(LibraryError::NotFound)
    }

    /// The episode to play after `episode` in its podcast (R5, 03): by the podcast's order
    /// and played marks, if auto-play next is on; `None` to stop.
    ///
    /// # Errors
    /// If the episode doesn't exist or the database fails.
    pub fn next_episode(&self, episode: i64) -> Result<Option<i64>, LibraryError> {
        let podcast = self.podcast_of(episode)?;
        if !self.auto_play_next(podcast)? {
            return Ok(None);
        }
        let order = self.episode_order(podcast)?;
        let infos: Vec<EpisodeInfo> = self.with_db(|db| {
            let conn = db.conn();
            let mut stmt = conn.prepare(
                "SELECT e.id, e.season, e.number, e.published_at, coalesce(s.played, 0)
                 FROM cache.episode e
                 LEFT JOIN episode_state s ON s.subscription_id = e.subscription_id AND s.guid = e.guid
                 WHERE e.subscription_id = ?1",
            )?;
            let rows = stmt.query_map([podcast], |r| {
                Ok(EpisodeInfo {
                    id: r.get(0)?,
                    season: r.get(1)?,
                    number: r.get(2)?,
                    published_at: r.get(3)?,
                    played: r.get(4)?,
                })
            })?;
            Ok::<_, LibraryError>(rows.collect::<Result<_, _>>()?)
        })?;
        Ok(next_episode(episode, &infos, order, true))
    }

    /// Whether the podcast plays its next episode when one ends (03; default on).
    ///
    /// # Errors
    /// If the podcast doesn't exist or the database fails.
    pub fn auto_play_next(&self, id: SubscriptionId) -> Result<bool, LibraryError> {
        self.with_db(|db| {
            db.conn()
                .query_row(
                    "SELECT auto_play_next FROM subscription WHERE id = ?1",
                    [id],
                    |r| r.get(0),
                )
                .optional()
        })?
        .ok_or(LibraryError::NotFound)
    }

    /// Turns auto-play next on or off for the podcast.
    ///
    /// # Errors
    /// If the podcast doesn't exist or the database fails.
    pub fn set_auto_play_next(&self, id: SubscriptionId, on: bool) -> Result<(), LibraryError> {
        let changed = self.with_db(|db| {
            db.conn().execute(
                "UPDATE subscription SET auto_play_next = ?2 WHERE id = ?1",
                params![id, on],
            )
        })?;
        if changed == 0 {
            return Err(LibraryError::NotFound);
        }
        Ok(())
    }

    /// The podcast's automatic downloads (04, D84): on or off, and how many unplayed
    /// episodes it keeps downloaded.
    ///
    /// # Errors
    /// If the podcast doesn't exist or the database fails.
    pub fn podcast_downloads(&self, id: SubscriptionId) -> Result<(bool, u32), LibraryError> {
        self.with_db(|db| {
            db.conn()
                .query_row(
                    "SELECT auto_download, keep_downloaded FROM subscription WHERE id = ?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
        })?
        .ok_or(LibraryError::NotFound)
    }

    /// Sets the podcast's automatic downloads; it keeps at least one.
    ///
    /// # Errors
    /// If the podcast doesn't exist or the database fails.
    pub fn set_podcast_downloads(
        &self,
        id: SubscriptionId,
        auto_download: bool,
        keep: u32,
    ) -> Result<(), LibraryError> {
        let changed = self.with_db(|db| {
            db.conn().execute(
                "UPDATE subscription SET auto_download = ?2, keep_downloaded = ?3 WHERE id = ?1",
                params![id, auto_download, keep.max(1)],
            )
        })?;
        if changed == 0 {
            return Err(LibraryError::NotFound);
        }
        Ok(())
    }

    /// The podcast's skip at start and played tail, in seconds (03; 0 = off).
    ///
    /// # Errors
    /// If the podcast doesn't exist or the database fails.
    pub fn skip_and_tail(&self, id: SubscriptionId) -> Result<(u32, u32), LibraryError> {
        self.with_db(|db| {
            db.conn()
                .query_row(
                    "SELECT skip_start_s, played_tail_s FROM subscription WHERE id = ?1",
                    [id],
                    |r| {
                        Ok((
                            u32::try_from(r.get::<_, i64>(0)?).unwrap_or(0),
                            u32::try_from(r.get::<_, i64>(1)?).unwrap_or(0),
                        ))
                    },
                )
                .optional()
        })?
        .ok_or(LibraryError::NotFound)
    }

    /// Sets the podcast's skip at start and played tail, in seconds (0 = off).
    ///
    /// # Errors
    /// If the podcast doesn't exist or the database fails.
    pub fn set_skip_and_tail(
        &self,
        id: SubscriptionId,
        skip_start_s: u32,
        played_tail_s: u32,
    ) -> Result<(), LibraryError> {
        let changed = self.with_db(|db| {
            db.conn().execute(
                "UPDATE subscription SET skip_start_s = ?2, played_tail_s = ?3 WHERE id = ?1",
                params![id, skip_start_s, played_tail_s],
            )
        })?;
        if changed == 0 {
            return Err(LibraryError::NotFound);
        }
        Ok(())
    }

    /// The episode a voice search for `query` plays (D79): the podcast it names, then its
    /// newest episode in progress, else its newest. `None` if no podcast matches.
    ///
    /// # Errors
    /// If the database fails.
    pub fn voice_pick(&self, query: &str) -> Result<Option<i64>, LibraryError> {
        let podcasts = self.podcasts()?;
        let titles = podcasts.iter().map(|p| (p.id, p.title.as_str()));
        let Some(podcast) = crate::policy::podcast_for_query(titles, query) else {
            return Ok(None);
        };
        let episodes: Vec<crate::policy::VoiceEpisode> = self
            .episodes(podcast)?
            .into_iter()
            .map(|e| crate::policy::VoiceEpisode {
                id: e.id,
                published_at: e.published_at,
                position_ms: e.position_ms,
                played: e.played,
            })
            .collect();
        Ok(crate::policy::episode_for_voice(&episodes))
    }

    /// Whether new-episode notifications are on (D85; off until turned on).
    ///
    /// # Errors
    /// If the database fails.
    pub fn notifications(&self) -> Result<bool, LibraryError> {
        Ok(self.setting("notify_new")?.is_some_and(|v| v == "1"))
    }

    /// Turns new-episode notifications on or off. Turned on, they start from now: what
    /// arrived before isn't announced.
    ///
    /// # Errors
    /// If the database fails.
    pub fn set_notifications(&self, on: bool) -> Result<(), LibraryError> {
        self.with_db(|db| {
            let tx = db.conn().unchecked_transaction()?;
            tx.execute(
                "INSERT INTO setting (key, value) VALUES ('notify_new', ?1)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                [if on { "1" } else { "0" }],
            )?;
            if on {
                tx.execute(
                    "UPDATE cache.episode SET announce = 0 WHERE announce = 1",
                    [],
                )?;
            }
            tx.commit()
        })?;
        Ok(())
    }

    /// Whether the podcast's new episodes are announced (D85).
    ///
    /// # Errors
    /// If the podcast doesn't exist or the database fails.
    pub fn podcast_notify(&self, id: SubscriptionId) -> Result<bool, LibraryError> {
        self.with_db(|db| {
            db.conn()
                .query_row("SELECT notify FROM subscription WHERE id = ?1", [id], |r| {
                    r.get(0)
                })
                .optional()
        })?
        .ok_or(LibraryError::NotFound)
    }

    /// Sets whether the podcast's new episodes are announced.
    ///
    /// # Errors
    /// If the podcast doesn't exist or the database fails.
    pub fn set_podcast_notify(&self, id: SubscriptionId, on: bool) -> Result<(), LibraryError> {
        let changed = self.with_db(|db| {
            db.conn().execute(
                "UPDATE subscription SET notify = ?2 WHERE id = ?1",
                params![id, on],
            )
        })?;
        if changed == 0 {
            return Err(LibraryError::NotFound);
        }
        Ok(())
    }

    /// What to announce (D85): episodes refreshes found since the last notice (or since the
    /// app was last open), still on the `new` list, of podcasts that notify, per podcast
    /// (title, count), most first; empty when notifications are off or nothing is new.
    /// Taking it counts every found episode as announced.
    ///
    /// # Errors
    /// If the database fails.
    pub fn take_new_episode_notice(&self) -> Result<Vec<(String, u32)>, LibraryError> {
        let days = self.new_list()?.days;
        Ok(self.with_db(|db| {
            // Read, then cleared, in one transaction: a change meanwhile can't slip between.
            let tx = db.conn().unchecked_transaction()?;
            let on = tx
                .query_row(
                    "SELECT value FROM setting WHERE key = 'notify_new'",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                .is_some_and(|v| v == "1");
            let found = if on {
                let mut stmt = tx.prepare(&format!(
                    "SELECT coalesce(nullif(f.title, ''), sub.feed_url), count(*)
                     FROM cache.episode e
                     JOIN subscription sub ON sub.id = e.subscription_id
                     LEFT JOIN cache.feed f ON f.subscription_id = sub.id
                     LEFT JOIN episode_state s
                       ON s.subscription_id = e.subscription_id AND s.guid = e.guid
                     WHERE e.announce = 1 AND sub.notify = 1 AND {}
                     GROUP BY sub.id
                     ORDER BY count(*) DESC, lower(coalesce(nullif(f.title, ''), sub.feed_url))",
                    new_filter(days)
                ))?;
                let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
                rows.collect::<Result<Vec<(String, u32)>, _>>()?
            } else {
                Vec::new()
            };
            tx.execute(
                "UPDATE cache.episode SET announce = 0 WHERE announce = 1",
                [],
            )?;
            tx.commit()?;
            Ok::<_, rusqlite::Error>(found)
        })?)
    }

    /// The app was open and showed what refreshes found (its "N new" marks): nothing found
    /// so far is announced any more (D85).
    ///
    /// # Errors
    /// If the database fails.
    pub fn new_episodes_seen(&self) -> Result<(), LibraryError> {
        self.with_db(|db| {
            db.conn().execute(
                "UPDATE cache.episode SET announce = 0 WHERE announce = 1",
                [],
            )
        })?;
        Ok(())
    }

    /// The `new` list's settings (D83); the defaults until set.
    ///
    /// # Errors
    /// If the database fails.
    pub fn new_list(&self) -> Result<NewList, LibraryError> {
        let get = |key| -> Result<Option<u32>, LibraryError> {
            Ok(self.setting(key)?.and_then(|v| v.parse().ok()))
        };
        let d = NewList::default();
        Ok(NewList {
            count: get("new_count")?.unwrap_or(d.count),
            days: get("new_days")?.unwrap_or(d.days),
        })
    }

    /// Stores the `new` list's settings; at least one episode and one day (an empty list
    /// forever is never what was meant).
    ///
    /// # Errors
    /// If the database fails.
    pub fn set_new_list(&self, s: NewList) -> Result<(), LibraryError> {
        self.with_db(|db| {
            let tx = db.conn().unchecked_transaction()?;
            for (key, value) in [("new_count", s.count.max(1)), ("new_days", s.days.max(1))] {
                tx.execute(
                    "INSERT INTO setting (key, value) VALUES (?1, ?2)
                     ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                    params![key, value.to_string()],
                )?;
            }
            tx.commit()
        })?;
        Ok(())
    }

    /// The accent color chosen (06), by name; `None` for the default.
    ///
    /// # Errors
    /// If the database fails.
    pub fn accent(&self) -> Result<Option<String>, LibraryError> {
        self.setting("accent")
    }

    /// Stores the accent color chosen, by name.
    ///
    /// # Errors
    /// If the database fails.
    pub fn set_accent(&self, name: &str) -> Result<(), LibraryError> {
        self.with_db(|db| {
            db.conn().execute(
                "INSERT INTO setting (key, value) VALUES ('accent', ?1)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                [name],
            )
        })?;
        Ok(())
    }

    /// Remembers `episode` as the one played last (stored by subscription and guid).
    ///
    /// # Errors
    /// If the database fails.
    pub fn set_last_played(&self, episode: i64) -> Result<(), LibraryError> {
        self.with_db(|db| {
            db.conn().execute(
                "INSERT INTO setting (key, value)
                 SELECT 'last_played', subscription_id || ':' || guid FROM cache.episode
                 WHERE id = ?1
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                [episode],
            )
        })?;
        Ok(())
    }

    /// An episode's title and its podcast's (for showing it as now playing).
    ///
    /// # Errors
    /// If the episode doesn't exist or the database fails.
    pub fn titles(&self, episode: i64) -> Result<(String, String), LibraryError> {
        self.with_db(|db| {
            db.conn()
                .query_row(
                    "SELECT e.title, coalesce(f.title, '') FROM cache.episode e
                     LEFT JOIN cache.feed f ON f.subscription_id = e.subscription_id
                     WHERE e.id = ?1",
                    [episode],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
        })?
        .ok_or(LibraryError::NotFound)
    }

    /// An episode's details (D67): its podcast, description and where you are with it.
    ///
    /// # Errors
    /// [`LibraryError::NotFound`] if it doesn't exist; if the database fails.
    pub fn episode_details(&self, episode: i64) -> Result<EpisodeDetails, LibraryError> {
        self.with_db(|db| {
            db.conn()
                .query_row(
                    "SELECT e.id, e.subscription_id, coalesce(nullif(f.title, ''), sub.feed_url),
                            e.title, e.description, e.published_at, e.duration_ms,
                            e.download_state, coalesce(s.position_ms, 0), coalesce(s.played, 0)
                     FROM cache.episode e
                     JOIN subscription sub ON sub.id = e.subscription_id
                     LEFT JOIN cache.feed f ON f.subscription_id = e.subscription_id
                     LEFT JOIN episode_state s
                       ON s.subscription_id = e.subscription_id AND s.guid = e.guid
                     WHERE e.id = ?1",
                    [episode],
                    |r| {
                        Ok(EpisodeDetails {
                            id: r.get(0)?,
                            podcast: r.get(1)?,
                            podcast_title: r.get(2)?,
                            title: r.get(3)?,
                            description: r
                                .get::<_, Option<String>>(4)?
                                .map(|d| crate::text::plain_text(&d))
                                .filter(|d| !d.is_empty()),
                            published_at: r.get(5)?,
                            duration_ms: r.get(6)?,
                            download: DownloadState::from_stored(&r.get::<_, String>(7)?),
                            position_ms: u64::try_from(r.get::<_, i64>(8)?).unwrap_or(0),
                            played: r.get(9)?,
                        })
                    },
                )
                .optional()
        })?
        .ok_or(LibraryError::NotFound)
    }

    /// Checkpoints `userdata.db` before a backup could copy it (05).
    ///
    /// # Errors
    /// If the database fails.
    pub fn checkpoint(&self) -> Result<(), LibraryError> {
        self.with_db(Db::checkpoint)?;
        Ok(())
    }

    /// Whether there are podcasts but nothing cached for any of them, as after a backup is
    /// restored (it brings `userdata.db` alone): refreshing rebuilds the cache (03). One
    /// podcast whose feed can't be fetched doesn't count: that would refresh every start.
    ///
    /// # Errors
    /// If the database fails.
    pub fn cache_missing(&self) -> Result<bool, LibraryError> {
        Ok(self.with_db(|db| {
            db.conn().query_row(
                "SELECT EXISTS (SELECT 1 FROM subscription)
                   AND NOT EXISTS (SELECT 1 FROM cache.feed)",
                [],
                |r| r.get(0),
            )
        })?)
    }

    /// Up to `limit` episodes across podcasts for `listing`.
    ///
    /// # Errors
    /// If the database fails.
    pub fn listed(&self, listing: Listing, limit: u32) -> Result<Vec<Listed>, LibraryError> {
        let (filter, order) = match listing {
            Listing::InProgress => (IN_PROGRESS.to_owned(), "s.last_listened_at DESC"),
            Listing::New => (
                new_filter(self.new_list()?.days),
                "coalesce(e.published_at, e.first_seen_at) DESC",
            ),
        };
        self.with_db(|db| {
            let conn = db.conn();
            let mut stmt = conn.prepare(&format!(
                "SELECT e.id, e.title, coalesce(nullif(f.title, ''), sub.feed_url), e.published_at,
                        e.duration_ms, coalesce(s.position_ms, 0)
                 FROM cache.episode e
                 JOIN subscription sub ON sub.id = e.subscription_id
                 LEFT JOIN cache.feed f ON f.subscription_id = e.subscription_id
                 LEFT JOIN episode_state s ON s.subscription_id = e.subscription_id AND s.guid = e.guid
                 WHERE {filter} ORDER BY {order}, e.id DESC LIMIT ?1"
            ))?;
            let rows = stmt.query_map([limit], |r| {
                Ok(Listed {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    podcast_title: r.get(2)?,
                    published_at: r.get(3)?,
                    duration_ms: r.get(4)?,
                    position_ms: u64::try_from(r.get::<_, i64>(5)?).unwrap_or(0),
                })
            })?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
    }

    /// A podcast's artwork, fetched and stored the first time (03, R9); `None` if its feed
    /// has none.
    ///
    /// # Errors
    /// If the podcast doesn't exist, or the image can't be fetched or read.
    pub async fn podcast_artwork(
        &self,
        id: SubscriptionId,
    ) -> Result<Option<Stored>, LibraryError> {
        let url: Option<String> = self
            .with_db(|db| {
                db.conn()
                    .query_row(
                        "SELECT f.artwork_url FROM subscription s
                         LEFT JOIN cache.feed f ON f.subscription_id = s.id WHERE s.id = ?1",
                        [id],
                        |r| r.get(0),
                    )
                    .optional()
            })?
            .ok_or(LibraryError::NotFound)?;
        self.artwork_at(url).await
    }

    /// An episode's artwork, or its podcast's when it has none of its own, or its own
    /// can't be fetched or read (03: episode artwork overrides when present).
    ///
    /// # Errors
    /// If the episode doesn't exist, or no image can be fetched or read.
    pub async fn episode_artwork(&self, episode: i64) -> Result<Option<Stored>, LibraryError> {
        let (own, podcast): (Option<String>, Option<String>) = self
            .with_db(|db| {
                db.conn()
                    .query_row(
                        "SELECT nullif(trim(e.artwork_url), ''), f.artwork_url FROM cache.episode e
                         LEFT JOIN cache.feed f ON f.subscription_id = e.subscription_id
                         WHERE e.id = ?1",
                        [episode],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()
            })?
            .ok_or(LibraryError::NotFound)?;
        match self.artwork_at(own).await {
            Ok(Some(stored)) => Ok(Some(stored)),
            Ok(None) | Err(_) => self.artwork_at(podcast).await,
        }
    }

    /// A podcast's artwork if it's stored, without fetching it (D86: browsers in the car are
    /// shown only what's here).
    ///
    /// # Errors
    /// If the database fails.
    pub fn stored_podcast_artwork(
        &self,
        id: SubscriptionId,
    ) -> Result<Option<Stored>, LibraryError> {
        let url: Option<String> = self
            .with_db(|db| {
                db.conn()
                    .query_row(
                        "SELECT artwork_url FROM cache.feed WHERE subscription_id = ?1",
                        [id],
                        |r| r.get(0),
                    )
                    .optional()
            })?
            .flatten();
        match url {
            Some(url) => Ok(self.stored_artwork(&url)?.0),
            None => Ok(None),
        }
    }

    /// An episode's own artwork if stored, else its podcast's if stored; never fetched.
    ///
    /// # Errors
    /// If the database fails.
    pub fn stored_episode_artwork(&self, episode: i64) -> Result<Option<Stored>, LibraryError> {
        let row: Option<(Option<String>, SubscriptionId)> = self.with_db(|db| {
            db.conn()
                .query_row(
                    "SELECT nullif(trim(artwork_url), ''), subscription_id FROM cache.episode
                     WHERE id = ?1",
                    [episode],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
        })?;
        let Some((own, podcast)) = row else {
            return Ok(None);
        };
        if let Some(url) = own
            && let Some(stored) = self.stored_artwork(&url)?.0
        {
            return Ok(Some(stored));
        }
        self.stored_podcast_artwork(podcast)
    }

    /// Reads the feed at `url` without subscribing: what it is and its `episodes` newest
    /// episodes (search's details view, 06). Nothing is stored.
    ///
    /// # Errors
    /// [`LibraryError`] if the feed can't be fetched or parsed.
    pub async fn preview(&self, url: &str, episodes: usize) -> Result<Preview, LibraryError> {
        let Fetched::Body { body, .. } = self
            .http
            .get_conditional(url, &Validators::default())
            .await?
        else {
            return Err(NetError::Status(304).into());
        };
        let parsed = feed::parse(&body)?;
        let mut newest = parsed.episodes;
        newest.sort_by_key(|e| std::cmp::Reverse(e.published_at));
        Ok(Preview {
            title: parsed.title,
            author: parsed.author,
            description: parsed
                .description
                .map(|d| crate::text::plain_text(&d))
                .filter(|d| !d.is_empty()),
            artwork_url: parsed.artwork_url,
            episodes: newest
                .into_iter()
                .take(episodes)
                .map(|e| PreviewEpisode {
                    title: e.title,
                    published_at: e.published_at,
                    duration_ms: e.duration_ms,
                })
                .collect(),
        })
    }

    /// Artwork at `url` (a search result's, D65): a podcast's from the store if it's there,
    /// else fetched into a scratch folder of its own, kept for this session only and emptied
    /// by [`Library::clear_search_artwork`] (searching mustn't fill the store for good).
    ///
    /// # Errors
    /// If the image can't be fetched or read.
    pub async fn artwork_for_url(&self, url: &str) -> Result<Option<Stored>, LibraryError> {
        if url.trim().is_empty() {
            return Ok(None);
        }
        if let (Some(stored), _) = self.stored_artwork(url)?
            && stored.exists()
        {
            return Ok(Some(stored));
        }
        let lock = Arc::clone(
            self.artwork_locks
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(url.to_owned())
                .or_default(),
        );
        let _one = lock.lock().await;
        let seen = self
            .search_artwork
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(url)
            .cloned();
        if let Some(stored) = seen.filter(Stored::exists) {
            return Ok(Some(stored));
        }
        // Never closed, so acquiring only waits.
        let _slot = self.artwork_slots.acquire().await;
        let stored = self
            .fetch_artwork_into(url, self.search_artwork_dir())
            .await?;
        self.search_artwork
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(url.to_owned(), stored.clone());
        Ok(Some(stored))
    }

    /// Empties search's artwork folder (D65): run when the app starts.
    pub fn clear_search_artwork(&self) {
        self.search_artwork
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        let _ = std::fs::remove_dir_all(self.search_artwork_dir());
    }

    fn search_artwork_dir(&self) -> PathBuf {
        self.artwork.join("search")
    }

    async fn artwork_at(&self, url: Option<String>) -> Result<Option<Stored>, LibraryError> {
        match url.filter(|u| !u.trim().is_empty()) {
            Some(url) => Ok(Some(self.artwork(&url).await?)),
            None => Ok(None),
        }
    }

    /// The artwork at `url`: stored, or fetched, stored and derived if it isn't (or its files
    /// are gone). A changed URL is new artwork (03). One fetch per URL at a time, and few at
    /// once; a failure isn't tried again for a day.
    async fn artwork(&self, url: &str) -> Result<Stored, LibraryError> {
        let lock = Arc::clone(
            self.artwork_locks
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(url.to_owned())
                .or_default(),
        );
        let _one = lock.lock().await;
        let (stored, failed_at) = self.stored_artwork(url)?;
        if let Some(stored) = stored.filter(Stored::exists) {
            return Ok(stored);
        }
        if failed_at.is_some_and(|at| now() - at < ARTWORK_RETRY_AFTER_S) {
            return Err(
                ArtworkError::Unreadable("failed recently; tried again later".into()).into(),
            );
        }
        // Never closed, so acquiring only waits.
        let _slot = self.artwork_slots.acquire().await;
        let result = self.fetch_artwork(url).await;
        let text = |p: &Path| p.to_string_lossy().into_owned();
        self.with_db(|db| match &result {
            Ok(stored) => db.conn().execute(
                "INSERT INTO cache.artwork (url, orig_path, large_path, medium_path, small_path,
                   width, height, fetched_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT (url) DO UPDATE SET orig_path = excluded.orig_path,
                   large_path = excluded.large_path, medium_path = excluded.medium_path,
                   small_path = excluded.small_path, width = excluded.width,
                   height = excluded.height, fetched_at = excluded.fetched_at",
                params![
                    url,
                    text(&stored.original),
                    text(&stored.large),
                    text(&stored.medium),
                    text(&stored.small),
                    stored.width,
                    stored.height,
                    now()
                ],
            ),
            // No paths and a time: failed then.
            Err(_) => db.conn().execute(
                "INSERT INTO cache.artwork (url, fetched_at) VALUES (?1, ?2)
                 ON CONFLICT (url) DO UPDATE SET orig_path = NULL, large_path = NULL,
                   medium_path = NULL, small_path = NULL, fetched_at = excluded.fetched_at",
                params![url, now()],
            ),
        })?;
        result
    }

    /// What's stored for `url`: its files, or when fetching it last failed.
    fn stored_artwork(&self, url: &str) -> Result<(Option<Stored>, Option<i64>), LibraryError> {
        let row = self.with_db(|db| {
            db.conn()
                .query_row(
                    "SELECT orig_path, large_path, medium_path, small_path, width, height, fetched_at
                     FROM cache.artwork WHERE url = ?1",
                    [url],
                    |r| {
                        let paths: [Option<String>; 4] = [r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?];
                        let dims: (Option<u32>, Option<u32>) = (r.get(4)?, r.get(5)?);
                        Ok((paths, dims, r.get::<_, Option<i64>>(6)?))
                    },
                )
                .optional()
        })?;
        Ok(match row {
            Some(([Some(o), Some(l), Some(m), Some(s)], (Some(width), Some(height)), _)) => (
                Some(Stored {
                    original: o.into(),
                    large: l.into(),
                    medium: m.into(),
                    small: s.into(),
                    width,
                    height,
                }),
                None,
            ),
            Some((_, _, fetched_at)) => (None, fetched_at),
            None => (None, None),
        })
    }

    async fn fetch_artwork(&self, url: &str) -> Result<Stored, LibraryError> {
        self.fetch_artwork_into(url, self.artwork.clone()).await
    }

    async fn fetch_artwork_into(&self, url: &str, dir: PathBuf) -> Result<Stored, LibraryError> {
        let Fetched::Body { body, .. } = self
            .http
            .get_conditional(url, &Validators::default())
            .await?
        else {
            return Err(NetError::Status(304).into());
        };
        let name = file_name(url);
        Ok(
            tokio::task::spawn_blocking(move || store(&body, &dir, &name))
                .await
                .map_err(|e| ArtworkError::Io(std::io::Error::other(e.to_string())))??,
        )
    }

    /// The episode played last, if it's still in the library.
    ///
    /// # Errors
    /// If the database fails.
    pub fn last_played(&self) -> Result<Option<LastPlayed>, LibraryError> {
        Ok(self.with_db(|db| {
            db.conn()
                .query_row(
                    "SELECT e.id, e.title, coalesce(f.title, ''), coalesce(s.position_ms, 0)
                     FROM setting t
                     JOIN cache.episode e ON t.value = e.subscription_id || ':' || e.guid
                     LEFT JOIN cache.feed f ON f.subscription_id = e.subscription_id
                     LEFT JOIN episode_state s
                       ON s.subscription_id = e.subscription_id AND s.guid = e.guid
                     WHERE t.key = 'last_played'",
                    [],
                    |r| {
                        Ok(LastPlayed {
                            episode: r.get(0)?,
                            title: r.get(1)?,
                            podcast_title: r.get(2)?,
                            position_ms: u64::try_from(r.get::<_, i64>(3)?).unwrap_or(0),
                        })
                    },
                )
                .optional()
        })?)
    }

    /// The podcast an episode belongs to.
    ///
    /// # Errors
    /// If the episode doesn't exist or the database fails.
    pub fn podcast_of(&self, episode: i64) -> Result<SubscriptionId, LibraryError> {
        self.with_db(|db| {
            db.conn()
                .query_row(
                    "SELECT subscription_id FROM cache.episode WHERE id = ?1",
                    [episode],
                    |r| r.get(0),
                )
                .optional()
        })?
        .ok_or(LibraryError::NotFound)
    }

    /// The speed this podcast plays at: the last one used for it (D39).
    ///
    /// # Errors
    /// If the podcast doesn't exist or the database fails.
    pub fn podcast_speed(&self, id: SubscriptionId) -> Result<f32, LibraryError> {
        let speed: Option<f64> = self.with_db(|db| {
            db.conn()
                .query_row(
                    "SELECT default_speed FROM subscription WHERE id = ?1",
                    [id],
                    |r| r.get(0),
                )
                .optional()
        })?;
        #[expect(clippy::cast_possible_truncation, reason = "speeds are 0.5–3.0")]
        speed.map(|s| s as f32).ok_or(LibraryError::NotFound)
    }

    /// Remembers `speed` for the podcast (D39; the caller has clamped it to the engine's range).
    ///
    /// # Errors
    /// If the podcast doesn't exist or the database fails.
    pub fn set_podcast_speed(&self, id: SubscriptionId, speed: f32) -> Result<(), LibraryError> {
        let changed = self.with_db(|db| {
            db.conn().execute(
                "UPDATE subscription SET default_speed = ?2 WHERE id = ?1",
                params![id, f64::from(speed)],
            )
        })?;
        if changed == 0 {
            return Err(LibraryError::NotFound);
        }
        Ok(())
    }

    /// The order chosen for a podcast, `None` = follow its feed (03).
    ///
    /// # Errors
    /// If the podcast doesn't exist or the database fails.
    pub fn chosen_order(&self, id: SubscriptionId) -> Result<Option<EpisodeOrder>, LibraryError> {
        let chosen: Option<Option<String>> = self.with_db(|db| {
            db.conn()
                .query_row(
                    "SELECT episode_order FROM subscription WHERE id = ?1",
                    [id],
                    |r| r.get(0),
                )
                .optional()
        })?;
        Ok(chosen
            .ok_or(LibraryError::NotFound)?
            .as_deref()
            .and_then(EpisodeOrder::from_stored))
    }

    /// All subscriptions, by title.
    ///
    /// # Errors
    /// If the database fails.
    pub fn podcasts(&self) -> Result<Vec<Podcast>, LibraryError> {
        let days = self.new_list()?.days;
        self.with_db(|db| {
            let conn = db.conn();
            // Each podcast's count on the `new` list, by the same rule (D70).
            let mut stmt = conn.prepare(&format!(
                "SELECT sub.id, sub.feed_url, coalesce(f.title, ''),
                        (SELECT count(*) FROM cache.episode e
                         LEFT JOIN episode_state s
                           ON s.subscription_id = e.subscription_id AND s.guid = e.guid
                         WHERE e.subscription_id = sub.id AND {}),
                        (SELECT count(*) FROM cache.episode e
                         JOIN episode_state s
                           ON s.subscription_id = e.subscription_id AND s.guid = e.guid
                         WHERE e.subscription_id = sub.id AND {IN_PROGRESS})
                 FROM subscription sub LEFT JOIN cache.feed f ON f.subscription_id = sub.id
                 ORDER BY lower(coalesce(nullif(f.title, ''), sub.feed_url))",
                new_filter(days)
            ))?;
            let rows = stmt.query_map([], |r| {
                Ok(Podcast {
                    id: r.get(0)?,
                    feed_url: r.get(1)?,
                    title: r.get(2)?,
                    new_episodes: r.get(3)?,
                    in_progress: r.get(4)?,
                })
            })?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
    }

    /// A podcast's episodes in its effective order (03: oldest or newest first).
    ///
    /// # Errors
    /// If the podcast doesn't exist or the database fails.
    pub fn episodes(&self, id: SubscriptionId) -> Result<Vec<EpisodeSummary>, LibraryError> {
        let order = self.episode_order(id)?;
        let rows: Vec<(EpisodeSummary, EpisodeInfo)> = self.with_db(|db| {
            let conn = db.conn();
            let mut stmt = conn.prepare(
                "SELECT e.id, e.guid, e.title, e.published_at, e.duration_ms, e.enclosure_url,
                        e.season, e.number, e.download_state, coalesce(s.position_ms, 0),
                        coalesce(s.played, 0)
                 FROM cache.episode e
                 LEFT JOIN episode_state s ON s.subscription_id = e.subscription_id AND s.guid = e.guid
                 WHERE e.subscription_id = ?1",
            )?;
            let rows = stmt.query_map([id], |r| {
                let summary = EpisodeSummary {
                    id: r.get(0)?,
                    guid: r.get(1)?,
                    title: r.get(2)?,
                    published_at: r.get(3)?,
                    duration_ms: r.get(4)?,
                    enclosure_url: r.get(5)?,
                    download: DownloadState::from_stored(&r.get::<_, String>(8)?),
                    position_ms: u64::try_from(r.get::<_, i64>(9)?).unwrap_or(0),
                    played: r.get(10)?,
                };
                let info = EpisodeInfo {
                    id: summary.id,
                    season: r.get(6)?,
                    number: r.get(7)?,
                    published_at: summary.published_at,
                    played: summary.played,
                };
                Ok((summary, info))
            })?;
            Ok::<_, LibraryError>(rows.collect::<Result<_, _>>()?)
        })?;
        let infos: Vec<EpisodeInfo> = rows.iter().map(|(_, i)| i.clone()).collect();
        let mut by_id: std::collections::HashMap<i64, EpisodeSummary> =
            rows.into_iter().map(|(s, _)| (s.id, s)).collect();
        Ok(in_order(&infos, order)
            .into_iter()
            .filter_map(|i| by_id.remove(&i.id))
            .collect())
    }
}

/// The extension for a downloaded file, from its URL's path (`mp3`, `m4a`, ...); `audio`
/// when there's no plausible one. It only helps the decoder guess the format.
fn extension(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| {
            let name = u.path_segments()?.next_back()?.to_owned();
            let (_, ext) = name.rsplit_once('.')?;
            (!ext.is_empty() && ext.len() <= 5 && ext.chars().all(|c| c.is_ascii_alphanumeric()))
                .then(|| ext.to_ascii_lowercase())
        })
        .unwrap_or_else(|| "audio".into())
}

fn find(db: &mut Db, url: &str) -> Result<Option<SubscriptionId>, LibraryError> {
    Ok(db
        .conn()
        .query_row(
            "SELECT id FROM subscription WHERE feed_url = ?1",
            [url],
            |r| r.get(0),
        )
        .optional()?)
}

/// Points the subscription at its feed's new home, unless another subscription already
/// has that URL (then both keep theirs; the duplicate is the user's to remove).
fn move_feed(db: &mut Db, id: SubscriptionId, to: &str) -> Result<(), LibraryError> {
    db.conn().execute(
        "UPDATE subscription SET feed_url = ?2
         WHERE id = ?1 AND NOT EXISTS (SELECT 1 FROM subscription WHERE feed_url = ?2)",
        params![id, to],
    )?;
    Ok(())
}

/// The feed's episodes oldest first, so new ones get ids in release order: the next-episode
/// policy breaks ties (same date, no numbers) by id. Feeds list newest first by convention;
/// only dates that mostly ascend (by a vote of neighbouring items, so one pinned old trailer
/// doesn't flip it) say otherwise.
fn release_order(feed: &ParsedFeed) -> Vec<&crate::feed::ParsedEpisode> {
    let dates: Vec<i64> = feed
        .episodes
        .iter()
        .filter_map(|e| e.published_at)
        .collect();
    let (up, down) = dates
        .windows(2)
        .fold((0, 0), |(up, down), w| match w[0].cmp(&w[1]) {
            std::cmp::Ordering::Less => (up + 1, down),
            std::cmp::Ordering::Greater => (up, down + 1),
            std::cmp::Ordering::Equal => (up, down),
        });
    let ascending = up > down;
    let mut episodes: Vec<_> = feed.episodes.iter().collect();
    if !ascending {
        episodes.reverse();
    }
    episodes
}

/// Stores the feed and its episodes in `cache.db` in one transaction and returns how many
/// episodes are new. Episodes gone from the feed stay (they may be downloaded or in
/// progress); download fields are never overwritten.
fn write_cache(
    db: &mut Db,
    id: SubscriptionId,
    feed: &ParsedFeed,
    validators: &Validators,
) -> Result<usize, LibraryError> {
    let tx = db.conn().transaction()?;
    // Unsubscribed while its refresh was on the network: nothing to write.
    let subscribed: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM main.subscription WHERE id = ?1)",
        [id],
        |r| r.get(0),
    )?;
    if !subscribed {
        return Ok(0);
    }
    let count = |tx: &rusqlite::Transaction| -> rusqlite::Result<i64> {
        tx.query_row(
            "SELECT count(*) FROM cache.episode WHERE subscription_id = ?1",
            [id],
            |r| r.get(0),
        )
    };
    let before = count(&tx)?;
    tx.execute(
        "INSERT INTO cache.feed (subscription_id, title, author, description, artwork_url,
                                 itunes_type, http_etag, http_last_modified, last_checked_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT (subscription_id) DO UPDATE SET
           title = excluded.title, author = excluded.author,
           description = excluded.description, artwork_url = excluded.artwork_url,
           itunes_type = excluded.itunes_type, http_etag = excluded.http_etag,
           http_last_modified = excluded.http_last_modified,
           last_checked_at = excluded.last_checked_at",
        params![
            id,
            feed.title,
            feed.author,
            feed.description,
            feed.artwork_url,
            feed.itunes_type,
            validators.etag,
            validators.last_modified,
            now()
        ],
    )?;
    {
        let mut insert = tx.prepare(
            "INSERT INTO cache.episode (subscription_id, guid, title, description, published_at,
                 season, number, duration_ms, enclosure_url, enclosure_type, enclosure_length,
                 artwork_url, first_seen_at, announce)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
             ON CONFLICT (subscription_id, guid) DO UPDATE SET
               title = excluded.title, description = excluded.description,
               published_at = excluded.published_at, season = excluded.season,
               number = excluded.number, duration_ms = excluded.duration_ms,
               enclosure_url = excluded.enclosure_url, enclosure_type = excluded.enclosure_type,
               enclosure_length = excluded.enclosure_length, artwork_url = excluded.artwork_url",
        )?;
        for e in release_order(feed) {
            insert.execute(params![
                id,
                e.guid,
                e.title,
                e.description,
                e.published_at,
                e.season,
                e.number,
                e.duration_ms,
                e.enclosure_url,
                e.enclosure_type,
                e.enclosure_length,
                e.artwork_url,
                // Kept on conflict: when it first appeared (D67).
                now(),
                // Found by a refresh, not the podcast's first fill (D85). Kept on conflict.
                before > 0
            ])?;
        }
    }
    let new = count(&tx)? - before;
    tx.commit()?;
    Ok(usize::try_from(new).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;
    use crate::test_http::{response, serve_seq, serve_with};

    fn feed_xml(items: &[(&str, &str)], extra_channel: &str) -> String {
        let items = items.iter().fold(String::new(), |mut xml, (guid, title)| {
            let _ = write!(
                xml,
                "<item><guid>{guid}</guid><title>{title}</title>\
                 <pubDate>Tue, 02 Jan 2024 10:00:00 +0000</pubDate>\
                 <enclosure url=\"https://e/{guid}.mp3\" type=\"audio/mpeg\"/></item>"
            );
            xml
        });
        format!(
            "<rss version=\"2.0\" xmlns:itunes=\"http://www.itunes.com/dtds/podcast-1.0.dtd\">\
             <channel><title>Show</title>{extra_channel}{items}</channel></rss>"
        )
    }

    fn ok(body: &str) -> String {
        response("200 OK", "ETag: \"v1\"\r\n", body)
    }

    /// A fresh downloads dir per call (tests run in parallel).
    fn downloads_dir() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("podist-lib-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// A feed with one episode whose enclosure is `{base}/ep.mp3`.
    fn feed_with_audio(base: &str) -> String {
        format!(
            "<rss version=\"2.0\"><channel><title>Show</title><item><guid>a</guid><title>A</title>\
             <enclosure url=\"{base}/ep.mp3\" type=\"audio/mpeg\"/></item></channel></rss>"
        )
    }

    fn download_state(lib: &Library) -> (String, Option<String>, Option<String>) {
        lib.with_db(|db| {
            db.conn()
                .query_row(
                    "SELECT download_state, file_path, file_etag FROM cache.episode",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .unwrap()
        })
    }

    fn library() -> Library {
        let dir = downloads_dir();
        Library::new(
            Db::open_in_memory().unwrap(),
            Http::new("t").unwrap(),
            dir.clone(),
            dir.join("artwork"),
        )
    }

    fn sql<T: rusqlite::types::FromSql>(lib: &Library, q: &str) -> T {
        lib.with_db(|db| db.conn().query_row(q, [], |r| r.get(0)).unwrap())
    }

    /// New-episode notices (D85): only with notifications on, only notifying podcasts, only
    /// episodes a refresh found (not the first fill), each once; seen in the app, not at all.
    #[tokio::test]
    async fn new_episodes_are_announced_once() {
        let feed = |items: &[(&str, &str)]| ok(&feed_xml(items, ""));
        let (url, _s) = serve_seq(vec![
            feed(&[("a", "A")]),
            feed(&[("a", "A"), ("b", "B")]),
            feed(&[("a", "A"), ("b", "B"), ("c", "C")]),
            feed(&[("a", "A"), ("b", "B"), ("c", "C"), ("d", "D")]),
        ])
        .await;
        let lib = library();
        let id = lib.subscribe(&url).await.unwrap();
        // Every episode published now, so it's on the `new` list.
        let fresh = || {
            lib.with_db(|db| {
                db.conn()
                    .execute("UPDATE cache.episode SET published_at = ?1", [now()])
                    .unwrap()
            });
        };
        let refresh = || async {
            lib.refresh(id).await.unwrap();
            fresh();
        };
        fresh();
        assert_eq!(
            lib.take_new_episode_notice().unwrap(),
            [],
            "off; the first fill isn't new"
        );
        lib.set_notifications(true).unwrap();
        assert!(lib.notifications().unwrap());
        refresh().await; // b
        assert_eq!(
            lib.take_new_episode_notice().unwrap(),
            [],
            "the podcast doesn't notify"
        );
        assert!(!lib.podcast_notify(id).unwrap());
        lib.set_podcast_notify(id, true).unwrap();
        assert!(lib.podcast_notify(id).unwrap());
        refresh().await; // c
        assert_eq!(
            lib.take_new_episode_notice().unwrap(),
            [("Show".to_owned(), 1)],
            "c, not b"
        );
        assert_eq!(lib.take_new_episode_notice().unwrap(), [], "once");
        refresh().await; // d, then seen in the app
        lib.new_episodes_seen().unwrap();
        assert_eq!(lib.take_new_episode_notice().unwrap(), []);
        lib.set_notifications(false).unwrap();
        assert!(!lib.notifications().unwrap());
        assert!(matches!(
            lib.podcast_notify(999),
            Err(LibraryError::NotFound)
        ));
        assert!(matches!(
            lib.set_podcast_notify(999, true),
            Err(LibraryError::NotFound)
        ));
    }

    #[test]
    fn the_new_list_settings_are_remembered() {
        let lib = library();
        assert_eq!(
            lib.new_list().unwrap(),
            NewList {
                count: 30,
                days: 14
            }
        );
        lib.set_new_list(NewList { count: 50, days: 3 }).unwrap();
        assert_eq!(lib.new_list().unwrap(), NewList { count: 50, days: 3 });
        lib.set_new_list(NewList { count: 0, days: 0 }).unwrap();
        assert_eq!(
            lib.new_list().unwrap(),
            NewList { count: 1, days: 1 },
            "never empty"
        );
    }

    #[test]
    fn the_accent_is_remembered() {
        let lib = library();
        assert_eq!(lib.accent().unwrap(), None);
        lib.set_accent("blue").unwrap();
        lib.set_accent("lime").unwrap();
        assert_eq!(lib.accent().unwrap().as_deref(), Some("lime"));
    }

    #[tokio::test]
    async fn subscribing_to_a_web_page_subscribes_to_the_feed_it_names() {
        let page = "<html><head><link rel=\"alternate\" type=\"application/rss+xml\" \
                    href=\"/feed.xml\"></head><body>Show</body></html>";
        let (url, _server) = serve_seq(vec![
            response("200 OK", "Content-Type: text/html\r\n", page),
            ok(&feed_xml(&[("a", "A")], "")),
            response("200 OK", "", "<html>no feed here</html>"),
        ])
        .await;
        let lib = library();
        let id = lib.subscribe(&format!("{url}/site")).await.unwrap();
        let podcasts = lib.podcasts().unwrap();
        assert_eq!(podcasts.len(), 1);
        assert_eq!(
            (podcasts[0].id, podcasts[0].feed_url.as_str()),
            (id, &*format!("{url}/feed.xml"))
        );
        assert!(matches!(
            lib.subscribe(&format!("{url}/other")).await,
            Err(LibraryError::Feed(_))
        ));
    }

    /// After a temporary redirect, the page's links are relative to where it came from; a
    /// page naming a feed already here gives that podcast, without fetching it.
    #[tokio::test]
    async fn a_redirected_page_and_a_feed_already_here() {
        let page = "<link rel=\"alternate\" type=\"application/rss+xml\" href=\"feed.xml\">";
        let feed = ok(&feed_xml(&[("a", "A")], ""));
        let (url, _server) = serve_seq(vec![
            response("302 Found", "Location: /shows/x/\r\n", ""),
            response("200 OK", "", page),
            feed,
            response("200 OK", "", page),
        ])
        .await;
        let lib = library();
        let id = lib.subscribe(&format!("{url}/site")).await.unwrap();
        assert_eq!(
            lib.podcasts().unwrap()[0].feed_url,
            format!("{url}/shows/x/feed.xml")
        );
        // The page again (no redirect now: served at its own URL).
        let again = lib.subscribe(&format!("{url}/shows/x/")).await.unwrap();
        assert_eq!(again, id);
        assert_eq!(lib.podcasts().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn subscribe_fills_the_cache_once() {
        let (url, server) = serve_seq(vec![ok(&feed_xml(&[("a", "A"), ("b", "B")], ""))]).await;
        let lib = library();
        let feed = format!("{url}/feed");
        let id = lib.subscribe(&feed).await.unwrap();
        assert_eq!(
            lib.subscribe(&feed).await.unwrap(),
            id,
            "already subscribed: no fetch"
        );
        assert_eq!(
            lib.podcasts().unwrap(),
            [Podcast {
                id,
                feed_url: feed.clone(),
                title: "Show".into(),
                new_episodes: 0,
                in_progress: 0,
            }]
        );
        let episodes = lib.episodes(id).unwrap();
        assert_eq!(episodes.len(), 2);
        assert_eq!(
            episodes[0].enclosure_url, "https://e/a.mp3",
            "same date: listed first is newest"
        );
        assert_eq!(episodes[0].published_at, Some(1_704_189_600));
        let etag: String = sql(&lib, "SELECT http_etag FROM cache.feed");
        assert_eq!(etag, "\"v1\"");
        assert_eq!(server.await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_feed_that_fails_stores_nothing() {
        let (url, _s) = serve_seq(vec![
            response("404 Not Found", "", ""),
            ok("<html>not a feed</html>"),
            response("304 Not Modified", "", ""),
        ])
        .await;
        let lib = library();
        assert!(matches!(
            lib.subscribe(&url).await,
            Err(LibraryError::Net(NetError::Status(404)))
        ));
        assert!(matches!(
            lib.subscribe(&url).await,
            Err(LibraryError::Feed(_))
        ));
        assert!(matches!(
            lib.subscribe(&url).await,
            Err(LibraryError::Net(NetError::Status(304)))
        ));
        assert_eq!(lib.podcasts().unwrap(), []);
        assert!(matches!(lib.refresh(42).await, Err(LibraryError::NotFound)));
    }

    #[tokio::test]
    async fn refresh_is_conditional_and_leaves_listening_state_alone() {
        let (url, server) = serve_seq(vec![
            ok(&feed_xml(&[("a", "A")], "")),
            response("304 Not Modified", "ETag: \"v2\"\r\n", ""),
            ok(&feed_xml(&[("a", "A renamed"), ("b", "B")], "")),
        ])
        .await;
        let lib = library();
        let id = lib.subscribe(&url).await.unwrap();
        // Listening and download state the refresh must not touch.
        lib.with_db(|db| {
            db.conn()
                .execute_batch(
                    "INSERT INTO episode_state (subscription_id, guid, position_ms, state_updated_at)
                       VALUES (1, 'a', 5000, 1);
                     UPDATE cache.episode SET download_state = 'complete', file_path = '/f/a.mp3';",
                )
                .unwrap();
        });
        assert_eq!(lib.refresh(id).await.unwrap(), Refreshed::NotModified);
        assert_eq!(
            lib.refresh(id).await.unwrap(),
            Refreshed::Updated { new_episodes: 1 }
        );
        let heads = server.await.unwrap();
        assert!(heads[1].contains("if-none-match: \"v1\""), "{}", heads[1]);
        assert!(
            heads[2].contains("if-none-match: \"v2\""),
            "the 304's new ETag: {}",
            heads[2]
        );
        let title: String = sql(&lib, "SELECT title FROM cache.episode WHERE guid = 'a'");
        assert_eq!(title, "A renamed");
        let position: i64 = sql(
            &lib,
            "SELECT position_ms FROM episode_state WHERE guid = 'a'",
        );
        assert_eq!(position, 5000);
        let file: String = sql(&lib, "SELECT file_path FROM cache.episode WHERE guid = 'a'");
        assert_eq!(file, "/f/a.mp3");
    }

    #[tokio::test]
    async fn database_failures_are_db_errors() {
        let lib = library();
        lib.with_db(|db| {
            db.conn()
                .execute_batch("DROP TABLE cache.episode; DROP TABLE subscription")
                .unwrap();
        });
        assert!(matches!(lib.episodes(1), Err(LibraryError::Db(_))));
        let err = lib.subscribe("http://127.0.0.1:0/").await.unwrap_err();
        assert!(err.to_string().starts_with("database: "), "{err}");
    }

    fn new_feed(to: &str) -> String {
        format!("<itunes:new-feed-url>{to}</itunes:new-feed-url>")
    }

    #[tokio::test]
    async fn feed_moves_update_the_url() {
        let (url, _s) = serve_with(|base| {
            vec![
                ok(&feed_xml(&[("a", "A")], "")),
                // A permanent redirect, then 304.
                response("301 Moved Permanently", "Location: /moved\r\n", ""),
                response("304 Not Modified", "", ""),
                // new-feed-url that serves a feed: moved there.
                ok(&feed_xml(&[("a", "A")], &new_feed(&format!("{base}/new")))),
                ok(&feed_xml(&[("a", "A")], "")),
                // Not a URL, or one that doesn't serve a feed: stays.
                ok(&feed_xml(&[("a", "A")], &new_feed("none"))),
                ok(&feed_xml(
                    &[("a", "A")],
                    &new_feed(&format!("{base}/broken")),
                )),
                response("404 Not Found", "", ""),
            ]
        })
        .await;
        let lib = library();
        let feed_url = || -> String { sql(&lib, "SELECT feed_url FROM subscription") };
        let id = lib.subscribe(&format!("{url}/feed")).await.unwrap();
        lib.refresh(id).await.unwrap();
        assert_eq!(feed_url(), format!("{url}/moved"));
        lib.refresh(id).await.unwrap();
        assert_eq!(feed_url(), format!("{url}/new"));
        lib.refresh(id).await.unwrap();
        lib.refresh(id).await.unwrap();
        assert_eq!(feed_url(), format!("{url}/new"));
    }

    #[tokio::test]
    async fn a_move_onto_another_subscription_keeps_both() {
        // Requests to this server: subscribe "other", then the move checks of the other two.
        let (url, _s) = serve_seq(vec![ok(&feed_xml(&[("b", "B")], "")); 3]).await;
        let other_url = format!("{url}/other");
        let lib = library();
        let other = lib.subscribe(&other_url).await.unwrap();
        // A feed that announces it moved onto "other": subscribing returns that one.
        let (url2, _s2) =
            serve_seq(vec![ok(&feed_xml(&[("a", "A")], &new_feed(&other_url)))]).await;
        assert_eq!(
            lib.subscribe(&format!("{url2}/first")).await.unwrap(),
            other
        );
        // A refresh that announces a taken URL leaves the subscription where it is.
        let (url3, _s3) = serve_seq(vec![
            ok(&feed_xml(&[("c", "C")], "")),
            ok(&feed_xml(&[("c", "C")], &new_feed(&other_url))),
        ])
        .await;
        let third = lib.subscribe(&format!("{url3}/third")).await.unwrap();
        lib.refresh(third).await.unwrap();
        let podcasts: Vec<Podcast> = lib.podcasts().unwrap();
        assert_eq!(podcasts.len(), 2);
        assert!(
            podcasts
                .iter()
                .any(|p| p.feed_url == format!("{url3}/third"))
        );
    }

    #[tokio::test]
    async fn a_feed_naming_itself_is_not_fetched_again() {
        let (url, server) = serve_with(|base| {
            vec![ok(&feed_xml(
                &[("a", "A")],
                &new_feed(&format!("{base}/feed")),
            ))]
        })
        .await;
        let lib = library();
        lib.subscribe(&format!("{url}/feed")).await.unwrap();
        assert_eq!(server.await.unwrap().len(), 1);
        let feed_url: String = sql(&lib, "SELECT feed_url FROM subscription");
        assert_eq!(feed_url, format!("{url}/feed"));
        // ftp is no move either (and isn't fetched).
        let (url2, _s2) = serve_seq(vec![ok(&feed_xml(
            &[("b", "B")],
            &new_feed("ftp://e/feed"),
        ))])
        .await;
        lib.subscribe(&format!("{url2}/b")).await.unwrap();
        assert_eq!(lib.podcasts().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn order_follows_the_feed_until_the_user_picks_one() {
        let serial = "<itunes:type>serial</itunes:type>";
        let (url, _s) = serve_seq(vec![
            ok(&feed_xml(&[("a", "A")], "")),
            ok(&feed_xml(&[("a", "A")], serial)),
            ok(&feed_xml(&[("a", "A")], serial)),
        ])
        .await;
        let lib = library();
        let id = lib.subscribe(&url).await.unwrap();
        assert_eq!(lib.episode_order(id).unwrap(), EpisodeOrder::NewestFirst);
        lib.refresh(id).await.unwrap();
        assert_eq!(
            lib.episode_order(id).unwrap(),
            EpisodeOrder::OldestFirst,
            "feed turned serial"
        );
        let guids: Vec<String> = lib
            .episodes(id)
            .unwrap()
            .into_iter()
            .map(|e| e.guid)
            .collect();
        assert_eq!(guids, ["a"]);
        lib.set_episode_order(id, Some(EpisodeOrder::NewestFirst))
            .unwrap();
        lib.refresh(id).await.unwrap();
        assert_eq!(
            lib.episode_order(id).unwrap(),
            EpisodeOrder::NewestFirst,
            "survives refresh"
        );
        // Cleared while the feed is serial: back to the feed's order.
        lib.set_episode_order(id, None).unwrap();
        assert_eq!(lib.episode_order(id).unwrap(), EpisodeOrder::OldestFirst);
        assert!(matches!(lib.episode_order(9), Err(LibraryError::NotFound)));
        assert!(matches!(
            lib.set_episode_order(9, None),
            Err(LibraryError::NotFound)
        ));
    }

    #[tokio::test]
    async fn episodes_follow_the_podcast_order() {
        let (url, _s) = serve_seq(vec![ok(&feed_xml(
            &[("c", "C"), ("b", "B"), ("a", "A")],
            "<itunes:type>serial</itunes:type>",
        ))])
        .await;
        let lib = library();
        let id = lib.subscribe(&url).await.unwrap();
        let guids = |lib: &Library| -> Vec<String> {
            lib.episodes(id)
                .unwrap()
                .into_iter()
                .map(|e| e.guid)
                .collect()
        };
        assert_eq!(guids(&lib), ["a", "b", "c"], "serial: oldest first");
        lib.set_episode_order(id, Some(EpisodeOrder::NewestFirst))
            .unwrap();
        assert_eq!(guids(&lib), ["c", "b", "a"]);
        assert!(matches!(lib.episodes(99), Err(LibraryError::NotFound)));
    }

    #[tokio::test]
    async fn the_download_status_says_what_and_why() {
        use crate::plan::{Held, Skip, Want};
        let (url, _s) = serve_with(|base| {
            let feed = format!(
                "<rss version=\"2.0\" xmlns:itunes=\"http://www.itunes.com/dtds/podcast-1.0.dtd\">\
                 <channel><title>Show</title><itunes:type>serial</itunes:type>\
                 <item><guid>a</guid><title>A</title>\
                 <enclosure url=\"{base}/a.mp3\" type=\"audio/mpeg\" length=\"11\"/></item>\
                 </channel></rss>"
            );
            vec![
                ok(&feed),
                response("200 OK", "ETag: \"a1\"\r\n", "AUDIO BYTES"),
            ]
        })
        .await;
        let lib = library();
        let id = lib.subscribe(&url).await.unwrap();
        let a = lib.episodes(id).unwrap()[0].id;
        // Subscribed just now: active, so its next unplayed episode will download.
        let status = lib.download_status(10 << 30, false).unwrap();
        assert_eq!(status.plan.download, [(a, Want::Upcoming)]);
        assert_eq!((status.held.len(), status.used_bytes), (0, 0));
        assert_eq!(status.cap_bytes, crate::plan::DEFAULT_CAP_BYTES);
        assert_eq!(
            lib.download_status(10 << 30, true).unwrap().plan.skipped,
            [(a, Want::Upcoming, Skip::Metered)],
            "on mobile data only the next episode"
        );
        lib.run_download_plan(10 << 30, false, &[], usize::MAX)
            .await
            .unwrap();
        let status = lib.download_status(10 << 30, false).unwrap();
        assert_eq!(status.held, [(a, Held::Wanted(Want::Upcoming))]);
        assert_eq!(status.used_bytes, 11);
        assert_eq!(status.plan.download, []);
    }

    #[tokio::test]
    async fn the_plan_downloads_and_the_cleanup_deletes() {
        let (url, _s) = serve_with(|base| {
            let feed = format!(
                "<rss version=\"2.0\" xmlns:itunes=\"http://www.itunes.com/dtds/podcast-1.0.dtd\">\
                 <channel><title>Show</title><itunes:type>serial</itunes:type>\
                 <item><guid>a</guid><title>A</title>\
                 <enclosure url=\"{base}/a.mp3\" type=\"audio/mpeg\" length=\"11\"/></item>\
                 </channel></rss>"
            );
            vec![
                ok(&feed),
                response("200 OK", "ETag: \"a1\"\r\n", "AUDIO BYTES"),
            ]
        })
        .await;
        let lib = library();
        assert_eq!(
            lib.download_settings().unwrap(),
            DownloadSettings::default()
        );
        assert!(
            lib.download_settings().unwrap().mobile_allowed,
            "on by default"
        );
        lib.set_download_settings(DownloadSettings {
            cap_bytes: 1 << 30,
            mobile_allowed: false,
            keep_default: 3,
        })
        .unwrap();
        assert!(!lib.download_settings().unwrap().mobile_allowed);
        let id = lib.subscribe(&url).await.unwrap();
        // A new subscription keeps the default; each podcast can change its own.
        assert_eq!(lib.podcast_downloads(id).unwrap(), (true, 3));
        lib.set_podcast_downloads(id, false, 0).unwrap();
        assert_eq!(lib.podcast_downloads(id).unwrap(), (false, 1));
        lib.set_podcast_downloads(id, true, 3).unwrap();
        let mut zero = lib.download_settings().unwrap();
        zero.keep_default = 0;
        lib.set_download_settings(zero).unwrap();
        assert_eq!(
            lib.download_settings().unwrap().keep_default,
            1,
            "at least one"
        );
        assert!(matches!(
            lib.podcast_downloads(999),
            Err(LibraryError::NotFound)
        ));
        assert!(matches!(
            lib.set_podcast_downloads(999, true, 1),
            Err(LibraryError::NotFound)
        ));
        let a = lib.episodes(id).unwrap()[0].id;
        assert_eq!(lib.planned_downloads(10 << 30, false).unwrap(), 1);
        // At most none now: it's left for later.
        let later = lib
            .run_download_plan(10 << 30, false, &[], 0)
            .await
            .unwrap();
        assert_eq!((later.downloaded.len(), later.remaining), (0, 1));
        // Subscribed just now: active, so its next unplayed episode downloads.
        let report = lib
            .run_download_plan(10 << 30, false, &[], usize::MAX)
            .await
            .unwrap();
        assert_eq!(report.downloaded, [(a, crate::plan::Want::Upcoming)]);
        assert_eq!(
            lib.episodes(id).unwrap()[0].download,
            DownloadState::Complete
        );
        let file = lib.downloads().unwrap()[0].id;
        assert_eq!(file, a);
        // Nothing more to do: it's there.
        assert_eq!(
            lib.run_download_plan(10 << 30, false, &[], usize::MAX)
                .await
                .unwrap(),
            PlanReport::default()
        );
        // Not played yet: kept.
        assert_eq!(lib.run_cleanup(&[]).unwrap(), []);
        // Played two days ago: deleted, and no longer downloaded.
        lib.mark_played(a, true).unwrap();
        lib.with_db(|db| {
            db.conn()
                .execute(
                    "UPDATE episode_state SET played_at = played_at - 2 * 86400",
                    [],
                )
                .unwrap();
        });
        let path = lib.download_row(a).unwrap().path;
        let path = std::path::PathBuf::from(path.unwrap());
        assert!(path.exists());
        assert_eq!(
            lib.run_cleanup(&[]).unwrap(),
            [(a, crate::plan::Delete::Played)]
        );
        assert!(!path.exists());
        assert_eq!(lib.episodes(id).unwrap()[0].download, DownloadState::None);
        assert_eq!(lib.run_cleanup(&[]).unwrap(), []);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unfinished_download_is_listed_with_its_size_and_deleted_like_a_finished_one() {
        let (url, _s) = serve_with(|base| vec![ok(&feed_with_audio(base))]).await;
        let lib = library();
        let id = lib.subscribe(&url).await.unwrap();
        let a = lib.episodes(id).unwrap()[0].id;
        std::fs::create_dir_all(&lib.downloads).unwrap();
        let part = lib.downloads.join(format!("{a}.part"));
        // Stopped part way (e.g. streaming ended): its `.part` stays for a resume.
        let stop = |state: &str| {
            std::fs::write(&part, b"AUDIO").unwrap();
            lib.set_download(
                a,
                state,
                Some(&part),
                &PartInfo {
                    validator: None,
                    total: Some(11),
                },
            )
            .unwrap();
        };
        stop("partial");
        let listed = &lib.downloads().unwrap()[0];
        assert_eq!(
            (listed.download, listed.bytes, listed.on_disk),
            (DownloadState::Partial, Some(11), Some(5))
        );
        // Not played: kept (it's the podcast's next one, and fresh).
        assert_eq!(lib.run_cleanup(&[]).unwrap(), []);
        lib.mark_played(a, true).unwrap();
        lib.with_db(|db| {
            db.conn()
                .execute(
                    "UPDATE episode_state SET played_at = played_at - 2 * 86400",
                    [],
                )
                .unwrap();
        });
        // Held by the player: kept.
        assert_eq!(lib.run_cleanup(&[a]).unwrap(), []);
        // Read from (the player has its `.part` open, unknown to this caller): kept.
        let reader = PartFileSource::new(
            part.clone(),
            part.with_extension("mp3"),
            lib.frontier(a),
            Cancel::default(),
        );
        assert_eq!(lib.run_cleanup(&[]).unwrap(), []);
        drop(reader);
        // Asked for and waiting for a download slot: kept, and listed as waiting.
        let waiting = FullSpeed::new(&lib, a);
        assert!(lib.download_pending(a));
        assert_eq!(lib.run_cleanup(&[]).unwrap(), []);
        assert_eq!(lib.delete_by_user(&[a], &[]).unwrap(), Vec::<i64>::new());
        assert!(part.exists());
        drop(waiting);
        assert!(!lib.download_pending(a));
        assert_eq!(
            lib.run_cleanup(&[]).unwrap(),
            [(a, crate::plan::Delete::Played)]
        );
        assert!(!part.exists());
        assert_eq!(lib.episodes(id).unwrap()[0].download, DownloadState::None);
        assert_eq!(lib.downloads().unwrap(), []);
        // A failed one the user deletes: gone too.
        stop("failed");
        assert_eq!(lib.downloads().unwrap()[0].on_disk, Some(5));
        assert_eq!(lib.delete_by_user(&[a], &[]).unwrap(), [a]);
        assert!(!part.exists());
        assert_eq!(lib.downloads().unwrap(), []);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_download_the_user_deletes_isnt_downloaded_again() {
        let (url, _s) = serve_with(|base| {
            // Serial: its next unplayed episode is wanted, dated or not.
            let feed = format!(
                "<rss version=\"2.0\" xmlns:itunes=\"http://www.itunes.com/dtds/podcast-1.0.dtd\">\
                 <channel><title>Show</title><itunes:type>serial</itunes:type>\
                 <item><guid>a</guid><title>A</title>\
                 <enclosure url=\"{base}/a.mp3\" type=\"audio/mpeg\" length=\"11\"/></item>\
                 </channel></rss>"
            );
            vec![
                ok(&feed),
                response("200 OK", "ETag: \"a1\"\r\n", "AUDIO BYTES"),
                response("200 OK", "ETag: \"a1\"\r\n", "AUDIO BYTES"),
            ]
        })
        .await;
        let lib = library();
        let id = lib.subscribe(&url).await.unwrap();
        let a = lib.episodes(id).unwrap()[0].id;
        lib.run_download_plan(10 << 30, false, &[], usize::MAX)
            .await
            .unwrap();
        let path = std::path::PathBuf::from(lib.download_row(a).unwrap().path.unwrap());
        assert!(path.exists());
        // Held (playing): left alone.
        assert_eq!(lib.delete_by_user(&[a], &[a]).unwrap(), Vec::<i64>::new());
        assert!(path.exists());
        assert_eq!(lib.delete_by_user(&[a], &[]).unwrap(), [a]);
        assert!(!path.exists());
        assert_eq!(lib.episodes(id).unwrap()[0].download, DownloadState::None);
        // Declined: the plan wants it no more (D71)...
        assert_eq!(
            lib.run_download_plan(10 << 30, false, &[], usize::MAX)
                .await
                .unwrap(),
            PlanReport::default()
        );
        // One not deleted (here: nothing left to delete) isn't left declined: so the plan
        // wants it again, as after the user asks for it.
        assert_eq!(lib.delete_by_user(&[a], &[]).unwrap(), Vec::<i64>::new());
        let report = lib
            .run_download_plan(10 << 30, false, &[], usize::MAX)
            .await
            .unwrap();
        assert_eq!(report.downloaded, [(a, crate::plan::Want::Upcoming)]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn playing_skips_a_download_queued_for_a_slot() {
        let (url, _s) = serve_with(|base| {
            vec![
                ok(&feed_with_audio(base)),
                response("200 OK", "ETag: \"a1\"\r\n", "AUDIO BYTES"),
            ]
        })
        .await;
        let lib = Arc::new(library());
        let id = lib.subscribe(&url).await.unwrap();
        let episode = lib.episodes(id).unwrap()[0].id;
        // Both slots taken: a plain download of the episode queues for one...
        let slots = lib.download_slots.acquire_many(2).await.unwrap();
        let queued = {
            let lib = Arc::clone(&lib);
            tokio::spawn(async move { lib.download(episode).await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(lib.downloads().unwrap()[0].download, DownloadState::Queued);
        // ...and playing it doesn't wait behind that queue.
        let file = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            lib.download_for_playback(episode),
        )
        .await
        .expect("playback waited for the queued download")
        .unwrap();
        drop(slots);
        // The queued one then finds it done.
        assert_eq!(queued.await.unwrap().unwrap(), file);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stopped_download_isnt_running() {
        // A server that accepts the file request and never answers.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (feed_url, _s) = serve_seq(vec![ok(&feed_with_audio(&base))]).await;
        let hold = tokio::spawn(async move {
            let (_sock, _) = listener.accept().await.unwrap();
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        });
        let lib = Arc::new(library());
        let id = lib.subscribe(&feed_url).await.unwrap();
        let episode = lib.episodes(id).unwrap()[0].id;
        let task = {
            let lib = Arc::clone(&lib);
            tokio::spawn(async move { lib.download_for_playback(episode).await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(lib.download_progress(episode), Some((0, None)), "running");
        task.abort();
        let _ = task.await;
        assert_eq!(lib.download_progress(episode), None, "stopped");
        hold.abort();
    }

    #[tokio::test]
    async fn download_an_episode() {
        let (url, server) = serve_with(|base| {
            vec![
                ok(&feed_with_audio(base)),
                response("200 OK", "ETag: \"a1\"\r\n", "AUDIO BYTES"),
            ]
        })
        .await;
        let lib = library();
        let id = lib.subscribe(&url).await.unwrap();
        let episode = lib.episodes(id).unwrap()[0].id;
        assert_eq!(lib.download_progress(episode), None, "nothing running");
        // A reader waiting on it makes the download known before it starts.
        let _ = lib.frontier(episode);
        assert_eq!(lib.download_progress(episode), Some((0, None)));
        let file = lib.download(episode).await.unwrap();
        assert_eq!(lib.download_progress(episode), None, "finished");
        assert_eq!(
            lib.downloads().unwrap(),
            [Downloaded {
                id: episode,
                title: "A".into(),
                podcast_title: "Show".into(),
                download: DownloadState::Complete,
                bytes: Some(11),
                on_disk: None,
                position_ms: 0,
            }]
        );
        assert_eq!(std::fs::read(&file).unwrap(), b"AUDIO BYTES");
        assert_eq!(file.extension().unwrap(), "mp3");
        assert!(!file.with_extension("part").exists());
        let (state, path, etag) = download_state(&lib);
        assert_eq!(state, "complete");
        assert_eq!(
            lib.episodes(id).unwrap()[0].download,
            DownloadState::Complete
        );
        assert_eq!(path.as_deref(), Some(file.to_str().unwrap()));
        assert_eq!(etag.as_deref(), Some("\"a1\""));
        // Already there: no request.
        assert_eq!(lib.download(episode).await.unwrap(), file);
        assert_eq!(server.await.unwrap().len(), 2);
        for (stored, state) in [
            ("queued", DownloadState::Queued),
            ("partial", DownloadState::Partial),
        ] {
            lib.with_db(|db| {
                db.conn()
                    .execute("UPDATE cache.episode SET download_state = ?1", [stored])
                    .unwrap();
            });
            assert_eq!(lib.episodes(id).unwrap()[0].download, state);
        }
        assert!(matches!(
            lib.download(999).await,
            Err(LibraryError::NotFound)
        ));
    }

    #[tokio::test]
    async fn a_dropped_download_resumes_from_where_it_stopped() {
        let (url, server) = serve_with(|base| {
            vec![
                ok(&feed_with_audio(base)),
                // Promises 11 bytes, sends 5.
                "HTTP/1.1 200 OK\r\nETag: \"a1\"\r\nContent-Length: 11\r\nConnection: close\r\n\r\nAUDIO".into(),
                response(
                    "206 Partial Content",
                    "ETag: \"a1\"\r\nContent-Range: bytes 5-10/11\r\n",
                    " BYTES",
                ),
            ]
        })
        .await;
        let lib = library();
        let id = lib.subscribe(&url).await.unwrap();
        let file = lib.download(lib.episodes(id).unwrap()[0].id).await.unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"AUDIO BYTES");
        let heads = server.await.unwrap();
        assert!(heads[2].contains("range: bytes=5-"), "{}", heads[2]);
        assert!(heads[2].contains("if-range: \"a1\""), "{}", heads[2]);
    }

    #[tokio::test]
    async fn a_file_that_changes_mid_download_is_never_spliced() {
        // Dynamic ads: the retry gets a different file (200, new ETag) and starts over.
        let (url, _s) = serve_with(|base| {
            vec![
                ok(&feed_with_audio(base)),
                "HTTP/1.1 200 OK\r\nETag: \"a1\"\r\nContent-Length: 11\r\nConnection: close\r\n\r\nAUDIO".into(),
                response("200 OK", "ETag: \"a2\"\r\n", "DIFFERENT AD-FILLED AUDIO"),
            ]
        })
        .await;
        let lib = library();
        let id = lib.subscribe(&url).await.unwrap();
        let file = lib.download(lib.episodes(id).unwrap()[0].id).await.unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"DIFFERENT AD-FILLED AUDIO");
        assert_eq!(download_state(&lib).2.as_deref(), Some("\"a2\""));
    }

    /// Whether `bytes` is a prefix of one version of the DAI episode (never a mix).
    fn one_version(bytes: &[u8]) -> bool {
        (1..=60).any(|v| crate::test_http::dai_body(v).starts_with(bytes))
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_dai_test_server_never_gets_a_spliced_file() {
        // 08: a new body and length on every request, If-Range honoured or ignored, cut
        // connections. Downloaded and streamed bytes always come from one version; a
        // stream that can't go on fails cleanly.
        let (mut completed, mut failed, mut appended) = (0, 0, 0);
        for seed in 0..40 {
            let (url, log) = crate::test_http::serve_dai(feed_with_audio, seed).await;
            let lib = Arc::new(library());
            let id = lib.subscribe(&url).await.unwrap();
            let episode = lib.episodes(id).unwrap()[0].id;
            let mut source = lib.source(episode, Cancel::default()).unwrap();
            let reader = std::thread::spawn(move || {
                let mut out = Vec::new();
                let mut buf = [0; 4096];
                loop {
                    match std::io::Read::read(&mut source, &mut buf) {
                        Ok(0) => return (out, true),
                        Ok(n) => out.extend_from_slice(&buf[..n]),
                        Err(_) => return (out, false),
                    }
                }
            });
            let result = lib.download_for_playback(episode).await;
            let (streamed, ended) = reader.join().unwrap();
            // An honoured continuation of the same file is appended: nothing follows it.
            let log = log.lock().unwrap().clone();
            for (i, honoured) in log.iter().enumerate() {
                if *honoured {
                    assert_eq!(
                        i + 1,
                        log.len(),
                        "seed {seed}: a good continuation was refused"
                    );
                    appended += 1;
                }
            }
            assert!(
                one_version(&streamed),
                "seed {seed}: the stream mixed versions"
            );
            if let Ok(file) = result {
                completed += 1;
                let bytes = std::fs::read(file).unwrap();
                assert!(
                    (1..=60).any(|v| crate::test_http::dai_body(v) == bytes),
                    "seed {seed}: the file isn't one whole version"
                );
                // A stream that read to its end read that same whole file; one that failed
                // (the file started over under it) can open again and read it whole.
                if ended {
                    assert_eq!(streamed, bytes, "seed {seed}");
                } else {
                    let mut again = lib.source(episode, Cancel::default()).unwrap();
                    let mut out = Vec::new();
                    std::io::Read::read_to_end(&mut again, &mut out).unwrap();
                    assert_eq!(out, bytes, "seed {seed}: restarted stream");
                }
            } else {
                failed += 1;
                assert!(
                    !ended,
                    "seed {seed}: a failed download ended the stream as complete"
                );
                let (state, path, _) = download_state(&lib);
                assert_eq!(state, "failed", "seed {seed}");
                let part = std::fs::read(path.unwrap()).unwrap_or_default();
                assert!(
                    one_version(&part),
                    "seed {seed}: the kept part mixed versions"
                );
            }
        }
        // Both ways were exercised.
        assert!(
            completed > 0 && failed > 0 && appended > 0,
            "{completed} completed, {failed} failed, {appended} continuations appended"
        );
    }

    #[tokio::test]
    async fn three_failures_mark_it_failed_and_keep_the_part() {
        let short = "HTTP/1.1 200 OK\r\nETag: \"a1\"\r\nContent-Length: 11\r\nConnection: close\r\n\r\nAUDIO";
        let (url, _s) = serve_with(|base| {
            vec![
                ok(&feed_with_audio(base)),
                short.into(),
                response("503 Service Unavailable", "", ""),
                response("503 Service Unavailable", "", ""),
            ]
        })
        .await;
        let lib = library();
        let id = lib.subscribe(&url).await.unwrap();
        let episode = lib.episodes(id).unwrap()[0].id;
        let err = lib.download(episode).await.unwrap_err();
        assert!(err.to_string().contains("503"), "{err}");
        let (state, path, etag) = download_state(&lib);
        assert_eq!(state, "failed");
        assert_eq!(lib.episodes(id).unwrap()[0].download, DownloadState::Failed);
        assert_eq!(
            std::fs::read(path.unwrap()).unwrap(),
            b"AUDIO",
            "kept for a resume"
        );
        assert_eq!(etag.as_deref(), Some("\"a1\""));
    }

    #[tokio::test]
    async fn two_downloads_of_one_episode_fetch_it_once() {
        let (url, server) = serve_with(|base| {
            vec![
                ok(&feed_with_audio(base)),
                response("200 OK", "ETag: \"a1\"\r\n", "AUDIO BYTES"),
            ]
        })
        .await;
        let lib = library();
        let id = lib.subscribe(&url).await.unwrap();
        let episode = lib.episodes(id).unwrap()[0].id;
        let (a, b) = tokio::join!(lib.download(episode), lib.download(episode));
        assert_eq!(a.unwrap(), b.unwrap());
        assert_eq!(server.await.unwrap().len(), 2, "feed + one download");
    }

    #[tokio::test]
    async fn a_complete_download_whose_file_is_gone_downloads_again() {
        let (url, server) = serve_with(|base| {
            vec![
                ok(&feed_with_audio(base)),
                response("200 OK", "", "FIRST"),
                response("200 OK", "", "AGAIN"),
            ]
        })
        .await;
        let lib = library();
        let id = lib.subscribe(&url).await.unwrap();
        let episode = lib.episodes(id).unwrap()[0].id;
        let file = lib.download(episode).await.unwrap();
        std::fs::remove_file(&file).unwrap();
        let again = lib.download(episode).await.unwrap();
        assert_eq!(std::fs::read(again).unwrap(), b"AGAIN");
        assert_eq!(server.await.unwrap().len(), 3);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_metered_playback_download_stays_ahead_of_the_reader() {
        // No duration in the feed: 16 kB/s, so 32 kB ahead and back at 16 kB (test pacing).
        let audio: Vec<u8> = (0..400_000_u32).map(|i| (i % 251) as u8).collect();
        let (url, heads) = crate::test_http::serve_audio(feed_with_audio, audio.clone()).await;
        let lib = Arc::new(library());
        let id = lib.subscribe(&url).await.unwrap();
        let episode = lib.episodes(id).unwrap()[0].id;
        lib.set_metered(true);
        let frontier = lib.frontier(episode);
        let settled = || async {
            let mut last = u64::MAX;
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                let now = frontier.snapshot().written;
                if now == last {
                    return now;
                }
                last = now;
            }
        };
        let source = lib.source(episode, Cancel::default()).unwrap();
        let downloader = Arc::clone(&lib);
        let task = tokio::spawn(async move { downloader.download_for_playback(episode).await });
        let paused = settled().await;
        // Socket buffers may hold more than was read; the file is what was read.
        assert!(
            (32_000..400_000).contains(&paused),
            "stopped ahead: {paused}"
        );
        // The reader moves on: the download reads on, on the same connection.
        let reader = std::thread::spawn(move || {
            let mut source = source;
            let mut out = vec![0; 150_000];
            std::io::Read::read_exact(&mut source, &mut out).unwrap();
            (source, out)
        });
        let (source, read) = reader.join().unwrap();
        assert_eq!(read, audio[..150_000]);
        let again = settled().await;
        // At least the resume distance past the reader (it may have stopped mid-read).
        assert!(again >= 166_000, "read on: {again}");
        let downloads = || {
            heads
                .lock()
                .unwrap()
                .iter()
                .filter(|h| h.contains("/ep.mp3"))
                .count()
        };
        assert_eq!(
            downloads(),
            1,
            "never asked again: it could be another file"
        );
        // The player lets go: the waiting download ends, its partial file kept.
        drop(source);
        let stopped = task.await.unwrap();
        assert!(matches!(
            stopped,
            Err(LibraryError::Download(DownloadError::Paused))
        ));
        assert_eq!(download_state(&lib).0, "partial");
        // Playing again, paced; a tapped download of it lifts the pacing.
        let source = lib.source(episode, Cancel::default()).unwrap();
        let downloader = Arc::clone(&lib);
        let playback = tokio::spawn(async move { downloader.download_for_playback(episode).await });
        settled().await;
        let file = tokio::time::timeout(std::time::Duration::from_secs(10), lib.download(episode))
            .await
            .expect("not held back by the playback download's pacing")
            .unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), audio);
        assert_eq!(playback.await.unwrap().unwrap(), file);
        drop(source);
    }

    #[test]
    fn pacing_rates_follow_the_file() {
        assert_eq!(bytes_per_s(None, None), 16_000);
        assert_eq!(bytes_per_s(Some(48_000_000), Some(3_000_000)), 16_000);
        assert_eq!(bytes_per_s(Some(1), Some(3_000_000)), 8_000);
        assert_eq!(bytes_per_s(Some(u64::MAX), Some(1_000)), 40_000);
        assert_eq!(bytes_per_s(Some(48_000_000), Some(500)), 16_000);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stream_an_episode_while_it_downloads() {
        let audio = "A".repeat(100_000);
        let body = audio.clone();
        let (url, _s) = serve_with(move |base| {
            vec![
                ok(&feed_with_audio(base)),
                response("200 OK", "ETag: \"a1\"\r\n", &body),
            ]
        })
        .await;
        let lib = Arc::new(library());
        let id = lib.subscribe(&url).await.unwrap();
        let episode = lib.episodes(id).unwrap()[0].id;
        // The reader starts first and waits for the download.
        let mut source = lib.source(episode, Cancel::default()).unwrap();
        let reader = std::thread::spawn(move || {
            let mut out = Vec::new();
            std::io::Read::read_to_end(&mut source, &mut out).unwrap();
            out
        });
        let downloader = Arc::clone(&lib);
        let file = tokio::spawn(async move { downloader.download(episode).await })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reader.join().unwrap(), audio.as_bytes());
        // Downloaded now: the file itself.
        let mut source = lib.source(episode, Cancel::default()).unwrap();
        let mut out = Vec::new();
        std::io::Read::read_to_end(&mut source, &mut out).unwrap();
        assert_eq!(out, std::fs::read(file).unwrap());
        assert!(matches!(
            lib.source(999, Cancel::default()),
            Err(LibraryError::NotFound)
        ));
    }

    #[tokio::test]
    async fn a_failed_download_ends_its_readers() {
        let (url, _s) = serve_with(|base| {
            vec![
                ok(&feed_with_audio(base)),
                response("404 Not Found", "", ""),
                response("404 Not Found", "", ""),
                response("404 Not Found", "", ""),
            ]
        })
        .await;
        let lib = library();
        let id = lib.subscribe(&url).await.unwrap();
        let episode = lib.episodes(id).unwrap()[0].id;
        let mut source = lib.source(episode, Cancel::default()).unwrap();
        assert!(lib.download(episode).await.is_err());
        let err = std::io::Read::read(&mut source, &mut [0u8; 8]).unwrap_err();
        assert!(err.to_string().contains("404"), "{err}");
    }

    #[tokio::test]
    async fn early_download_failures_end_the_stream_and_a_retry_starts_fresh() {
        let lib = library();
        // No such episode: the stream for it ends with the error instead of waiting.
        assert!(lib.download(999).await.is_err());
        assert!(matches!(
            lib.frontier(999).snapshot().end,
            Some(End::Failed(_))
        ));

        let (url, _s) = serve_with(|base| {
            vec![
                ok(&feed_with_audio(base)),
                response("404 Not Found", "", ""),
                response("404 Not Found", "", ""),
                response("404 Not Found", "", ""),
            ]
        })
        .await;
        let id = lib.subscribe(&url).await.unwrap();
        let episode = lib.episodes(id).unwrap()[0].id;
        assert!(lib.download(episode).await.is_err());
        // Played again: the new source doesn't inherit the old failure.
        let _source = lib.source(episode, Cancel::default()).unwrap();
        assert_eq!(lib.frontier(episode).snapshot().end, None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_whole_part_left_by_a_crash_streams_at_once() {
        let (url, server) = serve_with(|base| vec![ok(&feed_with_audio(base))]).await;
        let lib = Arc::new(library());
        let id = lib.subscribe(&url).await.unwrap();
        let episode = lib.episodes(id).unwrap()[0].id;
        // The process died after the last byte, before the rename.
        std::fs::create_dir_all(&lib.downloads).unwrap();
        std::fs::write(lib.downloads.join(format!("{episode}.part")), b"WHOLE").unwrap();
        lib.set_download(
            episode,
            "partial",
            Some(&lib.downloads.join(format!("{episode}.part"))),
            &PartInfo {
                validator: Some("\"v\"".into()),
                total: Some(5),
            },
        )
        .unwrap();
        let mut source = lib.source(episode, Cancel::default()).unwrap();
        lib.download_for_playback(episode).await.unwrap();
        let mut out = Vec::new();
        std::io::Read::read_to_end(&mut source, &mut out).unwrap();
        assert_eq!(out, b"WHOLE");
        assert_eq!(server.await.unwrap().len(), 1, "no request for the audio");
    }

    #[tokio::test]
    async fn unsubscribe_removes_everything_of_the_podcast() {
        let (url, _s) = serve_with(|base| {
            vec![
                ok(&feed_with_audio(base)),
                response("200 OK", "ETag: \"a1\"\r\n", "AUDIO"),
                ok(&feed_xml(&[("b", "B")], "")),
            ]
        })
        .await;
        let lib = library();
        let id = lib.subscribe(&format!("{url}/a")).await.unwrap();
        let episode = lib.episodes(id).unwrap()[0].id;
        let file = lib.download(episode).await.unwrap();
        let other = lib.subscribe(&format!("{url}/b")).await.unwrap();
        lib.with_db(|db| {
            db.conn()
                .execute(
                    "INSERT INTO episode_state (subscription_id, guid, position_ms, state_updated_at)
                       VALUES (?1, 'a', 5000, 1)",
                    [id],
                )
                .unwrap();
        });
        assert_eq!(lib.podcast_of(episode).unwrap(), id);
        lib.unsubscribe(id).unwrap();
        assert!(!file.exists(), "its download is deleted");
        assert_eq!(
            lib.podcasts()
                .unwrap()
                .iter()
                .map(|p| p.id)
                .collect::<Vec<_>>(),
            [other]
        );
        let states: i64 = sql(&lib, "SELECT count(*) FROM episode_state");
        let episodes: i64 = sql(&lib, "SELECT count(*) FROM cache.episode");
        assert_eq!(
            (states, episodes),
            (0, 1),
            "the other podcast's episode stays"
        );
        assert!(matches!(lib.unsubscribe(id), Err(LibraryError::NotFound)));
        assert!(matches!(
            lib.podcast_of(episode),
            Err(LibraryError::NotFound)
        ));
    }

    #[tokio::test]
    async fn a_refresh_landing_after_unsubscribe_writes_nothing() {
        let (url, _s) = serve_seq(vec![ok(&feed_xml(&[("a", "A")], ""))]).await;
        let lib = library();
        let id = lib.subscribe(&url).await.unwrap();
        lib.unsubscribe(id).unwrap();
        // What a refresh still on the network would write afterwards.
        let feed = crate::feed::parse(feed_xml(&[("a", "A")], "").as_bytes()).unwrap();
        let new = lib
            .with_db(|db| write_cache(db, id, &feed, &Validators::default()))
            .unwrap();
        assert_eq!(new, 0);
        let feeds: i64 = sql(&lib, "SELECT count(*) FROM cache.feed");
        assert_eq!(feeds, 0);
    }

    #[tokio::test]
    async fn a_reused_id_starts_clean() {
        let (url, _s) = serve_seq(vec![
            ok(&feed_xml(&[("a", "A")], "")),
            ok(&feed_xml(&[("b", "B")], "")),
        ])
        .await;
        let lib = library();
        let id = lib.subscribe(&format!("{url}/one")).await.unwrap();
        // Leftover cache rows under the id (as if written after an unsubscribe).
        lib.with_db(|db| {
            db.conn()
                .execute_batch(
                    "DELETE FROM subscription;
                 INSERT INTO cache.episode (subscription_id, guid, title, enclosure_url)
                   VALUES (1, 'stale', 'Stale', 'https://e/s.mp3');",
                )
                .unwrap();
        });
        let again = lib.subscribe(&format!("{url}/two")).await.unwrap();
        assert_eq!(again, id, "SQLite reuses the id");
        let guids: Vec<String> = lib
            .episodes(again)
            .unwrap()
            .into_iter()
            .map(|e| e.guid)
            .collect();
        assert_eq!(guids, ["b"]);
        // A stale "complete" for an episode that isn't downloaded is reset for its reader.
        let episode = lib.episodes(again).unwrap()[0].id;
        lib.frontier(episode).finish(End::Complete);
        let _source = lib.source(episode, Cancel::default()).unwrap();
        assert_eq!(lib.frontier(episode).snapshot().end, None);
    }

    #[tokio::test]
    async fn positions_and_the_last_played_episode() {
        let (url, _s) = serve_seq(vec![
            ok(&feed_xml(&[("a", "A"), ("b", "B")], "")),
            ok(&feed_xml(&[("a", "A"), ("b", "B")], "")),
        ])
        .await;
        let lib = library();
        let id = lib.subscribe(&url).await.unwrap();
        let episodes = lib.episodes(id).unwrap();
        let by_guid = |g: &str| episodes.iter().find(|e| e.guid == g).unwrap().id;
        let (a, b) = (by_guid("a"), by_guid("b"));
        assert_eq!(lib.position(a).unwrap(), 0);
        assert_eq!(lib.last_played().unwrap(), None);
        lib.save_position(a, 61_000).unwrap();
        lib.save_position(a, 62_000).unwrap();
        lib.set_last_played(a).unwrap();
        lib.set_last_played(b).unwrap();
        lib.set_last_played(a).unwrap();
        assert_eq!(lib.position(a).unwrap(), 62_000);
        let shown: Vec<(String, u64)> = lib
            .episodes(id)
            .unwrap()
            .into_iter()
            .map(|e| (e.guid, e.position_ms))
            .collect();
        assert!(shown.contains(&("a".into(), 62_000)) && shown.contains(&("b".into(), 0)));
        assert_eq!(
            lib.last_played().unwrap(),
            Some(LastPlayed {
                episode: a,
                title: "A".into(),
                podcast_title: "Show".into(),
                position_ms: 62_000
            })
        );
        // Survives a refresh (L2) and ignores episodes that aren't there.
        lib.refresh(id).await.unwrap();
        assert_eq!(lib.position(a).unwrap(), 62_000);
        lib.save_position(999, 5).unwrap();
        lib.set_last_played(999).unwrap();
        assert_eq!(lib.last_played().unwrap().map(|l| l.episode), Some(a));
    }

    #[tokio::test]
    async fn marking_played_and_the_rule_inputs() {
        let (url, _s) = serve_seq(vec![ok(&feed_xml(&[("a", "A")], ""))]).await;
        let lib = library();
        let id = lib.subscribe(&url).await.unwrap();
        let a = lib.episodes(id).unwrap()[0].id;
        lib.save_position(a, 90_000).unwrap();
        lib.mark_played(a, true).unwrap();
        let e = &lib.episodes(id).unwrap()[0];
        assert!(e.played);
        assert_eq!(e.position_ms, 0, "played starts over");
        lib.mark_played(a, false).unwrap();
        lib.save_position(a, 5_000).unwrap();
        lib.mark_played(a, false).unwrap();
        let e = &lib.episodes(id).unwrap()[0];
        assert!(!e.played);
        assert_eq!(e.position_ms, 5_000, "unplayed keeps the position");
        assert_eq!(lib.played_rule_inputs(a).unwrap(), (30, false));
        assert_eq!(lib.skip_and_tail(id).unwrap(), (0, 30));
        lib.set_skip_and_tail(id, 45, 0).unwrap();
        assert_eq!(lib.skip_and_tail(id).unwrap(), (45, 0));
        assert!(matches!(
            lib.played_rule_inputs(9),
            Err(LibraryError::NotFound)
        ));
        assert!(matches!(lib.skip_and_tail(9), Err(LibraryError::NotFound)));
        assert!(matches!(
            lib.set_skip_and_tail(9, 0, 0),
            Err(LibraryError::NotFound)
        ));
        // A fresh episode marked played gets its row.
        lib.mark_played(a, true).unwrap();
        let played: i64 = sql(&lib, "SELECT count(*) FROM episode_state WHERE played = 1");
        assert_eq!(played, 1);
        // Played: positions aren't saved over the reset (it plays on after a mark)...
        lib.save_position(a, 7_000).unwrap();
        assert_eq!(lib.position(a).unwrap(), 0);
        // ...until it's played again, which makes it unplayed.
        lib.begin_listening(a).unwrap();
        assert!(!lib.episodes(id).unwrap()[0].played);
        lib.save_position(a, 7_000).unwrap();
        assert_eq!(lib.position(a).unwrap(), 7_000);
    }

    /// `c` (the only new episode left) leaves `new` when dated before the window, and an
    /// undated one counts from when it was first seen (D67). Leaves `c` dated 3 days ago.
    fn check_new_window(lib: &Library, c: i64) {
        let ids = |l: Vec<Listed>| l.into_iter().map(|e| e.id).collect::<Vec<_>>();
        // Published before the window: not new any more.
        let date_c = |days: i64| {
            lib.with_db(|db| {
                db.conn().execute(
                    "UPDATE cache.episode SET published_at = ?1 WHERE id = ?2",
                    [now() - days * 86_400, c],
                )
            })
            .unwrap();
        };
        date_c(NEW_DAYS + 1);
        assert_eq!(lib.listed(Listing::New, 10).unwrap(), []);
        // A wider window (D83) takes it in, also in the podcast's count.
        lib.set_new_list(NewList {
            count: 30,
            days: 30,
        })
        .unwrap();
        assert_eq!(ids(lib.listed(Listing::New, 10).unwrap()), [c]);
        assert_eq!(lib.podcasts().unwrap()[0].new_episodes, 1);
        lib.set_new_list(NewList::default()).unwrap();
        // Undated: new while first seen within the window (refresh set it to now, D67).
        let sql = |q: String| lib.with_db(|db| db.conn().execute_batch(&q)).unwrap();
        sql(format!(
            "UPDATE cache.episode SET published_at = NULL WHERE id = {c}"
        ));
        assert_eq!(ids(lib.listed(Listing::New, 10).unwrap()), [c]);
        sql(format!(
            "UPDATE cache.episode SET first_seen_at = {} WHERE id = {c}",
            now() - (NEW_DAYS + 1) * 86_400
        ));
        assert_eq!(lib.listed(Listing::New, 10).unwrap(), []);
        date_c(3);
    }

    #[tokio::test]
    async fn the_next_episode_follows_order_played_and_the_setting() {
        let (url, _s) = serve_seq(vec![ok(&feed_xml(
            &[("c", "C"), ("b", "B"), ("a", "A")],
            "<itunes:type>serial</itunes:type>",
        ))])
        .await;
        let lib = library();
        let id = lib.subscribe(&url).await.unwrap();
        let eps = lib.episodes(id).unwrap();
        let by = |g: &str| eps.iter().find(|e| e.guid == g).unwrap().id;
        let (a, b, c) = (by("a"), by("b"), by("c"));
        assert_eq!(
            lib.next_episode(a).unwrap(),
            Some(b),
            "serial: oldest first"
        );
        lib.mark_played(b, true).unwrap();
        assert_eq!(
            lib.next_episode(a).unwrap(),
            Some(c),
            "played ones are passed over"
        );
        assert_eq!(lib.next_episode(c).unwrap(), None, "a serial ends");
        assert!(lib.auto_play_next(id).unwrap());
        lib.set_auto_play_next(id, false).unwrap();
        assert_eq!(lib.next_episode(a).unwrap(), None, "auto-play off");
        assert!(matches!(lib.next_episode(999), Err(LibraryError::NotFound)));
        assert_eq!(lib.titles(a).unwrap(), ("A".into(), "Show".into()));
        let d = lib.episode_details(a).unwrap();
        assert_eq!(
            (d.id, d.podcast, d.title.as_str(), d.podcast_title.as_str()),
            (a, id, "A", "Show")
        );
        assert!(!d.played && d.position_ms == 0 && d.download == DownloadState::None);
        assert!(matches!(
            lib.episode_details(999),
            Err(LibraryError::NotFound)
        ));
        // Listings: b is played; a and c are new (published within NEW_DAYS). A start makes
        // a in progress.
        lib.with_db(|db| {
            db.conn().execute(
                "UPDATE cache.episode SET published_at = ?1",
                [now() - 3 * 86_400],
            )
        })
        .unwrap();
        let ids = |l: Vec<Listed>| {
            let mut ids: Vec<i64> = l.into_iter().map(|e| e.id).collect();
            ids.sort_unstable();
            ids
        };
        let mut new = vec![a, c];
        new.sort_unstable();
        assert_eq!(ids(lib.listed(Listing::New, 10).unwrap()), new);
        // The podcasts page counts the same episodes (D70).
        let counted = || lib.podcasts().unwrap()[0].new_episodes;
        assert_eq!(counted(), 2);
        assert_eq!(lib.listed(Listing::InProgress, 10).unwrap(), []);
        assert_eq!(lib.podcasts().unwrap()[0].in_progress, 0);
        lib.save_position(a, 5_000).unwrap();
        assert_eq!(ids(lib.listed(Listing::InProgress, 10).unwrap()), [a]);
        // With where it stopped, and counted on its podcast (D87).
        assert_eq!(
            lib.listed(Listing::InProgress, 10).unwrap()[0].position_ms,
            5_000
        );
        assert_eq!(lib.podcasts().unwrap()[0].in_progress, 1);
        let new = lib.listed(Listing::New, 1).unwrap();
        assert_eq!((new[0].id, new[0].podcast_title.as_str()), (c, "Show"));
        // Listened to back at 0:00, or finished and marked unplayed: not new.
        lib.save_position(a, 0).unwrap();
        assert_eq!(ids(lib.listed(Listing::New, 10).unwrap()), [c]);
        assert_eq!(counted(), 1);
        check_new_window(&lib, c);
        // Downloads: under way first, then finished; episodes without one aren't listed.
        lib.with_db(|db| {
            db.conn()
                .execute_batch(&format!(
                    "UPDATE cache.episode SET download_state = 'complete', downloaded_at = 5 WHERE id = {a};
                     UPDATE cache.episode SET download_state = 'partial' WHERE id = {b};"
                ))
                .unwrap();
        });
        let downloads: Vec<i64> = lib.downloads().unwrap().iter().map(|d| d.id).collect();
        assert_eq!(downloads, [b, a]);
        lib.checkpoint().unwrap();
        assert!(!lib.cache_missing().unwrap());
        lib.with_db(|db| db.conn().execute("DELETE FROM cache.feed", []).unwrap());
        assert!(lib.cache_missing().unwrap(), "as after a restore");
        assert!(matches!(lib.titles(999), Err(LibraryError::NotFound)));
        assert!(matches!(
            lib.set_auto_play_next(999, true),
            Err(LibraryError::NotFound)
        ));
    }

    #[tokio::test]
    async fn a_preview_reads_a_feed_without_subscribing() {
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image::RgbImage::new(600, 600))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let png = png.into_inner();
        let (url, _s) = serve_with(|base| {
            let mut art = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                png.len()
            )
            .into_bytes();
            art.extend_from_slice(&png);
            let feed = format!(
                "<rss version=\"2.0\" xmlns:itunes=\"http://www.itunes.com/dtds/podcast-1.0.dtd\">\
                 <channel><title>Show</title><itunes:author>Host</itunes:author>\
                 <description>&lt;p&gt;About &amp;amp; more&lt;/p&gt;</description>\
                 <itunes:image href=\"{base}/art.png\"/>\
                 <item><guid>a</guid><title>Old</title><pubDate>Mon, 01 Dec 2025 10:00:00 GMT</pubDate>\
                 <enclosure url=\"{base}/a.mp3\" type=\"audio/mpeg\"/></item>\
                 <item><guid>b</guid><title>New</title><pubDate>Mon, 01 Dec 2026 10:00:00 GMT</pubDate>\
                 <itunes:duration>90</itunes:duration>\
                 <enclosure url=\"{base}/b.mp3\" type=\"audio/mpeg\"/></item>\
                 <item><guid>c</guid><title>Undated</title>\
                 <enclosure url=\"{base}/c.mp3\" type=\"audio/mpeg\"/></item>\
                 </channel></rss>"
            );
            vec![ok(&feed).into_bytes(), art]
        })
        .await;
        let lib = library();
        let p = lib.preview(&format!("{url}/feed"), 2).await.unwrap();
        assert_eq!(
            (p.title.as_str(), p.author.as_deref()),
            ("Show", Some("Host"))
        );
        assert_eq!(p.description.as_deref(), Some("About & more"));
        let titles: Vec<_> = p.episodes.iter().map(|e| e.title.as_str()).collect();
        assert_eq!(
            titles,
            ["New", "Old"],
            "newest first, at most 2, undated last"
        );
        assert_eq!(p.episodes[0].duration_ms, Some(90_000));
        assert_eq!(lib.podcasts().unwrap(), [], "nothing subscribed");
        // Its artwork, through the store like a podcast's.
        // Its artwork: in search's scratch folder, fetched once, gone with a clear.
        let art_url = p.artwork_url.unwrap();
        let art = lib.artwork_for_url(&art_url).await.unwrap().unwrap();
        assert!(art.exists());
        assert!(art.original.starts_with(lib.search_artwork_dir()));
        assert_eq!(
            lib.artwork_for_url(&art_url).await.unwrap(),
            Some(art.clone())
        );
        lib.clear_search_artwork();
        assert!(!art.exists());
        assert_eq!(lib.artwork_for_url("  ").await.unwrap(), None);
    }

    #[tokio::test]
    async fn artwork_is_fetched_once_and_episodes_fall_back_to_the_podcast() {
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image::RgbImage::new(1500, 1500))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let png = png.into_inner();
        let (url, server) = serve_with(|base| {
            let mut art = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                png.len()
            )
            .into_bytes();
            art.extend_from_slice(&png);
            vec![
                ok(&feed_xml(
                    &[("a", "A")],
                    &format!("<itunes:image href=\"{base}/art.png\"/>"),
                ))
                .into_bytes(),
                art,
            ]
        })
        .await;
        let lib = library();
        let id = lib.subscribe(&format!("{url}/feed")).await.unwrap();
        let a = lib.episodes(id).unwrap()[0].id;
        // Nothing stored yet: browsers get nothing, and nothing is fetched (D86).
        assert_eq!(lib.stored_podcast_artwork(id).unwrap(), None);
        assert_eq!(lib.stored_episode_artwork(a).unwrap(), None);
        assert_eq!(lib.stored_episode_artwork(999).unwrap(), None);
        let stored = lib.podcast_artwork(id).await.unwrap().unwrap();
        assert_eq!(
            lib.stored_podcast_artwork(id).unwrap(),
            Some(stored.clone())
        );
        assert_eq!(
            lib.stored_episode_artwork(a).unwrap(),
            Some(stored.clone()),
            "the podcast's"
        );
        assert_eq!((stored.width, stored.height), (1500, 1500));
        assert!(stored.exists());
        // The episode has none of its own: the podcast's, from the store (no new request).
        assert_eq!(lib.episode_artwork(a).await.unwrap(), Some(stored.clone()));
        assert_eq!(server.await.unwrap().len(), 2);
        assert!(matches!(
            lib.podcast_artwork(999).await,
            Err(LibraryError::NotFound)
        ));
        assert!(matches!(
            lib.episode_artwork(999).await,
            Err(LibraryError::NotFound)
        ));
        std::fs::remove_dir_all(stored.original.parent().unwrap()).unwrap();
    }

    #[tokio::test]
    async fn an_episode_whose_own_artwork_fails_shows_its_podcasts() {
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(image::RgbImage::new(64, 64))
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let png = png.into_inner();
        let (url, _s) = serve_with(|base| {
            let feed = format!(
                "<rss version=\"2.0\" xmlns:itunes=\"http://www.itunes.com/dtds/podcast-1.0.dtd\">\
                 <channel><title>Show</title><itunes:image href=\"{base}/show.png\"/>\
                 <item><guid>a</guid><title>A</title><itunes:image href=\"{base}/gone.png\"/>\
                 <enclosure url=\"https://e/a.mp3\" type=\"audio/mpeg\"/></item></channel></rss>"
            );
            let mut art = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                png.len()
            )
            .into_bytes();
            art.extend_from_slice(&png);
            vec![
                ok(&feed).into_bytes(),
                response("404 Not Found", "", "").into_bytes(),
                art,
            ]
        })
        .await;
        let lib = library();
        let id = lib.subscribe(&format!("{url}/feed")).await.unwrap();
        let a = lib.episodes(id).unwrap()[0].id;
        let stored = lib.episode_artwork(a).await.unwrap().unwrap();
        assert_eq!((stored.width, stored.height), (64, 64), "the podcast's");
        std::fs::remove_dir_all(stored.original.parent().unwrap()).unwrap();
    }

    #[tokio::test]
    async fn no_artwork_is_none_and_a_bad_image_is_an_error() {
        let (url, _s) = serve_with(|base| {
            vec![
                ok(&feed_xml(&[("a", "A")], "")),
                ok(&feed_xml(
                    &[("b", "B")],
                    &format!("<itunes:image href=\"{base}/art.png\"/>"),
                )),
                ok("not an image"),
            ]
        })
        .await;
        let lib = library();
        let plain = lib.subscribe(&format!("{url}/plain")).await.unwrap();
        assert_eq!(lib.podcast_artwork(plain).await.unwrap(), None);
        let broken = lib.subscribe(&format!("{url}/broken")).await.unwrap();
        assert!(matches!(
            lib.podcast_artwork(broken).await,
            Err(LibraryError::Artwork(_))
        ));
        // Not fetched again for a day (the server has nothing more to send).
        assert!(matches!(
            lib.podcast_artwork(broken).await,
            Err(LibraryError::Artwork(ArtworkError::Unreadable(m))) if m.contains("recently")
        ));
    }

    #[tokio::test]
    async fn speed_and_order_per_podcast() {
        let (url, _s) = serve_seq(vec![ok(&feed_xml(&[("a", "A")], ""))]).await;
        let lib = library();
        let id = lib.subscribe(&url).await.unwrap();
        assert!(
            (lib.podcast_speed(id).unwrap() - 1.0).abs() < f32::EPSILON,
            "1.0x until changed"
        );
        lib.set_podcast_speed(id, 1.3).unwrap();
        assert!((lib.podcast_speed(id).unwrap() - 1.3).abs() < 1e-6);
        assert_eq!(lib.chosen_order(id).unwrap(), None);
        lib.set_episode_order(id, Some(EpisodeOrder::OldestFirst))
            .unwrap();
        assert_eq!(
            lib.chosen_order(id).unwrap(),
            Some(EpisodeOrder::OldestFirst)
        );
        assert!(matches!(lib.podcast_speed(9), Err(LibraryError::NotFound)));
        assert!(matches!(
            lib.set_podcast_speed(9, 1.0),
            Err(LibraryError::NotFound)
        ));
        assert!(matches!(lib.chosen_order(9), Err(LibraryError::NotFound)));
    }

    #[test]
    fn download_extensions() {
        assert_eq!(extension("https://e/a/ep.MP3?x=1"), "mp3");
        assert_eq!(extension("https://e/a/ep.m4a"), "m4a");
        assert_eq!(extension("https://e/a/episode"), "audio");
        assert_eq!(extension("https://e/a/ep.toolongext"), "audio");
        assert_eq!(extension("not a url"), "audio");
    }

    #[tokio::test]
    async fn new_episodes_get_ids_in_release_order() {
        // Released together (same date), listed newest first: C, B, A.
        let (url, _s) = serve_seq(vec![ok(&feed_xml(
            &[("c", "C"), ("b", "B"), ("a", "A")],
            "",
        ))])
        .await;
        let lib = library();
        let id = lib.subscribe(&url).await.unwrap();
        let by_id: Vec<String> = lib
            .episodes(id)
            .unwrap()
            .into_iter()
            .map(|e| e.guid)
            .collect();
        assert_eq!(by_id, ["c", "b", "a"], "newest (highest id) first");
    }

    #[test]
    fn an_oldest_first_feed_keeps_its_order() {
        let ep = |guid: &str, at| crate::feed::ParsedEpisode {
            guid: guid.into(),
            title: String::new(),
            description: None,
            published_at: at,
            season: None,
            number: None,
            duration_ms: None,
            enclosure_url: String::new(),
            enclosure_type: None,
            enclosure_length: None,
            artwork_url: None,
        };
        let feed = |episodes| ParsedFeed {
            title: String::new(),
            author: None,
            description: None,
            artwork_url: None,
            itunes_type: None,
            new_feed_url: None,
            episodes,
        };
        let asc = feed(vec![ep("a", Some(1)), ep("b", None), ep("c", Some(3))]);
        let guids: Vec<&str> = release_order(&asc)
            .iter()
            .map(|e| e.guid.as_str())
            .collect();
        assert_eq!(guids, ["a", "b", "c"]);
        // A pinned old trailer on top of a newest-first feed: still newest first.
        let pinned = feed(vec![
            ep("trailer", Some(1)),
            ep("e3", Some(30)),
            ep("e2", Some(20)),
            ep("e1", Some(10)),
        ]);
        let guids: Vec<&str> = release_order(&pinned)
            .iter()
            .map(|e| e.guid.as_str())
            .collect();
        assert_eq!(guids, ["e1", "e2", "e3", "trailer"]);
        let undated = feed(vec![ep("c", None), ep("b", None), ep("a", None)]);
        let guids: Vec<&str> = release_order(&undated)
            .iter()
            .map(|e| e.guid.as_str())
            .collect();
        assert_eq!(guids, ["a", "b", "c"], "no dates: newest first assumed");
    }

    #[tokio::test]
    async fn refresh_all_reports_each_podcast() {
        let (url, _s) = serve_seq(vec![
            ok(&feed_xml(&[("a", "A")], "")),
            ok(&feed_xml(&[("b", "B")], "")),
        ])
        .await;
        let lib = Arc::new(library());
        let a = lib.subscribe(&format!("{url}/a")).await.unwrap();
        let b = lib.subscribe(&format!("{url}/b")).await.unwrap();
        // The server is done: every refresh now fails to connect, except one we script.
        let (url2, _s2) = serve_seq(vec![ok(&feed_xml(&[("a", "A"), ("a2", "A2")], ""))]).await;
        lib.with_db(|db| {
            db.conn()
                .execute(
                    "UPDATE subscription SET feed_url = ?1 WHERE id = ?2",
                    params![url2, a],
                )
                .unwrap();
        });
        let report = Arc::clone(&lib).refresh_all().await.unwrap();
        assert_eq!((report.updated, report.new_episodes), (1, 1));
        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.failed[0].0, b);
        assert!(
            report.failed[0].1.starts_with("network error"),
            "{:?}",
            report.failed
        );
    }

    #[tokio::test]
    async fn a_failed_cache_write_undoes_the_subscription() {
        let (url, _s) = serve_seq(vec![ok(&feed_xml(&[("a", "A")], ""))]).await;
        let lib = library();
        lib.with_db(|db| db.conn().execute_batch("DROP TABLE cache.episode").unwrap());
        assert!(matches!(
            lib.subscribe(&url).await,
            Err(LibraryError::Db(_))
        ));
        let n: i64 = sql(&lib, "SELECT count(*) FROM subscription");
        assert_eq!(n, 0);
    }

    #[tokio::test]
    async fn untitled_podcasts_sort_by_url() {
        let untitled = "<rss version=\"2.0\"><channel><item><guid>a</guid>\
            <enclosure url=\"https://e/a.mp3\" type=\"audio/mpeg\"/></item></channel></rss>";
        let alpha =
            feed_xml(&[("b", "B")], "").replace("<title>Show</title>", "<title>Alpha</title>");
        let (url, _s) = serve_seq(vec![ok(untitled), ok(&alpha)]).await;
        let lib = library();
        lib.subscribe(&format!("{url}/zzz")).await.unwrap();
        lib.subscribe(&format!("{url}/b")).await.unwrap();
        let titles: Vec<String> = lib
            .podcasts()
            .unwrap()
            .into_iter()
            .map(|p| p.title)
            .collect();
        // By its URL ("http://…"), the untitled one comes after "Alpha", not first.
        assert_eq!(titles, ["Alpha", ""]);
    }
}
