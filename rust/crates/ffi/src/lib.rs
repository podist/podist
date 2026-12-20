// SPDX-License-Identifier: GPL-3.0-or-later
//! UniFFI surface for the Android app. The only crate Kotlin sees.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use audio_engine::decode::{Decoder, SymphoniaDecoder};
use audio_engine::pipeline::clamp_speed;
use audio_engine::sink::Sink;
use podist_core::db::Db;
use podist_core::library::{self, Library, LibraryError};
use podist_core::net::{Http, NetError};
use podist_core::policy::{PlaybackEnd, StartKind, is_played, skip_start_ms};
use podist_core::search::{Search, SearchError};
use podist_core::skip::{self, SNAP_WITHIN_MS, Silence, snap_start};
use podist_core::stream::Cancel;
use tokio::runtime::{Handle, Runtime};
use tokio::task::{JoinError, JoinHandle};

#[cfg(target_os = "android")]
mod android_init;
mod player;
mod silences;

pub use player::{AppEvents, PlaybackState, PlayerState, SkipDirection};
use player::{Jump, Opened, Player, Report, SinkFactory};
use silences::Silences;

uniffi::setup_scaffolding!();

/// The podist version.
#[uniffi::export]
#[must_use]
pub fn version() -> String {
    podist_core::version().to_owned()
}

/// The speed after `current` on the notification's speed button (D44).
#[uniffi::export]
#[must_use]
pub fn next_speed_preset(current: f32) -> f32 {
    podist_core::policy::next_speed_preset(current)
}

/// Settings Kotlin passes to [`App::new`]. Fields are added as features need them (01).
#[derive(Debug, uniffi::Record)]
pub struct AppConfig {
    pub user_agent: String,
    /// Where `userdata.db` and `cache.db` live (the app's private files dir).
    pub data_dir: String,
    /// Where downloaded episodes go (the app's own external storage, 04).
    pub download_dir: String,
    /// Search endpoint override (tests); `None` for Podcast Index.
    pub search_url: Option<String>,
}

/// A podcast in the library.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PodcastSummary {
    pub id: i64,
    /// Empty until its feed has been read.
    pub title: String,
    pub feed_url: String,
    /// Its episodes on the `new` list, marked on the podcasts page (D70).
    pub new_episodes: u32,
    /// Its episodes in progress, also marked there (D87).
    pub in_progress: u32,
}

/// An episode on the in-progress page (D87): what its row shows.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct InProgressEpisode {
    pub id: i64,
    pub title: String,
    pub podcast_title: String,
    /// Where listening stopped.
    pub position_ms: u64,
    pub duration_ms: Option<i64>,
}

/// An episode of a podcast.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct EpisodeSummary {
    pub id: i64,
    pub title: String,
    /// Unix seconds.
    pub published_at: Option<i64>,
    pub duration_ms: Option<i64>,
    pub download: DownloadState,
    /// Where listening stopped; 0 if never started.
    pub position_ms: u64,
    pub played: bool,
}

/// A podcast's feed read without subscribing, for search's details view (06).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PodcastPreview {
    pub title: String,
    pub author: Option<String>,
    /// Plain text.
    pub description: Option<String>,
    pub artwork_url: Option<String>,
    /// The newest episodes, newest first.
    pub episodes: Vec<PreviewEpisode>,
}

/// An episode in a [`PodcastPreview`].
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PreviewEpisode {
    pub title: String,
    /// Unix seconds.
    pub published_at: Option<i64>,
    pub duration_ms: Option<i64>,
}

/// What an episode's details page shows (D67).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct EpisodeDetails {
    pub id: i64,
    pub podcast: i64,
    pub podcast_title: String,
    pub title: String,
    /// Plain text.
    pub description: Option<String>,
    /// Unix seconds.
    pub published_at: Option<i64>,
    pub duration_ms: Option<i64>,
    pub download: DownloadState,
    pub position_ms: u64,
    pub played: bool,
}

/// An episode across podcasts, for the library's `new` page (06).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NewEpisode {
    pub id: i64,
    pub title: String,
    pub podcast_title: String,
    /// Unix seconds.
    pub published_at: Option<i64>,
    pub duration_ms: Option<i64>,
}

/// Whether an episode's file is here (04).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum DownloadState {
    None,
    Queued,
    Partial,
    Complete,
    Failed,
}

impl From<library::DownloadState> for DownloadState {
    fn from(s: library::DownloadState) -> Self {
        match s {
            library::DownloadState::None => Self::None,
            library::DownloadState::Queued => Self::Queued,
            library::DownloadState::Partial => Self::Partial,
            library::DownloadState::Complete => Self::Complete,
            library::DownloadState::Failed => Self::Failed,
        }
    }
}

/// A podcast found by search.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SearchResult {
    pub title: String,
    pub author: Option<String>,
    pub feed_url: String,
    pub artwork_url: Option<String>,
    pub episode_count: Option<u32>,
}

/// Episode order (03).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum EpisodeOrder {
    OldestFirst,
    NewestFirst,
}

impl From<podist_core::policy::EpisodeOrder> for EpisodeOrder {
    fn from(o: podist_core::policy::EpisodeOrder) -> Self {
        match o {
            podist_core::policy::EpisodeOrder::OldestFirst => Self::OldestFirst,
            podist_core::policy::EpisodeOrder::NewestFirst => Self::NewestFirst,
        }
    }
}

impl From<EpisodeOrder> for podist_core::policy::EpisodeOrder {
    fn from(o: EpisodeOrder) -> Self {
        match o {
            EpisodeOrder::OldestFirst => Self::OldestFirst,
            EpisodeOrder::NewestFirst => Self::NewestFirst,
        }
    }
}

/// A podcast's settings that work so far (06; more come with their features).
#[expect(
    clippy::struct_excessive_bools,
    reason = "a record of the podcast's settings, each an on/off the user sets"
)]
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct PodcastSettings {
    /// The user's choice; `None` follows the feed (`itunes:type`).
    pub order: Option<EpisodeOrder>,
    /// The order in effect.
    pub effective_order: EpisodeOrder,
    /// The last speed used for this podcast (D39).
    pub speed: f32,
    /// Skip this much at the start of an episode (R15); 0 = off.
    pub skip_start_s: u32,
    /// Stopping within this much of the end of a downloaded episode counts as played (03);
    /// 0 = only a true end.
    pub played_tail_s: u32,
    /// Play the next episode when one ends (R5).
    pub auto_play_next: bool,
    /// Smart single tap for this podcast (10); `None` follows the global setting.
    pub smart_single_tap: Option<bool>,
    /// Skip at start snaps to the nearest silence (R15).
    pub skip_start_snap: bool,
    /// Its episodes download automatically (04).
    pub auto_download: bool,
    /// How many unplayed episodes it keeps downloaded (04, D84).
    pub keep_downloaded: u32,
    /// Its new episodes are announced (D85), while `notifications_on`.
    pub notify: bool,
    /// New-episode notifications are on in settings: only then does `notify` count.
    pub notifications_on: bool,
}

/// New episodes to announce (D85): how many, and their podcasts, most first.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NewEpisodeNotice {
    pub count: u32,
    pub podcasts: Vec<String>,
}

/// A node of the browse tree (05): root → in progress, new, podcasts → a podcast.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum BrowseNode {
    Root,
    /// Started and not played, most recently listened first.
    InProgress,
    /// Never listened to and not played, newest first.
    New,
    Podcasts,
    Podcast {
        id: i64,
    },
}

/// A child in the browse tree.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum BrowseItem {
    /// A folder. `title` is empty for the fixed ones (root's children): Kotlin names them.
    /// `artwork`: a podcast's stored 512 px file, if stored (D86).
    /// A podcast's `new_episodes` and `in_progress`, for its subtitle in the car (D95); 0
    /// for the fixed folders.
    Folder {
        node: BrowseNode,
        title: String,
        artwork: Option<String>,
        new_episodes: u32,
        in_progress: u32,
    },
    /// `position_ms`, `duration_ms` and `played`: its progress bar in the car (D95).
    Episode {
        id: i64,
        title: String,
        podcast_title: String,
        /// Its stored 512 px artwork (its own, else its podcast's), if stored (D86).
        artwork: Option<String>,
        position_ms: u64,
        duration_ms: Option<i64>,
        played: bool,
    },
}

/// How many episodes "in progress" lists.
const IN_PROGRESS_LISTED: u32 = 50;

/// Which artwork file (03): the original, or a size derived from it by its long edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ArtworkSize {
    /// Untouched: now playing at full resolution (R9).
    Original,
    /// 1080 px.
    Large,
    /// 512 px: the notification and Android Auto.
    Medium,
    /// 192 px: lists.
    Small,
}

impl From<ArtworkSize> for podist_core::artwork::Size {
    fn from(size: ArtworkSize) -> Self {
        match size {
            ArtworkSize::Original => Self::Original,
            ArtworkSize::Large => Self::Large,
            ArtworkSize::Medium => Self::Medium,
            ArtworkSize::Small => Self::Small,
        }
    }
}

/// An episode with a download (the downloads view).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DownloadItem {
    pub id: i64,
    pub title: String,
    pub podcast_title: String,
    pub download: DownloadState,
    /// A download of it is running now.
    pub running: bool,
    /// Bytes on disk: the running download's progress, the finished file's length, or how
    /// much of a stopped or failed one is kept for a resume.
    pub bytes: Option<u64>,
    /// The file's length, if known.
    pub total: Option<u64>,
    /// Where listening stopped; 0 if never started.
    pub position_ms: u64,
}

/// Why a wanted episode wasn't downloaded (04).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum SkipReason {
    OverBudget,
    Metered,
    /// It failed less than a day ago: tried again after that.
    FailedRecently,
}

/// Why an episode is in the download status (D91): why a download is held, why one will
/// download, or why a wanted one is waiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum StatusReason {
    /// Auto-play picks it next.
    Next,
    /// In progress, listened to in the last 7 days.
    InProgress,
    /// One of an active podcast's next unplayed episodes.
    Upcoming,
    /// Playing (or played last), not finished: never deleted.
    Playing,
    /// The user keeps it.
    Kept,
    /// Played: deleted a day after.
    Played,
    /// Held for none of these: deleted after 30 days untouched, or to make room.
    Other,
    /// Will download: the user asked for it.
    Asked,
    /// Waiting: past the size cap or the device's free space.
    OverBudget,
    /// Waiting: on mobile data.
    Metered,
    /// Waiting: it failed less than a day ago.
    FailedRecently,
}

/// An episode in the download status.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct StatusEpisode {
    pub id: i64,
    pub title: String,
    pub podcast_title: String,
    pub reason: StatusReason,
    /// Downloading now (or queued): only in `to_download`.
    pub downloading: bool,
}

/// The download status (D91; settings › downloads): what's downloaded and why, what will
/// download next, and what's wanted but waiting, and why.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DownloadStatus {
    pub downloaded: Vec<StatusEpisode>,
    /// What the downloads take now.
    pub used_bytes: u64,
    pub cap_bytes: u64,
    /// What the plan will download, then downloads the user asked for; either may be
    /// running now (`downloading`).
    pub to_download: Vec<StatusEpisode>,
    pub waiting: Vec<StatusEpisode>,
}

impl From<podist_core::plan::Want> for StatusReason {
    fn from(want: podist_core::plan::Want) -> Self {
        match want {
            podist_core::plan::Want::Next => Self::Next,
            podist_core::plan::Want::InProgress => Self::InProgress,
            podist_core::plan::Want::Upcoming => Self::Upcoming,
        }
    }
}

impl From<podist_core::plan::Held> for StatusReason {
    fn from(held: podist_core::plan::Held) -> Self {
        match held {
            podist_core::plan::Held::Wanted(want) => want.into(),
            podist_core::plan::Held::Playing => Self::Playing,
            podist_core::plan::Held::Kept => Self::Kept,
            podist_core::plan::Held::Played => Self::Played,
            podist_core::plan::Held::Other => Self::Other,
        }
    }
}

impl From<podist_core::plan::Skip> for StatusReason {
    fn from(skip: podist_core::plan::Skip) -> Self {
        match skip {
            podist_core::plan::Skip::OverBudget => Self::OverBudget,
            podist_core::plan::Skip::Metered => Self::Metered,
            podist_core::plan::Skip::FailedRecently => Self::FailedRecently,
        }
    }
}

/// Episodes and their reasons, in order.
type StatusIds = Vec<(i64, StatusReason)>;

/// The status's `will download` and `waiting` lists (D91) from the plan and the downloads
/// running or queued now (`active`): what the plan downloads, then active downloads it
/// doesn't plan (a wanted one keeps its reason, the rest the user asked for); waiting is
/// what the plan skips and isn't downloading anyway.
fn status_lists(plan: &podist_core::plan::Plan, active: &[i64]) -> (StatusIds, StatusIds) {
    let mut to_download: Vec<(i64, StatusReason)> = plan
        .download
        .iter()
        .map(|&(id, want)| (id, want.into()))
        .collect();
    for &id in active {
        if plan.download.iter().any(|&(e, _)| e == id) {
            continue;
        }
        let reason = plan
            .skipped
            .iter()
            .find(|&&(e, _, _)| e == id)
            .map_or(StatusReason::Asked, |&(_, want, _)| want.into());
        to_download.push((id, reason));
    }
    let waiting = plan
        .skipped
        .iter()
        .filter(|&&(id, _, _)| !active.contains(&id))
        .map(|&(id, _, why)| (id, why.into()))
        .collect();
    (to_download, waiting)
}

/// What a download plan did (04: shown in settings).
#[derive(Debug, Clone, Default, PartialEq, Eq, uniffi::Record)]
pub struct PlanResult {
    pub downloaded: Vec<i64>,
    /// Planned downloads left for a later run (past `max`).
    pub remaining: u32,
    /// Episodes whose download failed, with why.
    pub failed: Vec<FailedDownload>,
    pub skipped: Vec<SkippedDownload>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FailedDownload {
    pub episode: i64,
    pub reason: String,
}

/// What an OPML import did (R8).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct OpmlImport {
    /// Podcasts subscribed to now.
    pub added: u32,
    /// Feeds in the file already subscribed to.
    pub already: u32,
    /// Feeds that couldn't be subscribed to, and why.
    pub failed: Vec<FailedImport>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FailedImport {
    pub url: String,
    pub reason: String,
}

/// How many feeds an OPML import fetches at once.
const IMPORT_AT_ONCE: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct SkippedDownload {
    pub episode: i64,
    pub reason: SkipReason,
}

/// The network as Android sees it (05 Network observation).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct NetworkInfo {
    pub connected: bool,
    /// Mobile data or another metered network: playback downloads are paced (D27).
    pub metered: bool,
}

/// Settings for automatic downloads (04).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct DownloadSettings {
    /// The total size downloads may take.
    pub cap_bytes: u64,
    /// Automatic downloads may use mobile data (only the next episode).
    pub mobile_allowed: bool,
    /// How many unplayed episodes new subscriptions keep downloaded (D84).
    pub keep_default: u32,
}

/// The `new` list's settings (D83).
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct NewListSettings {
    /// How many episodes it shows.
    pub count: u32,
    /// Published (or first seen) this many days ago or less counts as new.
    pub days: u32,
}

/// The skip settings (10), in ms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct SkipSettings {
    /// Fixed steps.
    pub back_ms: u64,
    pub forward_ms: u64,
    /// A single tap also goes to a silence (each podcast can choose its own).
    pub smart_single_tap: bool,
    /// How far a single (smart) and a double tap may jump to a silence.
    pub single_max_ms: u64,
    pub double_max_ms: u64,
    /// Silences shorter than this are passed over.
    pub min_silence_ms: u64,
}

impl From<skip::SkipSettings> for SkipSettings {
    fn from(s: skip::SkipSettings) -> Self {
        Self {
            back_ms: s.back_ms,
            forward_ms: s.forward_ms,
            smart_single_tap: s.smart_single,
            single_max_ms: s.single_max_ms,
            double_max_ms: s.double_max_ms,
            min_silence_ms: s.min_silence_ms,
        }
    }
}

impl From<SkipSettings> for skip::SkipSettings {
    fn from(s: SkipSettings) -> Self {
        Self {
            back_ms: s.back_ms,
            forward_ms: s.forward_ms,
            smart_single: s.smart_single_tap,
            single_max_ms: s.single_max_ms,
            double_max_ms: s.double_max_ms,
            min_silence_ms: s.min_silence_ms,
        }
    }
}

/// How far an episode's download has got.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct DownloadProgress {
    /// Bytes on disk.
    pub bytes: u64,
    /// The file's length, if the server said.
    pub total: Option<u64>,
}

/// What to show for an episode as now playing.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct EpisodeTitles {
    pub title: String,
    pub podcast_title: String,
}

/// The episode played last (05: playback resumption).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct LastPlayed {
    pub episode: i64,
    pub title: String,
    pub podcast_title: String,
    pub position_ms: u64,
}

/// What refreshing every podcast did.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RefreshReport {
    pub updated: u32,
    pub new_episodes: u32,
    /// Podcasts that couldn't be refreshed.
    pub failed: u32,
}

/// The one error type Kotlin sees (01). Flat: Kotlin gets one exception class per kind,
/// with the `Display` text, which is safe to show to the user, as its `message`.
#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum AppError {
    #[error("{0}")]
    Network(String),
    /// The URL answered, but not with a podcast feed.
    #[error("{0}")]
    NotAFeed(String),
    #[error("internal error: {0}")]
    Internal(String),
}

impl From<SearchError> for AppError {
    fn from(e: SearchError) -> Self {
        match e {
            SearchError::Net(_) => Self::Network(e.to_string()),
            // It answered, just not with results: not the user's connection.
            SearchError::Unreadable(_) => Self::Internal(e.to_string()),
        }
    }
}

impl From<LibraryError> for AppError {
    fn from(e: LibraryError) -> Self {
        match e {
            LibraryError::Net(e) => e.into(),
            // Storage problems aren't the network's fault, and a link to a web page isn't
            // either: show them as they are.
            LibraryError::Download(
                e @ (podist_core::download::DownloadError::Io(_)
                | podist_core::download::DownloadError::Record(_)
                | podist_core::download::DownloadError::NotAudio),
            ) => Self::Internal(e.to_string()),
            LibraryError::Download(e) => Self::Network(e.to_string()),
            LibraryError::Feed(e) => Self::NotAFeed(e.to_string()),
            LibraryError::Db(_) | LibraryError::NotFound | LibraryError::Artwork(_) => {
                Self::Internal(e.to_string())
            }
        }
    }
}

impl From<NetError> for AppError {
    fn from(e: NetError) -> Self {
        Self::Network(e.to_string())
    }
}

/// The app's Rust side: created once in `Application.onCreate` and shared (01).
#[derive(uniffi::Object)]
pub struct App {
    /// Core's async work runs here (01 threads). Exported async functions only await a
    /// handle, so Kotlin can call them from any thread, the UI thread included, without
    /// network or TLS work (which can call back into Java) running on it.
    handle: Handle,
    /// Owned only so `Drop` can shut it down without blocking.
    runtime: Option<Runtime>,
    http: Http,
    library: Arc<Library>,
    search: Arc<Search>,
    player: Player,
    events: Arc<dyn AppEvents>,
    /// Silence analysis for smart skip (10).
    silences: Arc<Silences>,
    jump_log: Arc<JumpLog>,
    /// The saver thread's queue: a checkpoint sent here follows the saves before it.
    saver: std::sync::Mutex<std::sync::mpsc::Sender<Saved>>,
}

/// What the saver thread does, in order.
#[derive(Clone, Copy)]
enum Saved {
    Report(Report),
    /// Checkpoint `userdata.db` (05).
    Checkpoint,
}

impl std::fmt::Debug for App {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("App").finish_non_exhaustive()
    }
}

/// Opens a library episode to play: starts its download for playback (or joins the one
/// running), and decodes from its file or its `.part` stream (D23, D46). With `start_ms`
/// `None` it resumes where listening stopped, and a fresh start skips the podcast's intro
/// (R15, D42). Carries the podcast's speed (D39). Runs on an opener's thread: it may wait for
/// the first bytes.
fn open_episode(
    library: &Arc<Library>,
    handle: &Handle,
    silences: &Silences,
    episode: i64,
    start_ms: Option<u64>,
    cancel: &Cancel,
    now: bool,
) -> Result<Opened, String> {
    let saved = start_ms
        .is_none()
        .then(|| library.position(episode).unwrap_or(0));
    // Starts the download, or joins the one running (one writer per episode).
    let downloader = Arc::clone(library);
    handle.spawn(async move { downloader.download_for_playback(episode).await });
    let source = library
        .source(episode, cancel.clone())
        .map_err(|e| e.to_string())?;
    // Its silences, for smart skip: analysed if they aren't known (10), first if it plays
    // now, after the one playing if it plays next. After the source opened, so a stream's
    // analysis has a reader to follow.
    if now {
        silences.want(episode);
    } else {
        silences.prefetch(episode);
    }
    let skip = library.skip_settings_for(episode).ok();
    // The podcast's speed (D39); 1.0x if it can't be read.
    let speed = library
        .podcast_of(episode)
        .and_then(|p| library.podcast_speed(p))
        .unwrap_or(1.0);
    let decoder = SymphoniaDecoder::open(source).map_err(|e| e.to_string())?;
    let (start, skipped_intro) = match saved {
        Some(0) => {
            let podcast = library.podcast_of(episode).ok();
            let skip_s = podcast
                .and_then(|p| library.skip_and_tail(p).ok())
                .map_or(0, |(skip, _)| skip);
            let snap = podcast
                .and_then(|p| library.podcast_skip(p).ok())
                .is_some_and(|s| s.snap);
            let start = skip_start_ms(StartKind::Fresh, skip_s, decoder.duration_ms());
            let min_silence = skip.unwrap_or_default().min_silence_ms;
            let start = start.map(|ms| {
                if snap {
                    snapped(silences, episode, ms, min_silence, cancel)
                } else {
                    ms
                }
            });
            (Some(start.unwrap_or(0)), start.is_some())
        }
        other => (other, false),
    };
    Ok(Opened {
        decoder: Box::new(decoder),
        speed: Some(speed),
        start_ms: start,
        skipped_intro,
        skip,
    })
}

/// How long skip at start waits for the analysis to reach its time, to snap (R15): a stream
/// waits for its download to get there (02).
const SNAP_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Skip at start snapped to the nearest silence (R15, 10): waits until the analysis covers
/// 5 s past `ms` (a little more, so a silence ending there is whole), or `SNAP_WAIT`; the
/// plain `ms` if no silence ends within 5 s of it.
fn snapped(silences: &Silences, episode: i64, ms: u64, min_silence: u64, cancel: &Cancel) -> u64 {
    let covered = ms + SNAP_WITHIN_MS + 1_000;
    silences
        .wait_for(episode, covered, SNAP_WAIT, cancel)
        .and_then(|a| snap_start(ms, &a.silences, min_silence))
        .unwrap_or(ms)
}

/// Where the player's smart skip gets silences (the analysis's, in memory) and settings
/// (the library's) from (10).
fn smart_skip(library: &Arc<Library>, silences: &Arc<Silences>) -> player::SmartSkip {
    let known = Arc::clone(silences);
    let library = Arc::clone(library);
    player::SmartSkip {
        silences: Arc::new(move |item| {
            Some(Arc::clone(&known.get(i64::try_from(item).ok()?)?.silences))
        }),
        settings: Arc::new(move |item| library.skip_settings_for(i64::try_from(item).ok()?).ok()),
    }
}

/// Tells Kotlin the library changed for `podcasts` when dropped: at the end of a task, or
/// when it's stopped part way (05).
struct Changed {
    events: Arc<dyn AppEvents>,
    podcasts: Vec<i64>,
}

impl Drop for Changed {
    fn drop(&mut self) {
        if !self.podcasts.is_empty() {
            let podcasts = std::mem::take(&mut self.podcasts);
            player::notify(|| self.events.library_changed(podcasts));
        }
    }
}

/// The analysis's view of the library (10).
struct LibraryStore(Arc<Library>);

impl silences::Store for LibraryStore {
    fn stored(&self, episode: i64) -> Option<Vec<Silence>> {
        self.0.silences(episode).ok().flatten()
    }

    fn open(&self, episode: i64, cancel: Cancel) -> Result<Box<dyn Decoder>, String> {
        let source = self
            .0
            .follow_source(episode, cancel)
            .map_err(|e| e.to_string())?;
        Ok(Box::new(
            SymphoniaDecoder::open(source).map_err(|e| e.to_string())?,
        ))
    }

    fn store(&self, episode: i64, silences: &[Silence]) {
        let _ = self.0.store_silences(episode, silences);
    }
}

/// The smart-skip jump log (10, O15): a line per skip press, in a file in the app's data
/// dir, when turned on (debug builds).
struct JumpLog {
    path: std::path::PathBuf,
    on: std::sync::atomic::AtomicBool,
}

impl JumpLog {
    /// Appends `jump` as a tab-separated line: time, episode, direction, tap, from, to (ms),
    /// smart, silence length (ms, or -), back within 10 s of a jump.
    fn write(&self, jump: &Jump) {
        use std::io::Write as _;
        if !self.on.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let line = format!(
            "{at}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            jump.item,
            match jump.direction {
                SkipDirection::Back => "back",
                SkipDirection::Forward => "forward",
            },
            if jump.double { "double" } else { "single" },
            jump.from_ms,
            jump.to_ms,
            jump.smart,
            jump.silence_ms
                .map_or_else(|| "-".to_owned(), |ms| ms.to_string()),
            jump.likely_over_skip,
        );
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .and_then(|mut f| f.write_all(line.as_bytes()));
    }
}

/// The browse tree's children of `node` (05); `None` for a podcast that isn't there.
fn browse(library: &Library, node: BrowseNode) -> Result<Option<Vec<BrowseItem>>, LibraryError> {
    let folder = |node| BrowseItem::Folder {
        node,
        title: String::new(),
        artwork: None,
        new_episodes: 0,
        in_progress: 0,
    };
    let episode_art = |id| library.stored_episode_artwork(id).map(medium);
    let listed = |listing, limit| -> Result<Vec<BrowseItem>, LibraryError> {
        library
            .listed(listing, limit)?
            .into_iter()
            .map(|e| {
                Ok(BrowseItem::Episode {
                    artwork: episode_art(e.id)?,
                    id: e.id,
                    title: e.title,
                    podcast_title: e.podcast_title,
                    position_ms: e.position_ms,
                    duration_ms: e.duration_ms,
                    // In progress and new are never played.
                    played: false,
                })
            })
            .collect()
    };
    Ok(Some(match node {
        BrowseNode::Root => vec![
            folder(BrowseNode::InProgress),
            folder(BrowseNode::New),
            folder(BrowseNode::Podcasts),
        ],
        BrowseNode::InProgress => listed(library::Listing::InProgress, IN_PROGRESS_LISTED)?,
        // As many as the app's `new` page (D83).
        BrowseNode::New => listed(library::Listing::New, library.new_list()?.count)?,
        BrowseNode::Podcasts => library
            .podcasts()?
            .iter()
            .map(|p| podcast_folder(library, p))
            .collect::<Result<_, LibraryError>>()?,
        BrowseNode::Podcast { id } => {
            let Some(podcast) = library.podcasts()?.into_iter().find(|p| p.id == id) else {
                return Ok(None);
            };
            let title = podcast_name(&podcast);
            library
                .episodes(id)?
                .into_iter()
                .map(|e| episode_item(library, e, &title))
                .collect::<Result<_, LibraryError>>()?
        }
    }))
}

/// Android Auto's search (D99): podcasts whose names match `query`, best first, then up to
/// [`SEARCH_EPISODES`] episodes whose titles do, all from the library (no online search in
/// the car). The same matching as "play X on podist" (D79). Ties go to the podcast first by
/// name and to the newest episode. A podcast removed meanwhile is left out.
fn browse_search(library: &Library, query: &str) -> Result<Vec<BrowseItem>, LibraryError> {
    use podist_core::policy::titles_matching;
    let podcasts = library.podcasts()?;
    let mut found: Vec<BrowseItem> =
        titles_matching(podcasts.iter().map(|p| (p.id, p.title.as_str())), query)
            .into_iter()
            .filter_map(|id| podcasts.iter().find(|p| p.id == id))
            .map(|p| podcast_folder(library, p))
            .collect::<Result<_, _>>()?;
    let mut episodes = Vec::new();
    for p in &podcasts {
        let name = podcast_name(p);
        match library.episodes(p.id) {
            Ok(list) => episodes.extend(list.into_iter().map(|e| (name.clone(), e))),
            // Unsubscribed while searching: its matches are gone, the others' aren't.
            Err(LibraryError::NotFound) => {}
            Err(e) => return Err(e),
        }
    }
    // Newest first, so the newest wins a tie (undated ones last).
    episodes.sort_by_key(|(_, e)| std::cmp::Reverse(e.published_at));
    let ids = titles_matching(
        episodes.iter().map(|(_, e)| (e.id, e.title.as_str())),
        query,
    );
    for id in ids.into_iter().take(SEARCH_EPISODES) {
        if let Some(at) = episodes.iter().position(|(_, e)| e.id == id) {
            let (name, e) = episodes.swap_remove(at);
            found.push(episode_item(library, e, &name)?);
        }
    }
    Ok(found)
}

/// How many episodes Android Auto's search lists (D99).
const SEARCH_EPISODES: usize = 30;

/// A stored artwork's 512 px file: only what's stored, browsing never fetches (D86).
fn medium(s: Option<podist_core::artwork::Stored>) -> Option<String> {
    s.map(|s| {
        s.path(podist_core::artwork::Size::Medium)
            .to_string_lossy()
            .into_owned()
    })
}

/// A podcast's name, or its feed's address before the first fetch.
fn podcast_name(p: &library::Podcast) -> String {
    if p.title.is_empty() {
        p.feed_url.clone()
    } else {
        p.title.clone()
    }
}

/// A podcast as a browse folder, with its counts (D95).
fn podcast_folder(library: &Library, p: &library::Podcast) -> Result<BrowseItem, LibraryError> {
    Ok(BrowseItem::Folder {
        node: BrowseNode::Podcast { id: p.id },
        title: podcast_name(p),
        artwork: medium(library.stored_podcast_artwork(p.id)?),
        new_episodes: p.new_episodes,
        in_progress: p.in_progress,
    })
}

/// One of a podcast's episodes as a browse item, with its progress (D95).
fn episode_item(
    library: &Library,
    e: library::EpisodeSummary,
    podcast_title: &str,
) -> Result<BrowseItem, LibraryError> {
    Ok(BrowseItem::Episode {
        artwork: library.stored_episode_artwork(e.id).map(medium)?,
        id: e.id,
        title: e.title,
        podcast_title: podcast_title.to_owned(),
        position_ms: e.position_ms,
        duration_ms: e.duration_ms,
        played: e.played,
    })
}

/// Saves one of the player's reports, or checkpoints (on the saver thread). Playback
/// stopping (a pause, switch or end) checkpoints too: the process may be killed in the
/// background before anything else does, and a backup copies `userdata.db` alone (05).
fn save(library: &Arc<Library>, log: &JumpLog, saved: Saved) {
    let report = match saved {
        Saved::Checkpoint => {
            let _ = library.checkpoint();
            return;
        }
        Saved::Report(Report::Jump(jump)) => return log.write(&jump),
        Saved::Report(report) => report,
    };
    let stopped = matches!(
        report,
        Report::Position { stopped: true, .. } | Report::Finished { .. }
    );
    save_report(library, report);
    if stopped {
        let _ = library.checkpoint();
    }
}

fn save_report(library: &Arc<Library>, report: Report) {
    let episode = |item: u64| i64::try_from(item).ok();
    match report {
        Report::Speed { item, speed } => {
            if let Some(podcast) = episode(item).and_then(|e| library.podcast_of(e).ok()) {
                let _ = library.set_podcast_speed(podcast, speed);
            }
        }
        Report::Position {
            item,
            ms,
            stopped,
            duration_ms,
        } => {
            if let Some(e) = episode(item) {
                let _ = library.save_position(e, ms);
                // Stopped within the tail of a verified download: played (03).
                if let (true, Some(duration_ms), Ok((tail, verified))) =
                    (stopped, duration_ms, library.played_rule_inputs(e))
                {
                    let end = PlaybackEnd::Stopped {
                        position_ms: ms,
                        duration_ms,
                    };
                    if is_played(end, tail, verified) {
                        let _ = library.mark_played(e, true);
                    }
                }
            }
        }
        // Played to its end with the whole length consumed (02: a failed stream is an
        // error, never an end): played, and it starts over next time.
        Report::Finished { item } => {
            if let Some(e) = episode(item) {
                let _ = library.mark_played(e, true);
            }
            // An episode finished: a cleanup (04), e.g. downloads over the cap; on a thread
            // of its own, so saves behind it don't wait.
            let library = Arc::clone(library);
            let _ = std::thread::Builder::new()
                .name("podist-cleanup".into())
                .spawn(move || library.run_cleanup(&[]));
        }
        Report::Played { item } => {
            if let Some(e) = episode(item) {
                let _ = library.set_last_played(e);
                let _ = library.begin_listening(e);
            }
        }
        Report::Jump(_) => {} // logged by `save`
    }
}

/// The platform's audio output: AAudio on Android. Elsewhere this crate only runs in tests
/// and the bindings build, so it plays to a silent real-time sink (D37; the CLI is the
/// desktop player).
fn default_sink() -> Box<dyn Sink> {
    #[cfg(target_os = "android")]
    return Box::new(audio_aaudio::AAudioSink::new());
    #[cfg(not(target_os = "android"))]
    Box::new(audio_engine::null::NullSink::new(48_000, 2))
}

impl Drop for App {
    /// Kotlin may release `App` on any thread; never block it waiting for workers.
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

#[uniffi::export]
impl App {
    /// # Errors
    /// Returns [`AppError`] if the HTTP client can't be built.
    #[uniffi::constructor]
    #[expect(
        clippy::needless_pass_by_value,
        reason = "UniFFI passes records by value"
    )]
    pub fn new(config: AppConfig, events: Arc<dyn AppEvents>) -> Result<Arc<Self>, AppError> {
        Self::build(&config, events, Box::new(default_sink))
    }

    /// Loads a local file at `start_ms`, replacing whatever was loaded. It plays if playback
    /// is on (`play`, before or after), like Media3's prepare. `item_id` comes back in
    /// `PlayerState` (episodes get their ids from the library in M3). Like every control
    /// call, it returns at once; failures arrive as `AppEvents::playback_error`.
    pub fn load_file(&self, path: String, item_id: u64, start_ms: u64) -> u64 {
        self.player.load_file(path, item_id, start_ms)
    }

    /// Loads a library episode (like `load_file`): its file if downloaded, else streamed
    /// from its `.part` while its download runs (02, D23). It starts at `start_ms`, or where
    /// listening stopped when `None` (resume). Opening may wait for the first bytes, off
    /// every caller's thread; errors arrive as `playback_error`. Its speed and position are
    /// saved as it plays (D39, 02).
    pub fn load_episode(&self, episode: i64, start_ms: Option<u64>) -> u64 {
        let library = Arc::clone(&self.library);
        let silences = Arc::clone(&self.silences);
        let handle = self.handle.clone();
        let cancel = Cancel::default();
        let source_cancel = cancel.clone();
        let item = u64::try_from(episode).unwrap_or_default();
        self.player.load_with(
            item,
            start_ms,
            cancel,
            true,
            Box::new(move || {
                open_episode(
                    &library,
                    &handle,
                    &silences,
                    episode,
                    start_ms,
                    &source_cancel,
                    true,
                )
            }),
        )
    }

    pub fn play(&self) -> u64 {
        self.player.play()
    }

    pub fn pause(&self) -> u64 {
        self.player.pause()
    }

    pub fn seek_to(&self, ms: u64) -> u64 {
        self.player.seek_to(ms)
    }

    /// Every back/forward press, from any source (05): counted into single and double taps
    /// and resolved by smart skip (10).
    pub fn skip_input(&self, direction: SkipDirection) -> u64 {
        self.player.skip_input(direction)
    }

    /// Logs every skip press to `smart-skip-jumps.tsv` in the data dir, for tuning (10,
    /// O15). Debug builds turn it on.
    pub fn set_jump_log(&self, on: bool) {
        self.jump_log
            .on
            .store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// Sets the speed; for a library episode it's also remembered for its podcast (D39).
    pub fn set_speed(&self, speed: f32) -> u64 {
        self.player.set_speed(speed)
    }

    /// The last published state (doesn't wait for the player).
    pub fn player_state(&self) -> PlayerState {
        self.player.state()
    }

    /// Subscribes to every feed in an OPML file's text (R8), a few at a time. Feeds already
    /// subscribed to aren't fetched again.
    ///
    /// # Errors
    /// [`AppError::NotAFeed`] if it isn't OPML; [`AppError::Internal`] if the library fails.
    pub async fn import_opml(&self, xml: String) -> Result<OpmlImport, AppError> {
        let library = Arc::clone(&self.library);
        let events = Arc::clone(&self.events);
        self.run(async move {
            // Told when the task ends, also if it's stopped part way.
            let mut changed = Changed {
                events,
                podcasts: Vec::new(),
            };
            let urls =
                podist_core::opml::feeds(&xml).map_err(|e| AppError::NotAFeed(e.to_string()))?;
            let before: Vec<library::Podcast> = library.podcasts()?;
            let ids: std::collections::HashSet<i64> = before.iter().map(|p| p.id).collect();
            let (old, new): (Vec<String>, Vec<String>) = urls
                .into_iter()
                .partition(|u| before.iter().any(|p| &p.feed_url == u));
            let gate = Arc::new(tokio::sync::Semaphore::new(IMPORT_AT_ONCE));
            let mut tasks = tokio::task::JoinSet::new();
            for url in new {
                let (library, gate) = (Arc::clone(&library), Arc::clone(&gate));
                tasks.spawn(async move {
                    let _turn = gate.acquire_owned().await;
                    let result = library.subscribe(&url).await;
                    (url, result.map_err(|e| AppError::from(e).to_string()))
                });
            }
            let mut report = OpmlImport {
                added: 0,
                already: u32::try_from(old.len()).unwrap_or(u32::MAX),
                failed: Vec::new(),
            };
            // A feed found under another URL (moved, redirected, listed twice) isn't new.
            let mut added = std::collections::HashSet::new();
            while let Some(done) = tasks.join_next().await {
                match done {
                    Ok((_, Ok(id))) if !ids.contains(&id) && added.insert(id) => {
                        report.added += 1;
                        changed.podcasts.push(id);
                    }
                    Ok((_, Ok(_))) => report.already += 1,
                    Ok((url, Err(reason))) => report.failed.push(FailedImport { url, reason }),
                    // Not one feed's: the others go on.
                    Err(e) => report.failed.push(FailedImport {
                        url: String::new(),
                        reason: format!("task failed: {e}"),
                    }),
                }
            }
            report.failed.sort_by(|a, b| a.url.cmp(&b.url));
            Ok(report)
        })
        .await
    }

    /// Every subscription as an OPML file's text, for another app (R8).
    ///
    /// # Errors
    /// [`AppError::Internal`] if the library fails.
    pub async fn export_opml(&self) -> Result<String, AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || {
            let list: Vec<(String, String)> = library
                .podcasts()?
                .into_iter()
                .map(|p| (p.title, p.feed_url))
                .collect();
            Ok(podist_core::opml::export(&list))
        })
        .await
    }

    /// Subscribes to the feed at `url` (or finds it already subscribed) and returns its id.
    ///
    /// # Errors
    /// [`AppError::Network`] if it can't be fetched, [`AppError::NotAFeed`] if it isn't a
    /// podcast feed.
    pub async fn subscribe(&self, url: String) -> Result<i64, AppError> {
        let library = Arc::clone(&self.library);
        let id = self
            .run(async move { Ok(library.subscribe(url.trim()).await?) })
            .await?;
        self.library_changed(vec![id]);
        Ok(id)
    }

    /// Tells Kotlin the library changed (05: browsers reload).
    fn library_changed(&self, podcasts: Vec<i64>) {
        player::notify(|| self.events.library_changed(podcasts));
    }

    /// The path of a podcast's artwork file at `size`, fetched and stored the first time
    /// (03, R9); `None` if its feed has none.
    ///
    /// # Errors
    /// If it doesn't exist, or the image can't be fetched or read.
    pub async fn podcast_artwork(
        &self,
        podcast: i64,
        size: ArtworkSize,
    ) -> Result<Option<String>, AppError> {
        let library = Arc::clone(&self.library);
        self.run(async move {
            let stored = library.podcast_artwork(podcast).await?;
            Ok(stored.map(|s| s.path(size.into()).to_string_lossy().into_owned()))
        })
        .await
    }

    /// A podcast's 512 px artwork file if it's stored; never fetched (D86: for browsers).
    ///
    /// # Errors
    /// If the library fails.
    pub async fn stored_podcast_artwork(&self, podcast: i64) -> Result<Option<String>, AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || {
            Ok(library.stored_podcast_artwork(podcast)?.map(|s| {
                s.path(podist_core::artwork::Size::Medium)
                    .to_string_lossy()
                    .into_owned()
            }))
        })
        .await
    }

    /// An episode's 512 px artwork file (its own, else its podcast's) if stored; never
    /// fetched (D86).
    ///
    /// # Errors
    /// If the library fails.
    pub async fn stored_episode_artwork(&self, episode: i64) -> Result<Option<String>, AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || {
            Ok(library.stored_episode_artwork(episode)?.map(|s| {
                s.path(podist_core::artwork::Size::Medium)
                    .to_string_lossy()
                    .into_owned()
            }))
        })
        .await
    }

    /// The path of an episode's artwork file at `size`, or its podcast's when it has none
    /// of its own (03).
    ///
    /// # Errors
    /// If it doesn't exist, or the image can't be fetched or read.
    pub async fn episode_artwork(
        &self,
        episode: i64,
        size: ArtworkSize,
    ) -> Result<Option<String>, AppError> {
        let library = Arc::clone(&self.library);
        self.run(async move {
            let stored = library.episode_artwork(episode).await?;
            Ok(stored.map(|s| s.path(size.into()).to_string_lossy().into_owned()))
        })
        .await
    }

    /// Downloads what the smart download plan says (04, R11): the next episode, recent
    /// in-progress ones, active podcasts' next unplayed ones, within the size cap and the
    /// device's free space (`free_bytes`, from Android). On mobile data (`metered`) only the
    /// next episode, if allowed.
    ///
    /// # Errors
    /// If the library fails (a failed download is reported, not an error).
    pub async fn run_download_plan(
        &self,
        free_bytes: u64,
        metered: bool,
        max: u32,
    ) -> Result<PlanResult, AppError> {
        let library = Arc::clone(&self.library);
        // What the player has open is never deleted to make room.
        let holding: Vec<i64> = self.held_episode().into_iter().collect();
        let result = self
            .run(async move {
                let report = library
                    .run_download_plan(free_bytes, metered, &holding, max as usize)
                    .await?;
                Ok(PlanResult {
                    remaining: u32::try_from(report.remaining).unwrap_or(u32::MAX),
                    downloaded: report.downloaded.into_iter().map(|(id, _)| id).collect(),
                    failed: report
                        .failed
                        .into_iter()
                        .map(|(episode, _, reason)| FailedDownload { episode, reason })
                        .collect(),
                    skipped: report
                        .skipped
                        .into_iter()
                        .map(|(episode, _, why)| SkippedDownload {
                            episode,
                            reason: match why {
                                podist_core::plan::Skip::OverBudget => SkipReason::OverBudget,
                                podist_core::plan::Skip::Metered => SkipReason::Metered,
                                podist_core::plan::Skip::FailedRecently => {
                                    SkipReason::FailedRecently
                                }
                            },
                        })
                        .collect(),
                })
            })
            .await?;
        // Their silences, for smart skip (10).
        for &episode in &result.downloaded {
            self.silences.queue(episode);
        }
        Ok(result)
    }

    /// The download status (D91), with the device's free space (`free_bytes`) and network
    /// (`metered`) now: nothing downloads.
    ///
    /// # Errors
    /// If the library fails.
    pub async fn download_status(
        &self,
        free_bytes: u64,
        metered: bool,
    ) -> Result<DownloadStatus, AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || {
            let status = library.download_status(free_bytes, metered)?;
            // Queued or started: downloading now, whether the plan or the user started it.
            let active: Vec<i64> = library
                .downloads()?
                .into_iter()
                .filter(|d| {
                    matches!(
                        d.download,
                        library::DownloadState::Queued | library::DownloadState::Partial
                    )
                })
                .map(|d| d.id)
                .collect();
            let episode = |id: i64, reason: StatusReason| -> Result<StatusEpisode, AppError> {
                let (title, podcast_title) = library.titles(id)?;
                Ok(StatusEpisode {
                    id,
                    title,
                    podcast_title,
                    reason,
                    downloading: active.contains(&id),
                })
            };
            let (to_download, waiting) = status_lists(&status.plan, &active);
            Ok(DownloadStatus {
                downloaded: status
                    .held
                    .into_iter()
                    .map(|(id, why)| episode(id, why.into()))
                    .collect::<Result<_, _>>()?,
                used_bytes: status.used_bytes,
                cap_bytes: status.cap_bytes,
                to_download: to_download
                    .into_iter()
                    .map(|(id, reason)| episode(id, reason))
                    .collect::<Result<_, _>>()?,
                waiting: waiting
                    .into_iter()
                    .map(|(id, reason)| episode(id, reason))
                    .collect::<Result<_, _>>()?,
            })
        })
        .await
    }

    /// How many downloads the plan wants now, without downloading: whether a download run
    /// is worth starting (04).
    ///
    /// # Errors
    /// If the library fails.
    pub async fn planned_downloads(&self, free_bytes: u64, metered: bool) -> Result<u32, AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || {
            let n = library.planned_downloads(free_bytes, metered)?;
            Ok(u32::try_from(n).unwrap_or(u32::MAX))
        })
        .await
    }

    /// Deletes played and stale downloads (04, R12); returns the episodes deleted. Also
    /// runs by itself when the app starts and when an episode plays to its end.
    ///
    /// # Errors
    /// If the library fails.
    pub async fn run_cleanup(&self) -> Result<Vec<i64>, AppError> {
        let library = Arc::clone(&self.library);
        let holding: Vec<i64> = self.held_episode().into_iter().collect();
        self.blocking(move || {
            Ok(library
                .run_cleanup(&holding)?
                .into_iter()
                .map(|(id, _)| id)
                .collect())
        })
        .await
    }

    /// The episode the player has (loaded or opening), which housekeeping leaves alone.
    fn held_episode(&self) -> Option<i64> {
        self.player
            .library_item()
            .and_then(|item| i64::try_from(item).ok())
    }

    /// The network changed (from Android's network callback).
    pub fn set_network(&self, net: NetworkInfo) {
        self.library.set_metered(net.metered);
    }

    /// The settings for automatic downloads.
    ///
    /// # Errors
    /// If the library fails.
    pub async fn download_settings(&self) -> Result<DownloadSettings, AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || {
            let s = library.download_settings()?;
            Ok(DownloadSettings {
                cap_bytes: s.cap_bytes,
                mobile_allowed: s.mobile_allowed,
                keep_default: s.keep_default,
            })
        })
        .await
    }

    /// Stores the settings for automatic downloads.
    ///
    /// # Errors
    /// If the library fails.
    pub async fn set_download_settings(&self, settings: DownloadSettings) -> Result<(), AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || {
            Ok(library.set_download_settings(library::DownloadSettings {
                cap_bytes: settings.cap_bytes,
                mobile_allowed: settings.mobile_allowed,
                keep_default: settings.keep_default,
            })?)
        })
        .await
    }

    /// Whether `episode` is still in the library (D75: the player drops one whose podcast was
    /// unsubscribed). Only a missing episode is `false`; a failing library is an error.
    ///
    /// # Errors
    /// [`AppError::Internal`] if the library fails.
    pub async fn episode_exists(&self, episode: i64) -> Result<bool, AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || match library.episode_details(episode) {
            Ok(_) => Ok(true),
            Err(LibraryError::NotFound) => Ok(false),
            Err(e) => Err(e.into()),
        })
        .await
    }

    /// An episode's details (D67): its podcast, description and where you are with it.
    ///
    /// # Errors
    /// [`AppError::Internal`] if it doesn't exist or the library fails.
    pub async fn episode_details(&self, episode: i64) -> Result<EpisodeDetails, AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || {
            let d = library.episode_details(episode)?;
            Ok(EpisodeDetails {
                id: d.id,
                podcast: d.podcast,
                podcast_title: d.podcast_title,
                title: d.title,
                description: d.description,
                published_at: d.published_at,
                duration_ms: d.duration_ms,
                download: d.download.into(),
                position_ms: d.position_ms,
                played: d.played,
            })
        })
        .await
    }

    /// The feed at `url` read without subscribing, with its `episodes` newest episodes:
    /// search's details view (06).
    ///
    /// # Errors
    /// [`AppError::Network`] or [`AppError::NotAFeed`] if it can't be fetched or read.
    pub async fn preview_podcast(
        &self,
        url: String,
        episodes: u32,
    ) -> Result<PodcastPreview, AppError> {
        let library = Arc::clone(&self.library);
        self.run(async move {
            let p = library.preview(&url, episodes as usize).await?;
            Ok(PodcastPreview {
                title: p.title,
                author: p.author,
                description: p.description,
                artwork_url: p.artwork_url,
                episodes: p
                    .episodes
                    .into_iter()
                    .map(|e| PreviewEpisode {
                        title: e.title,
                        published_at: e.published_at,
                        duration_ms: e.duration_ms,
                    })
                    .collect(),
            })
        })
        .await
    }

    /// The file for artwork at `url` (a search result's) at `size`, fetched and stored the
    /// first time like a podcast's.
    ///
    /// # Errors
    /// If the image can't be fetched or read.
    pub async fn artwork_for_url(
        &self,
        url: String,
        size: ArtworkSize,
    ) -> Result<Option<String>, AppError> {
        let library = Arc::clone(&self.library);
        self.run(async move {
            let stored = library.artwork_for_url(&url).await?;
            Ok(stored.map(|s| s.path(size.into()).to_string_lossy().into_owned()))
        })
        .await
    }

    /// Up to `limit` (at most 50) episodes in progress, most recently listened first: the
    /// in-progress page (D87), the same list as Android Auto's "In progress".
    ///
    /// # Errors
    /// If the library fails.
    pub async fn in_progress_episodes(
        &self,
        limit: u32,
    ) -> Result<Vec<InProgressEpisode>, AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || {
            Ok(library
                .listed(library::Listing::InProgress, limit.min(IN_PROGRESS_LISTED))?
                .into_iter()
                .map(|e| InProgressEpisode {
                    id: e.id,
                    title: e.title,
                    podcast_title: e.podcast_title,
                    position_ms: e.position_ms,
                    duration_ms: e.duration_ms,
                })
                .collect())
        })
        .await
    }

    /// Up to `limit` episodes never listened to and not played, across every podcast,
    /// newest first: the library's `new` page (06), the same list as Android Auto's "New".
    ///
    /// # Errors
    /// If the library fails.
    pub async fn new_episodes(&self, limit: u32) -> Result<Vec<NewEpisode>, AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || {
            Ok(library
                .listed(library::Listing::New, limit)?
                .into_iter()
                .map(|e| NewEpisode {
                    id: e.id,
                    title: e.title,
                    podcast_title: e.podcast_title,
                    published_at: e.published_at,
                    duration_ms: e.duration_ms,
                })
                .collect())
        })
        .await
    }

    /// Every episode with a download: under way first (with live progress), then finished,
    /// newest first.
    ///
    /// # Errors
    /// If the library fails.
    pub async fn downloads(&self) -> Result<Vec<DownloadItem>, AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || {
            Ok(library
                .downloads()?
                .into_iter()
                .map(|d| {
                    // Queued: waiting for a slot, not running (its frontier may already
                    // exist, at 0 bytes).
                    let running = (d.download != library::DownloadState::Queued)
                        .then(|| library.download_progress(d.id))
                        .flatten();
                    let complete = d.download == library::DownloadState::Complete;
                    // Asked for, waiting for a slot: a stopped or failed one keeps its state
                    // (and resume info) until it starts, but is listed as waiting.
                    let waiting = running.is_none() && !complete && library.download_pending(d.id);
                    DownloadItem {
                        id: d.id,
                        title: d.title,
                        podcast_title: d.podcast_title,
                        // Running is running, also over a finished file gone missing.
                        download: if running.is_some() {
                            DownloadState::Partial
                        } else if waiting {
                            DownloadState::Queued
                        } else {
                            d.download.into()
                        },
                        running: running.is_some(),
                        position_ms: d.position_ms,
                        bytes: running
                            .map(|(bytes, _)| bytes)
                            .or(d.bytes.filter(|_| complete))
                            .or(d.on_disk),
                        total: running.and_then(|(_, total)| total).or(d.bytes),
                    }
                })
                .collect())
        })
        .await
    }

    /// How far `episode`'s download has got while one runs (e.g. to show while a stream
    /// catches up with where playback resumes; D55). Cheap: no database or network.
    #[must_use]
    pub fn download_progress(&self, episode: i64) -> Option<DownloadProgress> {
        self.library
            .download_progress(episode)
            .map(|(bytes, total)| DownloadProgress { bytes, total })
    }

    /// Unsubscribes: the podcast, its listening state, cached episodes and downloads go.
    ///
    /// # Errors
    /// If it doesn't exist or the library fails.
    pub async fn unsubscribe(&self, podcast: i64) -> Result<(), AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || Ok(library.unsubscribe(podcast)?))
            .await?;
        // Its node too: a browser showing it finds it gone.
        self.library_changed(vec![podcast]);
        Ok(())
    }

    /// The podcast's settings.
    ///
    /// # Errors
    /// If it doesn't exist or the library fails.
    pub async fn podcast_settings(&self, podcast: i64) -> Result<PodcastSettings, AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || {
            let (skip_start_s, played_tail_s) = library.skip_and_tail(podcast)?;
            let own = library.podcast_skip(podcast)?;
            let (auto_download, keep_downloaded) = library.podcast_downloads(podcast)?;
            let notify = library.podcast_notify(podcast)?;
            let notifications_on = library.notifications()?;
            Ok(PodcastSettings {
                order: library.chosen_order(podcast)?.map(Into::into),
                effective_order: library.episode_order(podcast)?.into(),
                speed: library.podcast_speed(podcast)?,
                skip_start_s,
                played_tail_s,
                auto_play_next: library.auto_play_next(podcast)?,
                smart_single_tap: own.smart_single,
                skip_start_snap: own.snap,
                auto_download,
                keep_downloaded,
                notify,
                notifications_on,
            })
        })
        .await
    }

    /// Chooses the podcast's order, or `None` to follow its feed again.
    ///
    /// # Errors
    /// If it doesn't exist or the library fails.
    pub async fn set_podcast_order(
        &self,
        podcast: i64,
        order: Option<EpisodeOrder>,
    ) -> Result<(), AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || Ok(library.set_episode_order(podcast, order.map(Into::into))?))
            .await?;
        self.player.recheck_next();
        self.library_changed(vec![podcast]);
        Ok(())
    }

    /// Sets the podcast's skip at start and played tail, in seconds (0 = off).
    ///
    /// # Errors
    /// If it doesn't exist or the library fails.
    pub async fn set_podcast_skip_and_tail(
        &self,
        podcast: i64,
        skip_start_s: u32,
        played_tail_s: u32,
    ) -> Result<(), AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || {
            Ok(library.set_skip_and_tail(podcast, skip_start_s, played_tail_s)?)
        })
        .await
    }

    /// Sets the podcast's smart single tap (`None`: the global setting) and whether skip at
    /// start snaps to a silence.
    ///
    /// # Errors
    /// If it doesn't exist or the library fails.
    pub async fn set_podcast_skip(
        &self,
        podcast: i64,
        smart_single_tap: Option<bool>,
        skip_start_snap: bool,
    ) -> Result<(), AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || {
            Ok(library.set_podcast_skip(
                podcast,
                library::PodcastSkip {
                    smart_single: smart_single_tap,
                    snap: skip_start_snap,
                },
            )?)
        })
        .await?;
        self.player.skip_settings_changed();
        Ok(())
    }

    /// The `new` list's settings (D83).
    ///
    /// # Errors
    /// If the library fails.
    pub async fn new_list_settings(&self) -> Result<NewListSettings, AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || {
            let s = library.new_list()?;
            Ok(NewListSettings {
                count: s.count,
                days: s.days,
            })
        })
        .await
    }

    /// Stores the `new` list's settings; the lists and the podcasts' "N new" change with
    /// them.
    ///
    /// # Errors
    /// If the library fails.
    pub async fn set_new_list_settings(&self, settings: NewListSettings) -> Result<(), AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || {
            Ok(library.set_new_list(library::NewList {
                count: settings.count,
                days: settings.days,
            })?)
        })
        .await?;
        // The lists change (New, and Podcasts' counts), no podcast's episodes.
        self.library_changed(Vec::new());
        Ok(())
    }

    /// The accent color chosen (06), by name; `None` for the default.
    ///
    /// # Errors
    /// If the library fails.
    pub async fn accent(&self) -> Result<Option<String>, AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || Ok(library.accent()?)).await
    }

    /// Stores the accent color chosen, by name (Kotlin knows the colors).
    ///
    /// # Errors
    /// If the library fails.
    pub async fn set_accent(&self, name: String) -> Result<(), AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || Ok(library.set_accent(&name)?)).await
    }

    /// Sets the podcast's automatic downloads (04, D84): on or off, and how many unplayed
    /// episodes it keeps downloaded (at least one).
    ///
    /// # Errors
    /// If it doesn't exist or the library fails.
    pub async fn set_podcast_downloads(
        &self,
        podcast: i64,
        auto_download: bool,
        keep_downloaded: u32,
    ) -> Result<(), AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || {
            Ok(library.set_podcast_downloads(podcast, auto_download, keep_downloaded)?)
        })
        .await
    }

    /// Whether new-episode notifications are on (D85).
    ///
    /// # Errors
    /// If the library fails.
    pub async fn new_episode_notifications(&self) -> Result<bool, AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || Ok(library.notifications()?)).await
    }

    /// Turns new-episode notifications on (from now) or off.
    ///
    /// # Errors
    /// If the library fails.
    pub async fn set_new_episode_notifications(&self, on: bool) -> Result<(), AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || Ok(library.set_notifications(on)?))
            .await
    }

    /// Sets whether the podcast's new episodes are announced.
    ///
    /// # Errors
    /// If it doesn't exist or the library fails.
    pub async fn set_podcast_notify(&self, podcast: i64, on: bool) -> Result<(), AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || Ok(library.set_podcast_notify(podcast, on)?))
            .await
    }

    /// The app is open and shows the "N new" marks: what refreshes found so far isn't
    /// announced (D85).
    ///
    /// # Errors
    /// If the library fails.
    pub async fn new_episodes_seen(&self) -> Result<(), AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || Ok(library.new_episodes_seen()?))
            .await
    }

    /// What a background refresh announces (D85): the new episodes since the last notice,
    /// or `None`. Each is announced once.
    ///
    /// # Errors
    /// If the library fails.
    pub async fn take_new_episode_notice(&self) -> Result<Option<NewEpisodeNotice>, AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || {
            let found = library.take_new_episode_notice()?;
            Ok((!found.is_empty()).then(|| NewEpisodeNotice {
                count: found.iter().map(|(_, n)| n).sum(),
                podcasts: found.into_iter().map(|(title, _)| title).collect(),
            }))
        })
        .await
    }

    /// The global skip settings (10).
    ///
    /// # Errors
    /// If the library fails.
    pub async fn skip_settings(&self) -> Result<SkipSettings, AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || Ok(library.skip_settings()?.into()))
            .await
    }

    /// Stores the global skip settings; they apply to the episode playing at once.
    ///
    /// # Errors
    /// If the library fails.
    pub async fn set_skip_settings(&self, settings: SkipSettings) -> Result<(), AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || Ok(library.set_skip_settings(&settings.into())?))
            .await?;
        self.player.skip_settings_changed();
        Ok(())
    }

    /// Checkpoints `userdata.db` (when the app goes to the background), so a backup of it
    /// alone has everything (05). Runs off the caller's thread.
    pub fn checkpoint_db(&self) {
        // After the saves already queued (the last position on a stop).
        let saver = self
            .saver
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = saver.send(Saved::Checkpoint);
    }

    /// Whether any podcast has nothing cached, as after a backup is restored: refreshing
    /// rebuilds the cache (03).
    ///
    /// # Errors
    /// If the library fails.
    pub async fn cache_missing(&self) -> Result<bool, AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || Ok(library.cache_missing()?)).await
    }

    /// Turns auto-play next on or off for the podcast (R5).
    ///
    /// # Errors
    /// If it doesn't exist or the library fails.
    pub async fn set_podcast_auto_play(&self, podcast: i64, on: bool) -> Result<(), AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || Ok(library.set_auto_play_next(podcast, on)?))
            .await?;
        self.player.recheck_next();
        Ok(())
    }

    /// The children of a browse node (05), or `None` for a podcast that isn't there.
    ///
    /// # Errors
    /// If the library fails.
    pub async fn browse_children(
        &self,
        node: BrowseNode,
    ) -> Result<Option<Vec<BrowseItem>>, AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || Ok(browse(&library, node)?)).await
    }

    /// Android Auto's search (D99): matching podcasts, then matching episodes, from the
    /// library.
    ///
    /// # Errors
    /// If the library fails.
    pub async fn browse_search(&self, query: String) -> Result<Vec<BrowseItem>, AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || Ok(browse_search(&library, &query)?))
            .await
    }

    /// The episode that follows `episode` (R5: its podcast's order and auto-play next);
    /// `None` to stop.
    ///
    /// # Errors
    /// If the episode doesn't exist or the library fails.
    pub async fn next_episode(&self, episode: i64) -> Result<Option<i64>, AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || Ok(library.next_episode(episode)?))
            .await
    }

    /// An episode's title and podcast, e.g. after the player moved on to it by itself.
    ///
    /// # Errors
    /// If it doesn't exist or the library fails.
    pub async fn episode_titles(&self, episode: i64) -> Result<EpisodeTitles, AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || {
            let (title, podcast_title) = library.titles(episode)?;
            Ok(EpisodeTitles {
                title,
                podcast_title,
            })
        })
        .await
    }

    /// Marks an episode played (it starts over next time) or unplayed (03).
    ///
    /// # Errors
    /// If the library fails.
    pub async fn mark_played(&self, episode: i64, played: bool) -> Result<(), AppError> {
        let library = Arc::clone(&self.library);
        let podcast = self
            .blocking(move || {
                library.mark_played(episode, played)?;
                Ok(library.podcast_of(episode).ok())
            })
            .await?;
        self.player.recheck_next();
        self.library_changed(podcast.into_iter().collect());
        Ok(())
    }

    /// Sets the podcast's speed (D39); if one of its episodes is playing, it changes now.
    ///
    /// # Errors
    /// If it doesn't exist or the library fails.
    pub async fn set_podcast_speed(&self, podcast: i64, speed: f32) -> Result<(), AppError> {
        let speed = clamp_speed(speed);
        let library = Arc::clone(&self.library);
        // The episode loaded or opening, not the one heard: right after a load nothing is.
        let current = self
            .player
            .library_item()
            .and_then(|i| i64::try_from(i).ok());
        let playing_it = self
            .blocking(move || {
                library.set_podcast_speed(podcast, speed)?;
                Ok(current.is_some_and(|e| library.podcast_of(e).ok() == Some(podcast)))
            })
            .await?;
        if playing_it {
            self.player.set_speed(speed);
        }
        Ok(())
    }

    /// What "play X on podist" plays (D79, 05): X is a podcast; its newest episode in
    /// progress, else its newest. An empty query resumes the episode played last. `None`
    /// when nothing matches.
    ///
    /// # Errors
    /// If the library fails.
    pub async fn voice_search(&self, query: String) -> Result<Option<LastPlayed>, AppError> {
        if query.trim().is_empty() {
            return self.last_played().await;
        }
        let library = Arc::clone(&self.library);
        self.blocking(move || {
            let Some(episode) = library.voice_pick(&query)? else {
                return Ok(None);
            };
            let (title, podcast_title) = library.titles(episode)?;
            Ok(Some(LastPlayed {
                episode,
                title,
                podcast_title,
                position_ms: library.position(episode)?,
            }))
        })
        .await
    }

    /// The episode played last and where, for playback resumption (05); `None` if none.
    ///
    /// # Errors
    /// If the library fails.
    pub async fn last_played(&self) -> Result<Option<LastPlayed>, AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || {
            Ok(library.last_played()?.map(|l| LastPlayed {
                episode: l.episode,
                title: l.title,
                podcast_title: l.podcast_title,
                position_ms: l.position_ms,
            }))
        })
        .await
    }

    /// Podcasts matching `query` by name (03: Podcast Index, keyless for now; cached 24 h).
    ///
    /// # Errors
    /// [`AppError::Network`] if search can't be reached or answers with something else.
    pub async fn search(&self, query: String) -> Result<Vec<SearchResult>, AppError> {
        let search = Arc::clone(&self.search);
        self.run(async move {
            Ok(search
                .search(&query)
                .await?
                .into_iter()
                .map(|r| SearchResult {
                    title: r.title,
                    author: r.author,
                    feed_url: r.feed_url,
                    artwork_url: r.artwork_url,
                    episode_count: r.episode_count,
                })
                .collect())
        })
        .await
    }

    /// Refreshes every podcast (03: four at a time, conditional GET).
    ///
    /// # Errors
    /// Only if the library can't be read; feeds that fail are counted in the report.
    pub async fn refresh_all(&self) -> Result<RefreshReport, AppError> {
        let library = Arc::clone(&self.library);
        let (report, touched) = self
            .run(async move {
                let r = Arc::clone(&library).refresh_all().await?;
                let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
                // Browsers reload only if something changed: every podcast may have.
                let touched = if r.updated > 0 || r.new_episodes > 0 {
                    library
                        .podcasts()
                        .map_or_else(|_| Vec::new(), |ps| ps.into_iter().map(|p| p.id).collect())
                } else {
                    Vec::new()
                };
                let report = RefreshReport {
                    updated: count(r.updated),
                    new_episodes: count(r.new_episodes),
                    failed: count(r.failed.len()),
                };
                Ok((report, touched))
            })
            .await?;
        if !touched.is_empty() {
            self.library_changed(touched);
        }
        Ok(report)
    }

    /// The podcasts, by title. Async so a refresh's database write never blocks the UI.
    ///
    /// # Errors
    /// If the library can't be read.
    pub async fn podcasts(&self) -> Result<Vec<PodcastSummary>, AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || {
            Ok(library
                .podcasts()?
                .into_iter()
                .map(|p| PodcastSummary {
                    id: p.id,
                    title: p.title,
                    feed_url: p.feed_url,
                    new_episodes: p.new_episodes,
                    in_progress: p.in_progress,
                })
                .collect())
        })
        .await
    }

    /// A podcast's episodes in its order (oldest or newest first, 03).
    ///
    /// # Errors
    /// If the library can't be read.
    pub async fn episodes(&self, podcast: i64) -> Result<Vec<EpisodeSummary>, AppError> {
        let library = Arc::clone(&self.library);
        self.blocking(move || {
            Ok(library
                .episodes(podcast)?
                .into_iter()
                .map(|e| EpisodeSummary {
                    id: e.id,
                    title: e.title,
                    published_at: e.published_at,
                    duration_ms: e.duration_ms,
                    download: e.download.into(),
                    position_ms: e.position_ms,
                    played: e.played,
                })
                .collect())
        })
        .await
    }

    /// Downloads an episode now (04: two at a time, resumed, never spliced). Returns when
    /// it's complete.
    ///
    /// # Errors
    /// [`AppError::Network`] if the download fails after its attempts.
    pub async fn download_now(&self, episode: i64) -> Result<(), AppError> {
        let library = Arc::clone(&self.library);
        self.run(async move {
            // Asked for: automatic downloads may want it again (D71).
            library.set_declined(episode, false)?;
            library.download(episode).await?;
            Ok(())
        })
        .await?;
        self.silences.queue(episode);
        Ok(())
    }

    /// Deletes the downloads the user picked (D71), except `holding` and the player's open
    /// episode: they're
    /// marked declined, so automatic downloads leave them alone until the user downloads one
    /// again. Returns the ones deleted.
    ///
    /// # Errors
    /// [`AppError::Internal`] if the library fails.
    pub async fn delete_downloads(
        &self,
        episodes: Vec<i64>,
        holding: Vec<i64>,
    ) -> Result<Vec<i64>, AppError> {
        let library = Arc::clone(&self.library);
        // Also the episode the player has open: Kotlin's view of it can lag (D71).
        let mut holding = holding;
        holding.extend(self.held_episode());
        self.blocking(move || Ok(library.delete_by_user(&episodes, &holding)?))
            .await
    }

    /// M0 check that TLS works on the device: GET `url` and return the HTTP status code.
    ///
    /// # Errors
    /// Returns [`AppError::Network`] on connection or TLS failure.
    pub async fn http_status(&self, url: String) -> Result<u16, AppError> {
        let http = self.http.clone();
        self.run(async move { Ok(http.status(&url).await?) }).await
    }
}

impl App {
    fn build(
        config: &AppConfig,
        events: Arc<dyn AppEvents>,
        make_sink: SinkFactory,
    ) -> Result<Arc<Self>, AppError> {
        let http = Http::new(&config.user_agent)?;
        let db = Db::open(std::path::Path::new(&config.data_dir))
            .map_err(|e| AppError::Internal(e.to_string()))?;
        let library = Arc::new(Library::new(
            db,
            http.clone(),
            std::path::PathBuf::from(&config.download_dir),
            std::path::Path::new(&config.data_dir).join("artwork"),
        ));
        let search = Arc::new(Search::new(
            http.clone(),
            config
                .search_url
                .as_deref()
                .unwrap_or(podist_core::search::KEYLESS_URL),
        ));
        // The player's reports (speed, position) are saved in the order they happen, off
        // its thread.
        let (reports, received) = std::sync::mpsc::channel::<Saved>();
        let saver = reports.clone();
        let store = Arc::clone(&library);
        let jump_log = Arc::new(JumpLog {
            path: std::path::Path::new(&config.data_dir).join("smart-skip-jumps.tsv"),
            on: std::sync::atomic::AtomicBool::new(false),
        });
        let log = Arc::clone(&jump_log);
        std::thread::Builder::new()
            .name("podist-save".into())
            .spawn(move || {
                for report in received {
                    save(&store, &log, report);
                }
            })
            .map_err(|e| AppError::Internal(format!("can't start player: {e}")))?;
        let silences = Arc::new(
            Silences::start(Arc::new(LibraryStore(Arc::clone(&library))))
                .map_err(|e| AppError::Internal(format!("can't start analysis: {e}")))?,
        );
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("podist-core")
            .enable_all()
            .build()
            .map_err(|e| AppError::Internal(format!("can't start runtime: {e}")))?;
        // The next episode, opened like any other, to follow without a gap (R2, R5).
        let which_library = Arc::clone(&library);
        let open_library = Arc::clone(&library);
        let open_handle = runtime.handle().clone();
        let open_silences = Arc::clone(&silences);
        let next = player::NextProvider {
            which: Arc::new(move |item| {
                let episode = which_library
                    .next_episode(i64::try_from(item).ok()?)
                    .ok()??;
                u64::try_from(episode).ok()
            }),
            open: Arc::new(move |item, start_ms, cancel| {
                let episode = i64::try_from(item).map_err(|e| e.to_string())?;
                open_episode(
                    &open_library,
                    &open_handle,
                    &open_silences,
                    episode,
                    start_ms,
                    &cancel,
                    // What follows, or the one playing reopened (D53): it is analysed already
                    // or being analysed, so nothing running is stopped for it.
                    false,
                )
            }),
        };
        let player = match Player::start(
            make_sink,
            Arc::clone(&events),
            Box::new(move |report| {
                let _ = reports.send(Saved::Report(report));
            }),
            next,
        ) {
            Ok(player) => player,
            Err(e) => {
                // Dropping a runtime blocks (and panics in an async caller): let it go.
                runtime.shutdown_background();
                return Err(AppError::Internal(format!("can't start player: {e}")));
            }
        };
        player.set_smart_skip(smart_skip(&library, &silences));
        // The app started: a cleanup (04), and last session's search artwork goes (D65),
        // off the caller's thread.
        let cleaner = Arc::clone(&library);
        runtime.handle().spawn_blocking(move || {
            cleaner.clear_search_artwork();
            cleaner.run_cleanup(&[])
        });
        Ok(Arc::new(Self {
            handle: runtime.handle().clone(),
            runtime: Some(runtime),
            http,
            library,
            search,
            player,
            events,
            silences,
            jump_log,
            saver: std::sync::Mutex::new(saver),
        }))
    }

    /// Runs blocking `work` (database reads) on the runtime's blocking pool, so it never
    /// holds up the async workers' network tasks.
    async fn blocking<T, F>(&self, work: F) -> Result<T, AppError>
    where
        T: Send + 'static,
        F: FnOnce() -> Result<T, AppError> + Send + 'static,
    {
        let handle = self.handle.clone();
        self.run(async move {
            handle
                .spawn_blocking(work)
                .await
                .map_err(|e| AppError::Internal(format!("task failed: {e}")))?
        })
        .await
    }

    /// Runs `work` on the core runtime and waits for it. If Kotlin cancels the call
    /// (UniFFI drops this future), the work is aborted too.
    async fn run<T, F>(&self, work: F) -> Result<T, AppError>
    where
        T: Send + 'static,
        F: Future<Output = Result<T, AppError>> + Send + 'static,
    {
        AbortOnDrop(self.handle.spawn(work))
            .await
            .map_err(|e| AppError::Internal(format!("task failed: {e}")))?
    }
}

/// A `JoinHandle` that aborts its task when dropped; tokio's own handle just detaches.
struct AbortOnDrop<T>(JoinHandle<T>);

impl<T> Future for AbortOnDrop<T> {
    type Output = Result<T, JoinError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.0).poll(cx)
    }
}

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use audio_engine::decode::Decoder;
    use player::Opener;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// Records callbacks.
    #[derive(Default)]
    struct Recorder {
        states: std::sync::Mutex<Vec<PlayerState>>,
        errors: std::sync::Mutex<Vec<(Option<u64>, String)>>,
        advanced: std::sync::Mutex<Vec<u64>>,
        landed: std::sync::atomic::AtomicUsize,
        changed: std::sync::Mutex<Vec<Vec<i64>>>,
    }

    impl AppEvents for Recorder {
        fn player_state(&self, state: PlayerState) {
            self.states.lock().unwrap().push(state);
        }
        fn item_advanced(&self, item_id: u64, _: u64, _: u64) {
            self.advanced.lock().unwrap().push(item_id);
        }
        fn playback_error(&self, item_id: Option<u64>, message: String) {
            self.errors.lock().unwrap().push((item_id, message));
        }
        fn smart_skip_landed(&self) {
            self.landed
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        fn library_changed(&self, podcasts: Vec<i64>) {
            self.changed.lock().unwrap().push(podcasts);
        }
    }

    /// A fresh data dir per call (tests run in parallel).
    fn config() -> AppConfig {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("podist-ffi-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        AppConfig {
            user_agent: "podist-test".into(),
            data_dir: dir.display().to_string(),
            download_dir: dir.join("downloads").display().to_string(),
            search_url: None,
        }
    }

    /// An app whose audio goes to a real-time null sink (no audio hardware needed).
    fn app_with(events: Arc<Recorder>) -> Arc<App> {
        App::build(&config(), events, Box::new(default_sink)).unwrap()
    }

    fn app() -> Arc<App> {
        app_with(Arc::new(Recorder::default()))
    }

    fn fixture(name: &str) -> String {
        format!(
            "{}/../audio-engine/tests/fixtures/{name}",
            env!("CARGO_MANIFEST_DIR")
        )
    }

    fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
        let start = std::time::Instant::now();
        while !cond() {
            assert!(start.elapsed() < Duration::from_secs(5), "never: {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn plays_a_file_and_reports_state() {
        let events = Arc::new(Recorder::default());
        let app = app_with(Arc::clone(&events));
        assert_eq!(app.player_state().state, PlaybackState::Idle);
        app.load_file(fixture("tone_44k_stereo.flac"), 7, 0);
        app.play();
        wait_until("playing past 200 ms", || {
            app.player_state().position_ms.is_some_and(|ms| ms > 200)
        });
        let s = app.player_state();
        assert_eq!(s.state, PlaybackState::Playing);
        assert_eq!(s.item_id, Some(7));
        assert_eq!(s.duration_ms, Some(1000));
        assert!((s.speed - 1.0).abs() < f32::EPSILON);
        wait_until("a state callback", || {
            events
                .states
                .lock()
                .unwrap()
                .iter()
                .any(|st| st.state == PlaybackState::Playing && st.item_id == Some(7))
        });
        assert_eq!(s.audio_session_id, None, "no session on the host");
    }

    #[test]
    fn controls_return_numbers_the_state_reaches() {
        let events = Arc::new(Recorder::default());
        let app = app_with(Arc::clone(&events));
        assert_eq!(app.load_file(fixture("tone_44k_stereo.flac"), 1, 0), 1);
        assert_eq!(app.play(), 2);
        let seek = app.seek_to(500);
        assert_eq!(seek, 3);
        wait_until("the seek handled", || {
            events
                .states
                .lock()
                .unwrap()
                .iter()
                .any(|s| s.last_command == seek)
        });
        // The state that says the seek is done shows its target.
        let states = events.states.lock().unwrap();
        let done = states.iter().find(|s| s.last_command == seek).unwrap();
        assert!(done.position_ms.unwrap_or(0) >= 500, "{done:?}");
    }

    #[test]
    fn a_speed_set_before_the_first_load_applies_to_it() {
        let app = app();
        app.set_speed(9.0); // clamped
        app.load_file(fixture("tone_44k_stereo.flac"), 1, 0);
        app.play();
        wait_until("playing at 3x", || {
            let s = app.player_state();
            s.state == PlaybackState::Playing && (s.speed - 3.0).abs() < f32::EPSILON
        });
    }

    #[test]
    fn a_load_alone_does_not_play() {
        let app = app();
        app.load_file(fixture("tone_44k_stereo.flac"), 1, 300);
        std::thread::sleep(Duration::from_millis(200));
        let s = app.player_state();
        assert_ne!(s.state, PlaybackState::Playing);
        assert_eq!(s.position_ms.unwrap_or(300), 300, "nothing heard");
        app.play();
        wait_until("playing from the start point", || {
            app.player_state().position_ms.is_some_and(|ms| ms > 300)
        });
    }

    #[test]
    fn a_seek_after_the_end_plays_again() {
        let app = app();
        app.load_file(fixture("tone_48k_mono.wav"), 1, 0);
        app.play();
        wait_until("ended", || app.player_state().state == PlaybackState::Ended);
        app.seek_to(0);
        app.play();
        wait_until("playing again", || {
            let s = app.player_state();
            s.state == PlaybackState::Playing && s.position_ms.is_some_and(|ms| ms > 100)
        });
    }

    #[test]
    fn pause_play_skip_and_speed() {
        let app = app();
        app.load_file(fixture("tone_44k_stereo.flac"), 1, 0);
        app.play();
        wait_until("playing", || {
            app.player_state().position_ms.is_some_and(|ms| ms > 100)
        });
        app.pause();
        wait_until("paused", || {
            app.player_state().state == PlaybackState::Paused
        });
        std::thread::sleep(Duration::from_millis(50)); // the 10 ms fade-out finishes
        let held = app.player_state().position_ms.unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(
            app.player_state().position_ms,
            Some(held),
            "paused: position holds"
        );
        app.skip_input(SkipDirection::Back);
        wait_until("back to the start", || {
            app.player_state().position_ms == Some(0)
        });
        app.seek_to(600);
        app.set_speed(1.5);
        app.play();
        wait_until("playing at 1.5x", || {
            let s = app.player_state();
            s.state == PlaybackState::Playing && (s.speed - 1.5).abs() < f32::EPSILON
        });
        app.skip_input(SkipDirection::Forward);
        wait_until("forward past the end", || {
            app.player_state().state == PlaybackState::Ended
        });
    }

    #[test]
    fn controls_before_anything_loaded_do_nothing() {
        let app = app();
        app.pause();
        app.seek_to(100);
        app.skip_input(SkipDirection::Forward);
        app.set_speed(2.0);
        wait_until("all four handled", || app.player_state().last_command == 4);
        assert_eq!(
            app.player_state(),
            PlayerState {
                speed: 2.0,
                last_command: 4,
                ..PlayerState::IDLE
            }
        );
    }

    #[test]
    fn controls_answer_at_once_and_drop_does_not_wait() {
        let events = Arc::new(Recorder::default());
        let app = app_with(Arc::clone(&events));
        app.load_file(fixture("tone_44k_stereo.flac"), 1, 0);
        app.play();
        wait_until("playing", || {
            app.player_state().state == PlaybackState::Playing
        });
        app.pause();
        // A state callback right after the call, well before the 1 s idle tick.
        wait_until("paused callback", || {
            events.states.lock().unwrap().last().map(|s| s.state) == Some(PlaybackState::Paused)
        });
        let start = std::time::Instant::now();
        drop(app);
        assert!(start.elapsed() < Duration::from_millis(50), "drop blocked");
    }

    /// A sink that has no device.
    struct NoDevice;
    impl Sink for NoDevice {
        fn open(
            &mut self,
            _: audio_engine::sink::SinkConfig,
        ) -> Result<audio_engine::sink::SinkInfo, audio_engine::sink::SinkError> {
            Err(audio_engine::sink::SinkError::NoDevice)
        }
        fn start(
            &mut self,
            _: Box<dyn audio_engine::sink::RenderFn>,
        ) -> Result<(), audio_engine::sink::SinkError> {
            unreachable!("never opened")
        }
        fn stop(&mut self) -> Result<(), audio_engine::sink::SinkError> {
            Ok(())
        }
        fn presented_frames(&self) -> Option<(u64, std::time::Instant)> {
            None
        }
        fn session_id(&self) -> Option<i32> {
            None
        }
    }

    #[test]
    fn no_audio_output_is_a_playback_error() {
        let events = Arc::new(Recorder::default());
        let app = App::build(&config(), events.clone(), Box::new(|| Box::new(NoDevice))).unwrap();
        app.load_file(fixture("tone_44k_stereo.flac"), 3, 0);
        app.play();
        wait_until("two errors", || events.errors.lock().unwrap().len() == 2);
        let errors = events.errors.lock().unwrap();
        assert_eq!(errors[0].0, Some(3));
        assert_eq!(errors[1].0, None);
        assert!(errors[0].1.starts_with("audio output: "), "{}", errors[0].1);
        assert_eq!(app.player_state().state, PlaybackState::Idle);
    }

    /// A listener whose state callback panics (a Kotlin exception, through UniFFI).
    #[derive(Default)]
    struct Throwing {
        errors: std::sync::Mutex<Vec<Option<u64>>>,
    }

    impl AppEvents for Throwing {
        fn player_state(&self, _: PlayerState) {
            panic!("listener bug");
        }
        fn item_advanced(&self, _: u64, _: u64, _: u64) {}
        fn playback_error(&self, item_id: Option<u64>, _: String) {
            self.errors.lock().unwrap().push(item_id);
        }
        fn smart_skip_landed(&self) {}
        fn library_changed(&self, _: Vec<i64>) {}
    }

    #[test]
    fn a_throwing_listener_does_not_stop_the_player() {
        let events = Arc::new(Throwing::default());
        let app = App::build(&config(), events.clone(), Box::new(default_sink)).unwrap();
        app.load_file(fixture("tone_44k_stereo.flac"), 1, 0);
        app.play();
        wait_until("playing", || {
            app.player_state().state == PlaybackState::Playing
        });
        // Still taking commands after the panicking callbacks.
        app.load_file("/nonexistent.mp3".into(), 2, 0);
        wait_until("error delivered", || {
            *events.errors.lock().unwrap() == [Some(2)]
        });
    }

    #[test]
    fn a_reload_under_the_same_id_takes_its_duration_once_heard() {
        let app = app();
        app.load_file(fixture("tone_44k_stereo.flac"), 1, 0);
        app.play();
        wait_until("1 s file", || app.player_state().duration_ms == Some(1000));
        // Playback is still on: the new file plays without another `play`.
        app.load_file(fixture("tone_48k_mono.wav"), 1, 0);
        wait_until("0.5 s file", || app.player_state().duration_ms == Some(500));
    }

    #[test]
    fn bad_files_are_playback_errors() {
        let events = Arc::new(Recorder::default());
        let app = app_with(Arc::clone(&events));
        app.load_file("/nonexistent.mp3".into(), 1, 0);
        let not_audio = std::env::temp_dir().join("podist-ffi-not-audio.txt");
        std::fs::write(&not_audio, b"hello").unwrap();
        app.load_file(not_audio.display().to_string(), 2, 0);
        wait_until("two errors", || events.errors.lock().unwrap().len() == 2);
        let errors = events.errors.lock().unwrap();
        assert_eq!(errors[0].0, Some(1));
        assert!(errors[0].1.contains("/nonexistent.mp3"), "{}", errors[0].1);
        assert_eq!(errors[1].0, Some(2));
        assert!(format!("{app:?}").contains("App"));
    }

    #[test]
    fn speed_presets_come_from_core() {
        assert!((next_speed_preset(1.0) - 1.2).abs() < f32::EPSILON);
    }

    #[test]
    fn version_comes_from_core() {
        assert_eq!(version(), podist_core::version());
    }

    #[test]
    fn active_downloads_join_the_status_lists() {
        use podist_core::plan::{Plan, Skip, Want};
        let plan = Plan {
            download: vec![(1, Want::Next)],
            skipped: vec![
                (2, Want::Upcoming, Skip::OverBudget),
                (3, Want::InProgress, Skip::Metered),
            ],
        };
        // 1 planned and running, 2 skipped but running (the user asked), 9 not wanted.
        let (to_download, waiting) = status_lists(&plan, &[1, 2, 9]);
        assert_eq!(
            to_download,
            [
                (1, StatusReason::Next),
                (2, StatusReason::Upcoming),
                (9, StatusReason::Asked),
            ]
        );
        assert_eq!(waiting, [(3, StatusReason::Metered)]);
    }

    #[test]
    fn status_reasons_follow_the_plans() {
        use podist_core::plan::{Held, Skip, Want};
        let held = [
            Held::Wanted(Want::Next),
            Held::Wanted(Want::InProgress),
            Held::Wanted(Want::Upcoming),
            Held::Playing,
            Held::Kept,
            Held::Played,
            Held::Other,
        ];
        let skips = [Skip::OverBudget, Skip::Metered, Skip::FailedRecently];
        let reasons: Vec<StatusReason> = held
            .into_iter()
            .map(StatusReason::from)
            .chain(skips.into_iter().map(StatusReason::from))
            .collect();
        assert_eq!(
            reasons,
            [
                StatusReason::Next,
                StatusReason::InProgress,
                StatusReason::Upcoming,
                StatusReason::Playing,
                StatusReason::Kept,
                StatusReason::Played,
                StatusReason::Other,
                StatusReason::OverBudget,
                StatusReason::Metered,
                StatusReason::FailedRecently,
            ]
        );
    }

    #[tokio::test]
    async fn http_status_returns_code() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf).await.unwrap();
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
        });
        assert_eq!(app().http_status(url).await.unwrap(), 200);
    }

    /// Serves each body once, in order, to one connection each.
    async fn serve_bodies(bodies: Vec<&'static str>) -> String {
        serve_with(|_| bodies.into_iter().map(String::from).collect()).await
    }

    /// Like [`serve_bodies`], with bodies built from the server's base URL.
    async fn serve_with(bodies: impl FnOnce(&str) -> Vec<String>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let url = format!("{base}/feed");
        let bodies = bodies(&base);
        tokio::spawn(async move {
            for body in bodies {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await.unwrap();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(response.as_bytes()).await.unwrap();
            }
        });
        url
    }

    const FEED: &str = "<rss version=\"2.0\"><channel><title>Show</title>\
        <item><guid>a</guid><title>A</title><pubDate>Tue, 02 Jan 2024 10:00:00 +0000</pubDate>\
        <enclosure url=\"https://e/a.mp3\" type=\"audio/mpeg\"/></item></channel></rss>";

    #[tokio::test]
    async fn library_subscribe_list_and_refresh() {
        let url = serve_bodies(vec![FEED, FEED, "not a feed"]).await;
        let app = app();
        let id = app.subscribe(format!("  {url} ")).await.unwrap();
        assert_eq!(
            app.podcasts().await.unwrap(),
            [PodcastSummary {
                id,
                title: "Show".into(),
                feed_url: url.clone(),
                new_episodes: 0,
                in_progress: 0,
            }]
        );
        assert_eq!(
            app.episodes(id).await.unwrap(),
            [EpisodeSummary {
                id: 1,
                title: "A".into(),
                published_at: Some(1_704_189_600),
                duration_ms: None,
                download: DownloadState::None,
                position_ms: 0,
                played: false,
            }]
        );
        let report = app.refresh_all().await.unwrap();
        assert_eq!(
            report,
            RefreshReport {
                updated: 1,
                new_episodes: 0,
                failed: 0
            }
        );
        let report = app.refresh_all().await.unwrap();
        assert_eq!(report.failed, 1, "the server now answers with junk");
    }

    #[tokio::test]
    async fn a_podcast_preview_for_search() {
        let url = serve_with(|base| {
            vec![format!(
                "<rss version=\"2.0\"><channel><title>S</title><description>About</description>\
                 <item><guid>a</guid><title>A</title><pubDate>Mon, 01 Dec 2026 10:00:00 GMT</pubDate>\
                 <enclosure url=\"{base}/a.mp3\" type=\"audio/mpeg\"/></item></channel></rss>"
            )]
        })
        .await;
        let app = app();
        let p = app.preview_podcast(url, 5).await.unwrap();
        assert_eq!(
            (p.title.as_str(), p.description.as_deref(), p.artwork_url),
            ("S", Some("About"), None)
        );
        assert_eq!(
            p.episodes,
            [PreviewEpisode {
                title: "A".into(),
                published_at: Some(1_796_119_200),
                duration_ms: None,
            }]
        );
        assert_eq!(app.podcasts().await.unwrap(), []);
        // An unreachable image is an error, not a crash.
        assert!(
            app.artwork_for_url("http://127.0.0.1:9/x.png".into(), ArtworkSize::Small)
                .await
                .is_err()
        );
    }

    /// `days` days ago, in Unix seconds and as an RSS date (RFC 2822, GMT): `new` lists only
    /// the last 14 days (D66), so fixtures date themselves from now.
    fn days_ago(days: i64) -> (i64, String) {
        let unix = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs(),
        )
        .unwrap()
            - days * 86_400;
        let unix = unix - unix.rem_euclid(60); // whole minutes, as RSS dates are written
        let (day, secs) = (unix.div_euclid(86_400), unix.rem_euclid(86_400));
        // Civil date from days since 1970 (Howard Hinnant's algorithm).
        let z = day + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let d = doy - (153 * mp + 2) / 5 + 1;
        let m = if mp < 10 { mp + 3 } else { mp - 9 };
        let y = yoe + era * 400 + i64::from(m <= 2);
        let weekday = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"]
            [usize::try_from(day.rem_euclid(7)).unwrap()];
        let month = [
            "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
        ][usize::try_from(m - 1).unwrap()];
        let text = format!(
            "{weekday}, {d:02} {month} {y} {:02}:{:02}:00 GMT",
            secs / 3600,
            secs % 3600 / 60
        );
        (unix, text)
    }

    #[tokio::test]
    async fn new_episodes_are_newest_first_with_date_and_length() {
        let ((new_at, new_date), (old_at, old_date), (_, stale_date)) =
            (days_ago(1), days_ago(10), days_ago(20));
        let url = serve_with(move |base| {
            vec![format!(
                "<rss version=\"2.0\" xmlns:itunes=\"http://www.itunes.com/dtds/podcast-1.0.dtd\">\
                 <channel><title>S</title>\
                 <item><guid>stale</guid><title>Stale</title><pubDate>{stale_date}</pubDate>\
                 <enclosure url=\"{base}/stale.mp3\" type=\"audio/mpeg\"/></item>\
                 <item><guid>old</guid><title>Old</title>\
                 <pubDate>{old_date}</pubDate><itunes:duration>600</itunes:duration>\
                 <enclosure url=\"{base}/old.mp3\" type=\"audio/mpeg\"/></item>\
                 <item><guid>new</guid><title>New</title>\
                 <pubDate>{new_date}</pubDate><itunes:duration>1:00:00</itunes:duration>\
                 <enclosure url=\"{base}/new.mp3\" type=\"audio/mpeg\"/></item>\
                 </channel></rss>"
            )]
        })
        .await;
        let app = app();
        app.subscribe(url).await.unwrap();
        let page = app.new_episodes(10).await.unwrap();
        let got: Vec<_> = page
            .iter()
            .map(|e| (e.title.as_str(), e.published_at, e.duration_ms))
            .collect();
        assert_eq!(
            got,
            [
                ("New", Some(new_at), Some(3_600_000)),
                ("Old", Some(old_at), Some(600_000)),
            ],
            "the 20-day-old one isn't new"
        );
    }

    #[tokio::test]
    async fn download_an_episode() {
        let url = serve_with(|base| {
            vec![
                format!(
                    "<rss version=\"2.0\"><channel><title>S</title><item><guid>a</guid>\
                     <enclosure url=\"{base}/a.mp3\" type=\"audio/mpeg\"/></item></channel></rss>"
                ),
                "AUDIO".into(),
            ]
        })
        .await;
        let app = app();
        let id = app.subscribe(url).await.unwrap();
        let episode = app.episodes(id).await.unwrap()[0].id;
        app.download_now(episode).await.unwrap();
        assert_eq!(
            app.episodes(id).await.unwrap()[0].download,
            DownloadState::Complete
        );
        assert_eq!(app.download_progress(episode), None, "finished");
        // A plan with nothing new to do, a cleanup with nothing to delete, the settings.
        let plan = app
            .run_download_plan(10 << 30, true, u32::MAX)
            .await
            .unwrap();
        assert_eq!(plan.downloaded, Vec::<i64>::new());
        assert_eq!(app.planned_downloads(10 << 30, true).await.unwrap(), 0);
        // Downloaded by hand and not wanted (no date: not among a newest-first podcast's
        // fresh episodes), so held for no reason the plan has.
        let status = app.download_status(10 << 30, true).await.unwrap();
        assert_eq!(
            status.downloaded,
            [StatusEpisode {
                id: episode,
                title: app.episodes(id).await.unwrap()[0].title.clone(),
                podcast_title: "S".into(),
                reason: StatusReason::Other,
                downloading: false,
            }]
        );
        assert!(
            status.used_bytes > 0 && status.to_download.is_empty() && status.waiting.is_empty()
        );
        assert_eq!(app.run_cleanup().await.unwrap(), Vec::<i64>::new());
        app.set_network(NetworkInfo {
            connected: true,
            metered: false,
        });
        let settings = DownloadSettings {
            cap_bytes: 5 << 30,
            mobile_allowed: true,
            keep_default: 4,
        };
        app.set_download_settings(settings).await.unwrap();
        assert_eq!(app.download_settings().await.unwrap(), settings);
        let downloads = app.downloads().await.unwrap();
        assert_eq!(downloads.len(), 1);
        assert_eq!(downloads[0].download, DownloadState::Complete);
        assert_eq!(downloads[0].bytes, downloads[0].total);
        assert!(downloads[0].bytes.is_some());
        assert_eq!(app.download_progress(999), None);
        // The user deletes it (D71): held by the player, it stays; otherwise it goes.
        let id = downloads[0].id;
        let kept = app.delete_downloads(vec![id], vec![id]).await.unwrap();
        assert_eq!(kept, Vec::<i64>::new());
        assert_eq!(app.delete_downloads(vec![id], vec![]).await.unwrap(), [id]);
        assert_eq!(app.downloads().await.unwrap(), Vec::<DownloadItem>::new());
        // Deleted by the user: no longer wanted, so neither held nor waiting.
        let status = app.download_status(10 << 30, false).await.unwrap();
        assert!(
            status.downloaded.is_empty()
                && status.to_download.is_empty()
                && status.waiting.is_empty()
        );
        let err = app.download_now(999).await.unwrap_err();
        assert!(matches!(err, AppError::Internal(_)), "{err:?}");
        let err = AppError::from(LibraryError::Download(
            podist_core::download::DownloadError::Short { got: 1, want: 2 },
        ));
        assert!(
            matches!(&err, AppError::Network(m) if m.contains("ended early")),
            "{err:?}"
        );
        let err = AppError::from(LibraryError::Download(
            podist_core::download::DownloadError::Io(std::io::Error::other("disk full")),
        ));
        assert!(
            matches!(&err, AppError::Internal(m) if m.contains("disk full")),
            "{err:?}"
        );
        let err = AppError::from(LibraryError::Download(
            podist_core::download::DownloadError::NotAudio,
        ));
        assert!(
            matches!(&err, AppError::Internal(m) if m.contains("web page")),
            "{err:?}"
        );
    }

    #[test]
    fn download_states_map() {
        use library::DownloadState as Core;
        let all = [
            Core::None,
            Core::Queued,
            Core::Partial,
            Core::Complete,
            Core::Failed,
        ];
        let mapped: Vec<DownloadState> = all.into_iter().map(Into::into).collect();
        assert_eq!(
            mapped,
            [
                DownloadState::None,
                DownloadState::Queued,
                DownloadState::Partial,
                DownloadState::Complete,
                DownloadState::Failed
            ]
        );
    }

    /// Serves raw responses (binary bodies allowed), one per connection. `None` stalls:
    /// headers for a long body, a little of it, then the connection hangs open.
    async fn serve_raw(responses: impl FnOnce(&str) -> Vec<Option<Vec<u8>>>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let responses = responses(&base);
        tokio::spawn(async move {
            let mut held = Vec::new();
            for response in responses {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await.unwrap();
                if let Some(bytes) = response {
                    sock.write_all(&bytes).await.unwrap();
                } else {
                    let stall = b"HTTP/1.1 200 OK\r\nContent-Length: 1000000\r\n\r\nfLaC";
                    sock.write_all(stall).await.unwrap();
                    held.push(sock);
                }
            }
            // Keep stalled connections open until the test ends.
            tokio::time::sleep(Duration::from_secs(30)).await;
            drop(held);
        });
        base
    }

    fn feed_bytes(base: &str) -> Vec<u8> {
        let body = format!(
            "<rss version=\"2.0\"><channel><title>S</title><item><guid>a</guid>\
             <enclosure url=\"{base}/a.flac\" type=\"audio/flac\"/></item></channel></rss>"
        );
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    // Multi-threaded: the scripted server must keep serving while the test waits.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stream_an_episode_while_it_downloads() {
        let audio = std::fs::read(fixture("tone_44k_stereo.flac")).unwrap();
        let base = serve_raw(move |base| {
            let mut file = format!(
                "HTTP/1.1 200 OK\r\nETag: \"t1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                audio.len()
            )
            .into_bytes();
            file.extend_from_slice(&audio);
            vec![Some(feed_bytes(base)), Some(file)]
        })
        .await;
        let events = Arc::new(Recorder::default());
        let app = app_with(Arc::clone(&events));
        let id = app.subscribe(format!("{base}/feed")).await.unwrap();
        let episode = app.episodes(id).await.unwrap()[0].id;
        app.load_episode(episode, Some(0));
        app.play();
        let item = u64::try_from(episode).unwrap();
        wait_until("streaming", || {
            let s = app.player_state();
            s.item_id == Some(item) && s.position_ms.is_some_and(|ms| ms > 200)
        });
        assert_eq!(app.player_state().duration_ms, Some(1000));
        let mut downloaded = false;
        for _ in 0..500 {
            if app.episodes(id).await.unwrap()[0].download == DownloadState::Complete {
                downloaded = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(downloaded, "the stream became a download");
    }

    // Multi-threaded: the scripted server must keep serving while the test waits.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stalled_stream_does_not_block_the_next_item() {
        let base = serve_raw(|base| vec![Some(feed_bytes(base)), None]).await;
        let events = Arc::new(Recorder::default());
        let app = app_with(Arc::clone(&events));
        let id = app.subscribe(format!("{base}/feed")).await.unwrap();
        let episode = app.episodes(id).await.unwrap()[0].id;
        app.load_episode(episode, Some(0));
        app.play();
        std::thread::sleep(Duration::from_millis(300)); // opening waits on the stalled body
        app.load_file(fixture("tone_48k_mono.wav"), 77, 0);
        wait_until("the file plays", || {
            let s = app.player_state();
            s.item_id == Some(77) && s.position_ms.is_some_and(|ms| ms > 100)
        });
        assert!(
            events.errors.lock().unwrap().is_empty(),
            "the abandoned stream's failure is expected, not reported: {:?}",
            events.errors.lock().unwrap()
        );
    }

    #[test]
    fn controls_while_an_item_opens_are_for_it() {
        let app = app();
        app.load_file(fixture("tone_44k_stereo.flac"), 1, 0);
        app.play();
        wait_until("the first item plays", || {
            let s = app.player_state();
            s.item_id == Some(1) && s.position_ms.is_some_and(|ms| ms > 100)
        });
        // An item that takes a while to open (a stream waiting for its first bytes).
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let wav = fixture("tone_48k_mono.wav");
        app.player.load_with(
            2,
            Some(0),
            Cancel::default(),
            false,
            open_with(move || {
                wait.recv().map_err(|e| e.to_string())?;
                let file = std::fs::File::open(wav).map_err(|e| e.to_string())?;
                SymphoniaDecoder::open(Box::new(file))
                    .map(|d| Box::new(d) as Box<dyn Decoder>)
                    .map_err(|e| e.to_string())
            }),
        );
        wait_until("the old item goes quiet", || {
            app.player_state().state == PlaybackState::Paused
        });
        // A seek now is for the new item; play stays wanted.
        app.seek_to(250);
        app.skip_input(SkipDirection::Back); // 250 ms − 15 s saturates at 0
        app.seek_to(250);
        go.send(()).unwrap();
        wait_until("the new item plays from the seek", || {
            let s = app.player_state();
            s.item_id == Some(2)
                && s.state == PlaybackState::Playing
                && s.position_ms.is_some_and(|ms| ms >= 250)
        });
    }

    /// Audio bytes that fail after the first `ok` bytes (a dropped stream).
    struct FailsAfter {
        bytes: std::io::Cursor<Vec<u8>>,
        ok: u64,
    }

    impl std::io::Read for FailsAfter {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.bytes.position() >= self.ok {
                return Err(std::io::Error::other("connection lost"));
            }
            let room = usize::try_from(self.ok - self.bytes.position()).unwrap_or(usize::MAX);
            let n = buf.len().min(room);
            std::io::Read::read(&mut self.bytes, &mut buf[..n])
        }
    }

    impl std::io::Seek for FailsAfter {
        fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
            std::io::Seek::seek(&mut self.bytes, to)
        }
    }

    impl podist_core::stream::MediaSource for FailsAfter {
        fn is_seekable(&self) -> bool {
            true
        }
        fn byte_len(&self) -> Option<u64> {
            None
        }
    }

    fn open_with(
        open: impl FnOnce() -> Result<Box<dyn Decoder>, String> + Send + 'static,
    ) -> Opener {
        Box::new(move || {
            open().map(|decoder| Opened {
                decoder,
                speed: None,
                start_ms: None,
                skipped_intro: false,
                skip: None,
            })
        })
    }

    #[test]
    fn opener_and_mid_stream_failures_are_reported() {
        let events = Arc::new(Recorder::default());
        let app = app_with(Arc::clone(&events));
        app.player.load_with(
            5,
            Some(0),
            Cancel::default(),
            false,
            open_with(|| Err("no such file".into())),
        );
        wait_until("the opener's error", || {
            events
                .errors
                .lock()
                .unwrap()
                .iter()
                .any(|(id, m)| *id == Some(5) && m == "no such file")
        });
        // Plays, then the source fails: the engine's failure reaches Kotlin.
        let audio = std::fs::read(fixture("tone_44k_stereo.flac")).unwrap();
        let ok = (audio.len() / 2) as u64;
        app.player.load_with(
            6,
            Some(0),
            Cancel::default(),
            false,
            open_with(move || {
                let source = FailsAfter {
                    bytes: std::io::Cursor::new(audio),
                    ok,
                };
                SymphoniaDecoder::open(Box::new(source))
                    .map(|d| Box::new(d) as Box<dyn Decoder>)
                    .map_err(|e| e.to_string())
            }),
        );
        app.play();
        wait_until("the mid-stream failure", || {
            events
                .errors
                .lock()
                .unwrap()
                .iter()
                .any(|(id, _)| *id == Some(6))
        });
    }

    #[test]
    fn a_speed_set_while_opening_beats_the_stored_one() {
        let app = app();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        let wav = fixture("tone_48k_mono.wav");
        app.player.load_with(
            3,
            Some(0),
            Cancel::default(),
            true,
            Box::new(move || {
                wait.recv().map_err(|e| e.to_string())?;
                let file = std::fs::File::open(wav).map_err(|e| e.to_string())?;
                Ok(Opened {
                    decoder: Box::new(
                        SymphoniaDecoder::open(Box::new(file)).map_err(|e| e.to_string())?,
                    ),
                    speed: Some(1.5), // the podcast's, read before the user's change
                    start_ms: None,
                    skipped_intro: false,
                    skip: None,
                })
            }),
        );
        app.set_speed(1.1);
        app.play();
        go.send(()).unwrap();
        wait_until("plays at the user's speed", || {
            let s = app.player_state();
            s.item_id == Some(3) && (s.speed - 1.1).abs() < 1e-6
        });
    }

    #[test]
    fn a_second_load_while_opening_keeps_play() {
        let app = app();
        let (_hold, wait) = std::sync::mpsc::channel::<()>();
        app.player.load_with(
            8,
            Some(0),
            Cancel::default(),
            false,
            open_with(move || {
                let _ = wait.recv(); // never answered: superseded below
                Err("superseded".into())
            }),
        );
        app.play();
        let wav = fixture("tone_48k_mono.wav");
        app.player.load_with(
            9,
            Some(0),
            Cancel::default(),
            false,
            open_with(move || {
                let file = std::fs::File::open(wav).map_err(|e| e.to_string())?;
                SymphoniaDecoder::open(Box::new(file))
                    .map(|d| Box::new(d) as Box<dyn Decoder>)
                    .map_err(|e| e.to_string())
            }),
        );
        wait_until("the second item plays without another play", || {
            let s = app.player_state();
            s.item_id == Some(9) && s.state == PlaybackState::Playing
        });
    }

    #[tokio::test]
    async fn search_by_name() {
        let base = serve_with(|_| {
            vec![
                r#"{"results":[{"collectionName":"Show","artistName":"Host","feedUrl":"https://e/feed","trackCount":3}]}"#.into(),
                "not json".into(),
            ]
        })
        .await;
        let app = App::build(
            &AppConfig {
                search_url: Some(base.replace("/feed", "/search")),
                ..config()
            },
            Arc::new(Recorder::default()),
            Box::new(default_sink),
        )
        .unwrap();
        assert_eq!(
            app.search("show".into()).await.unwrap(),
            [SearchResult {
                title: "Show".into(),
                author: Some("Host".into()),
                feed_url: "https://e/feed".into(),
                artwork_url: None,
                episode_count: Some(3),
            }]
        );
        let err = app.search("other".into()).await.unwrap_err();
        assert!(matches!(err, AppError::Internal(_)), "{err:?}");
        let err = app.search("third".into()).await.unwrap_err();
        assert!(matches!(err, AppError::Network(_)), "{err:?}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn podcast_settings_speed_and_unsubscribe() {
        let audio = std::fs::read(fixture("tone_44k_stereo.flac")).unwrap();
        let base = serve_raw(move |base| {
            let mut file = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                audio.len()
            )
            .into_bytes();
            file.extend_from_slice(&audio);
            vec![Some(feed_bytes(base)), Some(file)]
        })
        .await;
        let app = app();
        let id = app.subscribe(format!("{base}/feed")).await.unwrap();
        assert_eq!(
            app.podcast_settings(id).await.unwrap(),
            PodcastSettings {
                order: None,
                effective_order: EpisodeOrder::NewestFirst,
                speed: 1.0,
                skip_start_s: 0,
                played_tail_s: 30,
                auto_play_next: true,
                smart_single_tap: None,
                skip_start_snap: false,
                auto_download: true,
                keep_downloaded: 2,
                notify: false,
                notifications_on: false,
            }
        );
        app.set_podcast_downloads(id, false, 4).await.unwrap();
        let s = app.podcast_settings(id).await.unwrap();
        assert_eq!((s.auto_download, s.keep_downloaded), (false, 4));
        app.set_podcast_downloads(id, true, 2).await.unwrap();
        assert!(app.set_podcast_downloads(999, true, 2).await.is_err());
        // Notifications (D85): settings round-trip; nothing new to announce here.
        app.set_new_episode_notifications(true).await.unwrap();
        assert!(app.new_episode_notifications().await.unwrap());
        app.set_podcast_notify(id, true).await.unwrap();
        let s = app.podcast_settings(id).await.unwrap();
        assert!(s.notify && s.notifications_on);
        assert_eq!(app.take_new_episode_notice().await.unwrap(), None);
        app.new_episodes_seen().await.unwrap();
        assert!(app.set_podcast_notify(999, true).await.is_err());
        // The podcast's speed is where its episodes start (D39).
        app.set_podcast_speed(id, 1.5).await.unwrap();
        let episode = app.episodes(id).await.unwrap()[0].id;
        app.load_episode(episode, Some(0));
        app.play();
        wait_until("playing at the podcast's speed", || {
            let s = app.player_state();
            s.state == PlaybackState::Playing && (s.speed - 1.5).abs() < f32::EPSILON
        });
        // Setting it for the podcast changes it now (its episode is playing)...
        app.set_podcast_speed(id, 1.25).await.unwrap();
        wait_until("live speed follows", || {
            (app.player_state().speed - 1.25).abs() < f32::EPSILON
        });
        // ...and a speed change while it plays is remembered for the podcast.
        app.set_speed(9.0);
        let mut saved = false;
        for _ in 0..200 {
            if (app.podcast_settings(id).await.unwrap().speed - 3.0).abs() < 1e-6 {
                saved = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(saved, "clamped and saved");
        app.set_podcast_order(id, Some(EpisodeOrder::OldestFirst))
            .await
            .unwrap();
        let settings = app.podcast_settings(id).await.unwrap();
        assert_eq!(settings.order, Some(EpisodeOrder::OldestFirst));
        assert_eq!(settings.effective_order, EpisodeOrder::OldestFirst);
        // A file isn't an episode: its speed changes are nobody's.
        app.load_file(fixture("tone_48k_mono.wav"), 1 << 40, 0);
        app.set_speed(2.0);
        app.unsubscribe(id).await.unwrap();
        assert_eq!(app.podcasts().await.unwrap(), []);
        assert!(matches!(
            app.unsubscribe(id).await,
            Err(AppError::Internal(_))
        ));
        assert!(app.podcast_settings(id).await.is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn positions_are_saved_and_resumed() {
        let audio = std::fs::read(fixture("tone_44k_stereo.flac")).unwrap();
        let base = serve_raw(move |base| {
            let mut file = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                audio.len()
            )
            .into_bytes();
            file.extend_from_slice(&audio);
            vec![Some(feed_bytes(base)), Some(file)]
        })
        .await;
        let app = app();
        let id = app.subscribe(format!("{base}/feed")).await.unwrap();
        let episode = app.episodes(id).await.unwrap()[0].id;
        let item = u64::try_from(episode).unwrap();
        assert_eq!(app.last_played().await.unwrap(), None);
        app.load_episode(episode, Some(0));
        app.play();
        wait_until("playing past 300 ms", || {
            let s = app.player_state();
            s.item_id == Some(item) && s.position_ms.is_some_and(|ms| ms > 300)
        });
        app.pause();
        let saved = poll(
            || async { app.episodes(id).await.unwrap()[0].position_ms },
            |&ms| ms > 300,
        )
        .await;
        assert_eq!(
            app.last_played()
                .await
                .unwrap()
                .map(|l| (l.episode, l.title)),
            Some((episode, String::new()))
        );
        // Something else, then the episode again without a start: it resumes.
        app.load_file(fixture("tone_48k_mono.wav"), 1 << 40, 0);
        app.play();
        wait_until("the file plays", || {
            app.player_state().item_id == Some(1 << 40)
        });
        app.pause();
        // Heard now: the file. Without a start the episode resumes, not from 0.
        app.load_episode(episode, None);
        app.play();
        wait_until("resumed where it stopped", || {
            let s = app.player_state();
            s.item_id == Some(item) && s.position_ms.is_some_and(|ms| ms + 50 >= saved)
        });
        // Played to the end: played, and next time it starts over.
        poll(
            || async { app.episodes(id).await.unwrap()[0].clone() },
            |e| e.position_ms == 0 && e.played,
        )
        .await;
        // A pause and another load after the end don't save the end over that 0.
        app.pause();
        let n = app.load_file(fixture("tone_48k_mono.wav"), 1 << 40, 0);
        wait_until("both handled", || app.player_state().last_command >= n);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(app.episodes(id).await.unwrap()[0].position_ms, 0);
        assert_eq!(
            app.last_played().await.unwrap().map(|l| l.episode),
            Some(episode),
            "recorded once it opened"
        );
    }

    /// A WAV of `seconds` of silence (16-bit mono 8 kHz): longer than the fixtures, for skips.
    fn silence_wav(seconds: u32) -> Vec<u8> {
        let data = seconds * 8_000 * 2;
        let mut w = Vec::new();
        w.extend_from_slice(b"RIFF");
        w.extend_from_slice(&(36 + data).to_le_bytes());
        w.extend_from_slice(b"WAVEfmt ");
        w.extend_from_slice(&16u32.to_le_bytes());
        w.extend_from_slice(&1u16.to_le_bytes()); // PCM
        w.extend_from_slice(&1u16.to_le_bytes()); // mono
        w.extend_from_slice(&8_000u32.to_le_bytes());
        w.extend_from_slice(&16_000u32.to_le_bytes());
        w.extend_from_slice(&2u16.to_le_bytes());
        w.extend_from_slice(&16u16.to_le_bytes());
        w.extend_from_slice(b"data");
        w.extend_from_slice(&data.to_le_bytes());
        w.resize(w.len() + data as usize, 0);
        w
    }

    /// "Play S on podist" (D79): the podcast named, its episode; nothing for no match; the
    /// last played for no name.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn voice_search_plays_the_podcast_named() {
        let base = serve_raw(|base| vec![Some(feed_bytes(base))]).await;
        let app = app();
        let id = app.subscribe(format!("{base}/feed")).await.unwrap();
        let episode = app.episodes(id).await.unwrap()[0].id;
        let found = app.voice_search("s".into()).await.unwrap().unwrap();
        assert_eq!(
            (found.episode, found.podcast_title.as_str()),
            (episode, "S")
        );
        assert_eq!(
            app.voice_search("nothing like it".into()).await.unwrap(),
            None
        );
        assert_eq!(
            app.voice_search(" ".into()).await.unwrap(),
            None,
            "nothing played yet"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_next_episode_is_asked_for() {
        let base = serve_raw(|base| vec![Some(feed_bytes(base))]).await;
        let app = app();
        let id = app.subscribe(format!("{base}/feed")).await.unwrap();
        let episode = app.episodes(id).await.unwrap()[0].id;
        assert_eq!(
            app.next_episode(episode).await.unwrap(),
            None,
            "the only one"
        );
        assert!(app.next_episode(9_999).await.is_err());
    }

    /// The `new` list's settings (D83): stored, followed by Android Auto's "New", told.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_new_list_follows_its_settings() {
        let base = serve_raw(|base| vec![Some(fresh_feed_bytes(base))]).await;
        let events = Arc::new(Recorder::default());
        let app = app_with(Arc::clone(&events));
        app.subscribe(format!("{base}/feed")).await.unwrap();
        let new = |app: &App| {
            browse(&app.library, BrowseNode::New)
                .unwrap()
                .unwrap()
                .len()
        };
        assert_eq!(new(&app), 2);
        let settings = NewListSettings { count: 1, days: 7 };
        app.set_new_list_settings(settings).await.unwrap();
        assert_eq!(app.new_list_settings().await.unwrap(), settings);
        assert_eq!(new(&app), 1);
        assert_eq!(events.changed.lock().unwrap().last(), Some(&Vec::new()));
    }

    /// A feed of two episodes published today (both on the `new` list).
    fn fresh_feed_bytes(base: &str) -> Vec<u8> {
        let date = "Tue, 15 Dec 2099 10:00:00 +0000";
        let body = format!(
            "<rss version=\"2.0\"><channel><title>S</title>\
             <item><guid>a</guid><pubDate>{date}</pubDate><enclosure url=\"{base}/a.mp3\" type=\"audio/mpeg\"/></item>\
             <item><guid>b</guid><pubDate>{date}</pubDate><enclosure url=\"{base}/b.mp3\" type=\"audio/mpeg\"/></item>\
             </channel></rss>"
        );
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    }

    /// Browsers get artwork only once it's stored (D86): never fetched for them.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn browsers_get_stored_artwork_only() {
        // A tiny PNG: 1×1, from bytes, so the test needs no image encoder.
        const PNG: [u8; 67] = [
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let base = serve_raw(|base| {
            let body = format!(
                "<rss version=\"2.0\" xmlns:itunes=\"http://www.itunes.com/dtds/podcast-1.0.dtd\">\
                 <channel><title>S</title><itunes:image href=\"{base}/art.png\"/>\
                 <item><guid>a</guid><enclosure url=\"{base}/a.mp3\" type=\"audio/mpeg\"/></item>\
                 </channel></rss>"
            );
            let feed = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let mut art = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                PNG.len()
            )
            .into_bytes();
            art.extend_from_slice(&PNG);
            vec![Some(feed.into_bytes()), Some(art)]
        })
        .await;
        let app = app();
        let id = app.subscribe(format!("{base}/feed")).await.unwrap();
        let episode = app.episodes(id).await.unwrap()[0].id;
        assert_eq!(app.stored_podcast_artwork(id).await.unwrap(), None);
        assert_eq!(app.stored_episode_artwork(episode).await.unwrap(), None);
        let folders = || async {
            app.browse_children(BrowseNode::Podcasts)
                .await
                .unwrap()
                .unwrap()
        };
        assert!(matches!(
            &folders().await[0],
            BrowseItem::Folder { artwork: None, .. }
        ));
        let medium = app.podcast_artwork(id, ArtworkSize::Medium).await.unwrap();
        assert!(medium.is_some());
        assert_eq!(app.stored_podcast_artwork(id).await.unwrap(), medium);
        assert_eq!(
            app.stored_episode_artwork(episode).await.unwrap(),
            medium,
            "the podcast's"
        );
        assert!(
            matches!(&folders().await[0], BrowseItem::Folder { artwork, .. } if *artwork == medium)
        );
        let episodes = app
            .browse_children(BrowseNode::Podcast { id })
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(&episodes[0], BrowseItem::Episode { artwork, .. } if *artwork == medium));
    }

    /// The in-progress page and counts (D87): what's started and not played.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn in_progress_is_listed_and_counted() {
        let base = serve_raw(|base| vec![Some(feed_bytes(base))]).await;
        let app = app();
        let id = app.subscribe(format!("{base}/feed")).await.unwrap();
        let episode = app.episodes(id).await.unwrap()[0].id;
        assert_eq!(app.in_progress_episodes(50).await.unwrap(), []);
        app.library.save_position(episode, 61_000).unwrap();
        let listed = app.in_progress_episodes(50).await.unwrap();
        assert_eq!(app.in_progress_episodes(0).await.unwrap(), [], "limited");
        assert_eq!(
            listed
                .iter()
                .map(|e| (e.id, e.podcast_title.as_str(), e.position_ms))
                .collect::<Vec<_>>(),
            [(episode, "S", 61_000)]
        );
        assert_eq!(app.podcasts().await.unwrap()[0].in_progress, 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_accent_round_trips() {
        let app = app();
        assert_eq!(app.accent().await.unwrap(), None);
        app.set_accent("orange".into()).await.unwrap();
        assert_eq!(app.accent().await.unwrap().as_deref(), Some("orange"));
    }

    /// OPML (R8): an import subscribes to what's new in it and reports the rest; an export
    /// lists every subscription.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn opml_import_and_export() {
        let base = serve_raw(|base| (0..3).map(|_| Some(feed_bytes(base))).collect()).await;
        let events = Arc::new(Recorder::default());
        let app = app_with(Arc::clone(&events));
        app.subscribe(format!("{base}/one")).await.unwrap();
        let opml = format!(
            "<opml version=\"2.0\"><body><outline text=\"x\">\
             <outline xmlUrl=\"{base}/one\"/><outline xmlUrl=\"{base}/two\"/>\
             <outline xmlUrl=\"{base}/three\"/><outline xmlUrl=\"http://127.0.0.1:1/gone\"/>\
             </outline></body></opml>"
        );
        let report = app.import_opml(opml).await.unwrap();
        assert_eq!((report.added, report.already), (2, 1));
        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.failed[0].url, "http://127.0.0.1:1/gone");
        assert_eq!(app.podcasts().await.unwrap().len(), 3);
        // Browsers are told: the subscription, then the import's podcasts.
        let changed = events.changed.lock().unwrap().clone();
        assert_eq!(changed.len(), 2);
        assert_eq!(
            (changed[0].len(), changed[1].len()),
            (1, 2),
            "the ones added"
        );
        let out = app.export_opml().await.unwrap();
        let mut urls = podist_core::opml::feeds(&out).unwrap();
        urls.sort();
        assert_eq!(
            urls,
            [
                format!("{base}/one"),
                format!("{base}/three"),
                format!("{base}/two")
            ]
        );
        assert!(matches!(
            app.import_opml("<rss/>".into()).await,
            Err(AppError::NotAFeed(_))
        ));
    }

    /// A feed in the OPML under an old URL that redirects to one already subscribed isn't
    /// counted as added.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn opml_import_counts_a_moved_feed_already_here() {
        let base = serve_raw(|base| {
            let moved = format!(
                "HTTP/1.1 301 Moved Permanently\r\nLocation: {base}/one\r\n\
                 Content-Length: 0\r\nConnection: close\r\n\r\n"
            );
            vec![
                Some(feed_bytes(base)),
                Some(moved.into_bytes()),
                Some(feed_bytes(base)),
            ]
        })
        .await;
        let app = app();
        app.subscribe(format!("{base}/one")).await.unwrap();
        let opml = format!("<opml><body><outline xmlUrl=\"{base}/old\"/></body></opml>");
        let report = app.import_opml(opml).await.unwrap();
        assert_eq!(
            (report.added, report.already, report.failed.len()),
            (0, 1, 0)
        );
        assert_eq!(app.podcasts().await.unwrap().len(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn skip_at_start_the_tail_rule_and_marking() {
        let audio = silence_wav(20);
        let base = serve_raw(move |base| {
            let mut file = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                audio.len()
            )
            .into_bytes();
            file.extend_from_slice(&audio);
            vec![Some(feed_bytes(base)), Some(file)]
        })
        .await;
        let events = Arc::new(Recorder::default());
        let app = app_with(Arc::clone(&events));
        let id = app.subscribe(format!("{base}/feed")).await.unwrap();
        let episode = app.episodes(id).await.unwrap()[0].id;
        let item = u64::try_from(episode).unwrap();
        // Skip 2 s; count the last 19 s as played (so a pause right away is within it, far
        // from the true end, which would mark it played another way).
        app.set_podcast_skip_and_tail(id, 2, 19).await.unwrap();
        let s = app.podcast_settings(id).await.unwrap();
        assert_eq!((s.skip_start_s, s.played_tail_s), (2, 19));
        app.download_now(episode).await.unwrap();
        app.load_episode(episode, None);
        app.play();
        wait_until("started past the intro, offering from start", || {
            let s = app.player_state();
            s.item_id == Some(item)
                && s.position_ms.is_some_and(|ms| ms >= 2_000)
                && s.skipped_intro_ms == Some(2_000)
        });
        // Stopped with under 19 s left of a verified download: played.
        assert_eq!(app.player_state().state, PlaybackState::Playing);
        app.pause();
        poll(
            || async { app.episodes(id).await.unwrap()[0].played },
            |&p| p,
        )
        .await;
        // Explicit marks.
        app.mark_played(episode, false).await.unwrap();
        assert!(!app.episodes(id).await.unwrap()[0].played);
        app.mark_played(episode, true).await.unwrap();
        let e = app.episodes(id).await.unwrap()[0].clone();
        assert!(e.played && e.position_ms == 0);
        // "From start" (an explicit 0) doesn't skip.
        app.load_episode(episode, Some(0));
        app.play();
        wait_until("from the very start", || {
            let s = app.player_state();
            s.item_id == Some(item)
                && s.position_ms.is_some_and(|ms| ms < 1_500)
                && s.skipped_intro_ms.is_none()
        });
        assert!(app.set_podcast_skip_and_tail(999, 0, 0).await.is_err());
    }

    /// A WAV (16-bit mono 8 kHz) of runs of tone (`true`) and silence, in seconds.
    fn speech_wav(runs: &[(bool, u32)]) -> Vec<u8> {
        let mut w = silence_wav(runs.iter().map(|r| r.1).sum());
        let mut at = 44;
        for &(tone, seconds) in runs {
            let end = at + seconds as usize * 16_000;
            if tone {
                for (i, pair) in w[at..end].as_chunks_mut::<2>().0.iter_mut().enumerate() {
                    let v: i16 = if i % 2 == 0 { 8_000 } else { -8_000 };
                    pair.copy_from_slice(&v.to_le_bytes());
                }
            }
            at = end;
        }
        w
    }

    /// Smart skip end to end (10): a downloaded episode is analysed and its silences stored;
    /// skip at start snaps to one (R15); a double tap lands on one; presses are logged.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn downloads_are_analysed_for_smart_skip_and_snap() {
        // Silences at 10–11 s and 30–31 s.
        let audio = speech_wav(&[(true, 10), (false, 1), (true, 19), (false, 1), (true, 29)]);
        let base = serve_raw(move |base| {
            let mut file = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                audio.len()
            )
            .into_bytes();
            file.extend_from_slice(&audio);
            vec![Some(feed_bytes(base)), Some(file)]
        })
        .await;
        let config = config();
        let events = Arc::new(Recorder::default());
        let app = App::build(&config, Arc::clone(&events) as _, Box::new(default_sink)).unwrap();
        app.set_jump_log(true);
        let id = app.subscribe(format!("{base}/feed")).await.unwrap();
        let episode = app.episodes(id).await.unwrap()[0].id;
        let item = u64::try_from(episode).unwrap();
        app.set_podcast_skip_and_tail(id, 9, 0).await.unwrap();
        app.set_podcast_skip(id, Some(false), true).await.unwrap();
        let s = app.podcast_settings(id).await.unwrap();
        assert_eq!((s.smart_single_tap, s.skip_start_snap), (Some(false), true));
        app.download_now(episode).await.unwrap();
        poll(
            || async { app.library.silences(episode).unwrap() },
            Option::is_some,
        )
        .await;
        assert_eq!(
            app.library.silences(episode).unwrap().unwrap(),
            [
                Silence {
                    start_ms: 10_000,
                    end_ms: 11_000
                },
                Silence {
                    start_ms: 30_000,
                    end_ms: 31_000
                }
            ]
        );
        // Skip at start (9 s) snaps to the silence ending at 11 s.
        app.load_episode(episode, None);
        app.play();
        wait_until("started at the silence", || {
            let s = app.player_state();
            s.item_id == Some(item) && s.skipped_intro_ms == Some(10_850)
        });
        app.pause();
        app.seek_to(12_000);
        wait_until("at 12 s", || app.player_state().position_ms == Some(12_000));
        app.skip_input(SkipDirection::Forward);
        app.skip_input(SkipDirection::Forward);
        wait_until("a double tap at the next silence", || {
            app.player_state().position_ms == Some(30_850)
        });
        assert_eq!(events.landed.load(std::sync::atomic::Ordering::Relaxed), 1);
        // The jump log has both presses.
        let log = std::path::Path::new(&config.data_dir).join("smart-skip-jumps.tsv");
        wait_until("logged", || {
            std::fs::read_to_string(&log).is_ok_and(|l| l.lines().count() == 2)
        });
        // Each line: the time, then the press.
        let lines: Vec<String> = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(|l| l.split_once('\t').unwrap().1.to_owned())
            .collect();
        assert_eq!(
            lines,
            [
                format!("{item}\tforward\tsingle\t12000\t42000\tfalse\t-\tfalse"),
                format!("{item}\tforward\tdouble\t12000\t30850\ttrue\t1000\tfalse"),
            ]
        );
        // Global settings round-trip; turned off, the log stays as it is.
        let mine = SkipSettings {
            back_ms: 10_000,
            smart_single_tap: true,
            ..app.skip_settings().await.unwrap()
        };
        app.set_skip_settings(mine).await.unwrap();
        assert_eq!(app.skip_settings().await.unwrap(), mine);
        app.set_jump_log(false);
        std::thread::sleep(Duration::from_millis(400));
        app.skip_input(SkipDirection::Back);
        wait_until("back the fixed step", || {
            app.player_state().position_ms == Some(20_850)
        });
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 2);
        assert!(app.set_podcast_skip(999, None, false).await.is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_next_episode_follows_without_a_gap() {
        let audio = silence_wav(40);
        let recent = days_ago(1).1;
        let base = serve_raw(move |base| {
            let feed = serial_feed(base, &recent);
            let file = |audio: &[u8]| {
                let mut f = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    audio.len()
                )
                .into_bytes();
                f.extend_from_slice(audio);
                Some(f)
            };
            vec![
                Some(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{feed}",
                        feed.len()
                    )
                    .into_bytes(),
                ),
                file(&audio),
                file(&audio),
                file(&audio),
            ]
        })
        .await;
        let events = Arc::new(Recorder::default());
        let app = app_with(Arc::clone(&events));
        let id = app.subscribe(format!("{base}/feed")).await.unwrap();
        let eps = app.episodes(id).await.unwrap();
        let (one, two, three) = (eps[0].id, eps[1].id, eps[2].id);
        assert_eq!(app.episode_titles(two).await.unwrap().title, "Two");
        assert!(app.episode_titles(999).await.is_err());
        assert!(!app.cache_missing().await.unwrap());
        check_browse(&app, id).await;
        assert_eq!(
            app.podcast_artwork(id, ArtworkSize::Small).await.unwrap(),
            None
        );
        assert_eq!(
            app.episode_artwork(one, ArtworkSize::Original)
                .await
                .unwrap(),
            None
        );
        assert!(app.podcast_artwork(999, ArtworkSize::Large).await.is_err());
        assert!(app.episode_artwork(999, ArtworkSize::Medium).await.is_err());
        app.checkpoint_db();
        let item = |e: i64| u64::try_from(e).unwrap();
        app.load_episode(one, Some(0));
        app.play();
        wait_until("episode 1 plays", || {
            let s = app.player_state();
            s.item_id == Some(item(one)) && s.position_ms.is_some_and(|ms| ms > 100)
        });
        // 25 s from its end: episode 2 is opened and queued. Then jump to the end.
        app.seek_to(15_000);
        std::thread::sleep(Duration::from_millis(500));
        app.seek_to(39_000);
        wait_until("episode 2 follows by itself", || {
            *events.advanced.lock().unwrap() == [item(two)]
        });
        wait_until("and plays", || {
            app.player_state().item_id == Some(item(two))
        });
        // Saved on the saver thread, a moment after the move (Finished(1) before Played(2)).
        poll(
            || async { app.last_played().await.unwrap().map(|l| l.episode) },
            |&e| e == Some(two),
        )
        .await;
        let eps = app.episodes(id).await.unwrap();
        assert!(eps[0].played, "episode 1 played to its end");
        assert_browsed_played(&app, id, one).await;
        // Near the end of 2, episode 3 is opened (its download starts) and queued...
        app.seek_to(15_000);
        let mut downloaded = false;
        for _ in 0..200 {
            let eps = app.episodes(id).await.unwrap();
            if eps[2].download == DownloadState::Complete {
                downloaded = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(downloaded, "episode 3 was opened");
        // ...until auto-play is turned off: checked again at once, it goes, and 2 just ends.
        app.set_podcast_auto_play(id, false).await.unwrap();
        assert!(!app.podcast_settings(id).await.unwrap().auto_play_next);
        std::thread::sleep(Duration::from_millis(500)); // checked again at once
        app.seek_to(39_000);
        wait_until("episode 2 ends", || {
            app.player_state().state == PlaybackState::Ended
        });
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(*events.advanced.lock().unwrap(), [item(two)]);
        assert_ne!(app.player_state().item_id, Some(item(three)));
    }

    #[test]
    fn a_checkpoint_empties_the_log_after_the_saves_queued() {
        let config = config();
        let app = App::build(
            &config,
            Arc::new(Recorder::default()),
            Box::new(default_sink),
        )
        .unwrap();
        let wal = std::path::Path::new(&config.data_dir).join("userdata.db-wal");
        // Opening wrote the schema into the log.
        assert!(std::fs::metadata(&wal).unwrap().len() > 0);
        app.checkpoint_db();
        wait_until("the log is empty", || {
            std::fs::metadata(&wal).unwrap().len() == 0
        });
    }

    /// The browse tree of a library with one podcast `id` ("S", 3 episodes, none heard).
    /// A serial of three episodes (Three, Two, One in the feed), dated `recent`, with their
    /// audio at `<base>/<n>.wav`.
    fn serial_feed(base: &str, recent: &str) -> String {
        format!(
            "<rss version=\"2.0\" xmlns:itunes=\"http://www.itunes.com/dtds/podcast-1.0.dtd\">\
                 <channel><title>S</title><itunes:type>serial</itunes:type>\
                 <item><guid>e3</guid><title>Three</title><itunes:episode>3</itunes:episode>\
                 <pubDate>{recent}</pubDate>\
                 <enclosure url=\"{base}/3.wav\" type=\"audio/wav\"/></item>\
                 <item><guid>e2</guid><title>Two</title><itunes:episode>2</itunes:episode>\
                 <pubDate>{recent}</pubDate>\
                 <enclosure url=\"{base}/2.wav\" type=\"audio/wav\"/></item>\
                 <item><guid>e1</guid><title>One</title><itunes:episode>1</itunes:episode>\
                 <pubDate>{recent}</pubDate>\
                 <enclosure url=\"{base}/1.wav\" type=\"audio/wav\"/></item></channel></rss>"
        )
    }

    /// The car shows `episode` of podcast `id` as played (D95).
    async fn assert_browsed_played(app: &App, id: i64, episode: i64) {
        let browsed = app
            .browse_children(BrowseNode::Podcast { id })
            .await
            .unwrap()
            .unwrap();
        assert!(browsed.iter().any(
            |b| matches!(b, BrowseItem::Episode { id: e, played: true, .. } if *e == episode)
        ));
    }

    async fn check_browse(app: &App, id: i64) {
        // (The fixture's episodes are dated yesterday: new, D66.)
        // The browse tree.
        let root = app
            .browse_children(BrowseNode::Root)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(root.len(), 3);
        let podcasts = app
            .browse_children(BrowseNode::Podcasts)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            podcasts,
            [BrowseItem::Folder {
                node: BrowseNode::Podcast { id },
                title: "S".into(),
                artwork: None,
                new_episodes: 3,
                in_progress: 0,
            }]
        );
        let episodes = app
            .browse_children(BrowseNode::Podcast { id })
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            &episodes[0],
            BrowseItem::Episode { podcast_title, position_ms: 0, played: false, .. } if podcast_title == "S"
        ));
        assert_eq!(episodes.len(), 3);
        let new = app.browse_children(BrowseNode::New).await.unwrap().unwrap();
        assert_eq!(new.len(), 3, "nothing listened to yet");
        // The library's `new` page: the same list, with what a row shows.
        let BrowseItem::Episode { id: first, .. } = &new[0] else {
            panic!("an episode: {:?}", new[0]);
        };
        assert!(app.episode_exists(*first).await.unwrap());
        assert!(!app.episode_exists(999).await.unwrap());
        let details = app.episode_details(*first).await.unwrap();
        assert_eq!(details.podcast, id);
        assert!(app.episode_details(999).await.is_err());
        let page = app.new_episodes(2).await.unwrap();
        assert_eq!(page.len(), 2, "limited");
        assert!(page.iter().all(|e| e.podcast_title == "S"));
        assert_eq!(
            app.browse_children(BrowseNode::InProgress).await.unwrap(),
            Some(vec![])
        );
        assert_eq!(
            app.browse_children(BrowseNode::Podcast { id: 999 })
                .await
                .unwrap(),
            None
        );
        // Android Auto's search (D99): the podcast, then its matching episodes.
        let found = app.browse_search("s".into()).await.unwrap();
        assert!(matches!(&found[0], BrowseItem::Folder { title, .. } if title == "S"));
        let two = app.browse_search("two".into()).await.unwrap();
        assert_eq!(two.len(), 1);
        assert!(
            matches!(&two[0], BrowseItem::Episode { title, podcast_title, .. } if title == "Two" && podcast_title == "S")
        );
        assert_eq!(
            app.browse_search("nothing like it".into()).await.unwrap(),
            []
        );
    }

    #[test]
    fn artwork_sizes_map_to_core() {
        use podist_core::artwork::Size;
        assert_eq!(Size::from(ArtworkSize::Original), Size::Original);
        assert_eq!(Size::from(ArtworkSize::Large), Size::Large);
        assert_eq!(Size::from(ArtworkSize::Medium), Size::Medium);
        assert_eq!(Size::from(ArtworkSize::Small), Size::Small);
    }

    /// Smart skip in the player (10): a press acts at once, a second re-aims it to a silence
    /// (D76), a third is ignored; landings tick, presses are reported, and new settings
    /// apply to the item playing.
    #[test]
    fn skip_presses_count_into_taps_and_land_on_silences() {
        use SkipDirection::{Back, Forward};
        let events = Arc::new(Recorder::default());
        let jumps = Arc::new(std::sync::Mutex::new(Vec::new()));
        let smart_single = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let p = smart_player(&events, &jumps, &smart_single);
        let at = |ms| {
            let p = &p;
            move || p.state().position_ms == Some(ms)
        };
        // Heard, then paused at 60 s, so positions hold still.
        p.play();
        wait_until("playing", || p.state().state == PlaybackState::Playing);
        p.pause();
        p.seek_to(60_000);
        wait_until("at 60 s", at(60_000));
        // One press: the fixed step, at once.
        p.skip_input(Forward);
        wait_until("+30 s", at(90_000));
        // A second right after: a double tap from where the first started, to the silence.
        p.skip_input(Forward);
        wait_until("the silence", at(100_850));
        // A third is part of the same run.
        p.skip_input(Forward);
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(p.state().position_ms, Some(100_850));
        assert_eq!(events.landed.load(std::sync::atomic::Ordering::Relaxed), 1);
        // Back soon after the jump: a fixed step, logged as a likely over-skip.
        p.skip_input(Back);
        wait_until("-15 s", at(85_850));
        // Only that one: a second back press isn't.
        std::thread::sleep(Duration::from_millis(400));
        p.skip_input(Back);
        wait_until("-15 s again", at(70_850));
        // The buttons know: a fixed step shows its number (D98).
        assert_eq!(p.state().smart_single_tap, Some(false));
        // Smart single tap turned on: the item playing reads its settings again.
        smart_single.store(true, std::sync::atomic::Ordering::Relaxed);
        p.skip_settings_changed();
        std::thread::sleep(Duration::from_millis(400));
        wait_until("the state says so", || {
            p.state().smart_single_tap == Some(true)
        });
        p.skip_input(Forward);
        wait_until("a single tap to the silence", at(100_850));
        assert_eq!(events.landed.load(std::sync::atomic::Ordering::Relaxed), 2);
        let jump = |direction, double, from_ms, to_ms, smart, silence_ms, likely_over_skip| Jump {
            item: 1,
            direction,
            double,
            from_ms,
            to_ms,
            smart,
            silence_ms,
            likely_over_skip,
        };
        assert_eq!(
            *jumps.lock().unwrap(),
            [
                jump(Forward, false, 60_000, 90_000, false, None, false),
                jump(Forward, true, 60_000, 100_850, true, Some(1_000), false),
                jump(Back, false, 100_850, 85_850, false, None, true),
                jump(Back, false, 85_850, 70_850, false, None, false),
                jump(Forward, false, 70_850, 100_850, true, Some(1_000), false),
            ]
        );
    }

    /// A player with item 1 (300 s, a silence at 100–101 s) loaded at 60 s; its jumps are
    /// collected in `jumps`, and its smart single tap setting is `smart_single`.
    fn smart_player(
        events: &Arc<Recorder>,
        jumps: &Arc<std::sync::Mutex<Vec<Jump>>>,
        smart_single: &Arc<std::sync::atomic::AtomicBool>,
    ) -> Player {
        let log = Arc::clone(jumps);
        let next = player::NextProvider {
            which: Arc::new(|_| None),
            open: Arc::new(|_, _, _| Err("none".into())),
        };
        let p = Player::start(
            Box::new(default_sink),
            Arc::clone(events) as Arc<dyn AppEvents>,
            Box::new(move |r| {
                if let Report::Jump(j) = r {
                    log.lock().unwrap().push(j);
                }
            }),
            next,
        )
        .unwrap();
        let setting = Arc::clone(smart_single);
        p.set_smart_skip(player::SmartSkip {
            silences: Arc::new(|item| {
                (item == 1).then(|| {
                    Arc::from(
                        &[Silence {
                            start_ms: 100_000,
                            end_ms: 101_000,
                        }][..],
                    )
                })
            }),
            settings: Arc::new(move |_| {
                Some(skip::SkipSettings {
                    smart_single: setting.load(std::sync::atomic::Ordering::Relaxed),
                    ..skip::SkipSettings::default()
                })
            }),
        });
        p.load_with(
            1,
            Some(60_000),
            Cancel::default(),
            true,
            Box::new(|| {
                wav_opened(300).map(|o| Opened {
                    skip: Some(skip::SkipSettings::default()),
                    ..o
                })
            }),
        );
        p
    }

    fn wav_opened(seconds: u32) -> Result<Opened, String> {
        let decoder = SymphoniaDecoder::open(Box::new(std::io::Cursor::new(silence_wav(seconds))))
            .map_err(|e| e.to_string())?;
        Ok(Opened {
            decoder: Box::new(decoder),
            speed: None,
            start_ms: None,
            skipped_intro: false,
            skip: None,
        })
    }

    /// A player whose item 1 is followed by item 2, which opens only when `gate` says (and
    /// fails with the message it sends instead, if any). Item 1 (1 s) is playing.
    fn player_with_gate(
        events: &Arc<Recorder>,
    ) -> (Player, std::sync::mpsc::Sender<Result<(), String>>) {
        let (release, gate) = std::sync::mpsc::channel::<Result<(), String>>();
        let gate = std::sync::Mutex::new(gate);
        let next = player::NextProvider {
            which: Arc::new(|item| (item == 1).then_some(2)),
            open: Arc::new(move |_, _, _| {
                gate.lock().unwrap().recv().unwrap()?;
                wav_opened(2)
            }),
        };
        let events: Arc<dyn AppEvents> = Arc::clone(events) as _;
        let p = Player::start(Box::new(default_sink), events, Box::new(|_| {}), next).unwrap();
        p.load_with(
            1,
            Some(0),
            Cancel::default(),
            true,
            Box::new(|| wav_opened(1)),
        );
        p.play();
        wait_until("item 1 plays", || p.state().state == PlaybackState::Playing);
        (p, release)
    }

    #[test]
    fn a_next_item_opening_late_waits_at_the_end() {
        let events = Arc::new(Recorder::default());
        let (p, release) = player_with_gate(&events);
        // Item 1 ends while 2 still opens: buffering at the boundary, not ended (02).
        wait_until("waiting at the end", || {
            let s = p.state();
            s.state == PlaybackState::Buffering && s.position_ms.is_some_and(|ms| ms > 900)
        });
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(p.state().state, PlaybackState::Buffering);
        release.send(Ok(())).unwrap();
        wait_until("item 2 follows", || *events.advanced.lock().unwrap() == [2]);
        wait_until("and plays", || {
            let s = p.state();
            s.item_id == Some(2) && s.state == PlaybackState::Playing
        });
        assert_eq!(p.library_item(), Some(2));
    }

    #[test]
    fn a_pause_or_a_failure_at_the_end_stops_there() {
        // Paused while waiting: what follows doesn't start by itself.
        let events = Arc::new(Recorder::default());
        let (p, release) = player_with_gate(&events);
        wait_until("waiting", || {
            p.state().state == PlaybackState::Buffering && p.state().position_ms > Some(900)
        });
        p.pause();
        wait_until("ended", || p.state().state == PlaybackState::Ended);
        release.send(Ok(())).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        assert!(events.advanced.lock().unwrap().is_empty());
        assert_eq!(p.library_item(), Some(1));
        // It can't be opened: the item just ends, and says why.
        let events = Arc::new(Recorder::default());
        let (p, release) = player_with_gate(&events);
        wait_until("waiting", || {
            p.state().state == PlaybackState::Buffering && p.state().position_ms > Some(900)
        });
        release.send(Err("offline".into())).unwrap();
        wait_until("ended", || p.state().state == PlaybackState::Ended);
        assert_eq!(
            *events.errors.lock().unwrap(),
            [(Some(1), "offline".to_owned())]
        );
        assert!(events.advanced.lock().unwrap().is_empty());
    }

    /// A decoder that hides its duration, or fails partway (after `fail_after` chunks).
    struct Odd {
        inner: Box<dyn Decoder>,
        duration: bool,
        fail_after: Option<usize>,
        /// Fails reading the source (a network error), not on damaged audio.
        read: bool,
    }

    impl Decoder for Odd {
        fn format(&self) -> audio_engine::decode::Format {
            self.inner.format()
        }
        fn duration_ms(&self) -> Option<u64> {
            self.inner.duration_ms().filter(|_| self.duration)
        }
        fn next_chunk(
            &mut self,
            out: &mut Vec<f32>,
        ) -> Result<bool, audio_engine::decode::DecodeError> {
            if let Some(n) = self.fail_after.as_mut() {
                if *n == 0 {
                    return Err(if self.read {
                        std::io::Error::other("connection reset").into()
                    } else {
                        audio_engine::decode::DecodeError::Damaged("broken".into())
                    });
                }
                *n -= 1;
            }
            self.inner.next_chunk(out)
        }
        fn seek(&mut self, ms: u64) -> Result<u64, audio_engine::decode::DecodeError> {
            self.inner.seek(ms)
        }
    }

    fn odd_opened(
        seconds: u32,
        duration: bool,
        fail_after: Option<usize>,
    ) -> Result<Opened, String> {
        let mut opened = wav_opened(seconds)?;
        opened.decoder = Box::new(Odd {
            inner: opened.decoder,
            duration,
            fail_after,
            read: false,
        });
        Ok(opened)
    }

    /// A player whose item 1 (an episode, 5 s) fails reading its source after a few
    /// chunks; reopening it answers with `reopen` and records where it was asked to start.
    fn player_failing_once(
        events: &Arc<Recorder>,
        reopen: fn(u32) -> Result<Opened, String>,
    ) -> (Player, Arc<std::sync::Mutex<Vec<Option<u64>>>>) {
        player_failing_once_reporting(events, reopen, Box::new(|_| {}))
    }

    fn player_failing_once_reporting(
        events: &Arc<Recorder>,
        reopen: fn(u32) -> Result<Opened, String>,
        report: player::ReportListener,
    ) -> (Player, Arc<std::sync::Mutex<Vec<Option<u64>>>>) {
        let starts = Arc::new(std::sync::Mutex::new(Vec::new()));
        let asked = Arc::clone(&starts);
        let next = player::NextProvider {
            which: Arc::new(|_| None),
            open: Arc::new(move |_, start, _| {
                asked.lock().unwrap().push(start);
                reopen(5)
            }),
        };
        let recorder: Arc<dyn AppEvents> = Arc::clone(events) as _;
        let p = Player::start(Box::new(default_sink), recorder, report, next).unwrap();
        let first: Opener = Box::new(|| {
            let mut opened = wav_opened(5)?;
            opened.decoder = Box::new(Odd {
                inner: opened.decoder,
                duration: true,
                fail_after: Some(20),
                read: true,
            });
            Ok(opened)
        });
        p.load_with(1, Some(0), Cancel::default(), true, first);
        p.play();
        (p, starts)
    }

    #[test]
    fn a_read_failure_reopens_the_episode_where_it_was() {
        let events = Arc::new(Recorder::default());
        let (p, starts) = player_failing_once(&events, wav_opened);
        wait_until("reopened", || !starts.lock().unwrap().is_empty());
        wait_until("playing again", || {
            let s = p.state();
            s.state == PlaybackState::Playing && s.item_id == Some(1)
        });
        let start = starts.lock().unwrap()[0].unwrap();
        assert!(start > 0, "where it was heard, not the start: {start}");
        assert!(events.errors.lock().unwrap().is_empty());
        assert!(
            events.advanced.lock().unwrap().is_empty(),
            "the same episode"
        );
    }

    #[test]
    fn a_read_failure_that_persists_ends_with_the_error() {
        let events = Arc::new(Recorder::default());
        let (p, starts) = player_failing_once(&events, |_| Err("offline".into()));
        wait_until("given up", || !events.errors.lock().unwrap().is_empty());
        assert_eq!(starts.lock().unwrap().len(), 3, "three attempts");
        let errors = events.errors.lock().unwrap().clone();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].0, Some(1));
        assert!(errors[0].1.contains("connection reset"), "{errors:?}");
        assert_ne!(p.state().state, PlaybackState::Playing);
    }

    #[test]
    fn a_seek_while_reopening_moves_where_it_reopens_and_is_saved() {
        let events = Arc::new(Recorder::default());
        let saved = Arc::new(std::sync::Mutex::new(Vec::new()));
        let saving = Arc::clone(&saved);
        let (p, starts) = player_failing_once_reporting(
            &events,
            |_| Err("offline".into()),
            Box::new(move |r| {
                if let Report::Position { ms, .. } = r {
                    saving.lock().unwrap().push(ms);
                }
            }),
        );
        wait_until("it failed", || {
            let s = p.state();
            s.state == PlaybackState::Buffering && s.position_ms > Some(500)
        });
        p.seek_to(4_000);
        wait_until("reopened there", || {
            starts.lock().unwrap().contains(&Some(4_000))
        });
        assert_eq!(p.state().position_ms, Some(4_000));
        assert!(
            saved.lock().unwrap().contains(&4_000),
            "{:?}",
            saved.lock().unwrap()
        );
        // A skip moves it on from there; a speed applies as usual.
        p.skip_input(SkipDirection::Back);
        wait_until("reopened after the skip", || {
            starts.lock().unwrap().contains(&Some(0)) // 4 s back 15 s: the start
        });
        p.set_speed(1.5);
        wait_until("speed", || (p.state().speed - 1.5).abs() < 0.01);
    }

    #[test]
    fn a_pause_holds_a_reopen_and_play_tries_at_once() {
        let events = Arc::new(Recorder::default());
        let (p, starts) = player_failing_once(&events, wav_opened);
        // Buffering past the start: the failure, not the startup.
        wait_until("it failed", || {
            let s = p.state();
            s.state == PlaybackState::Buffering && s.position_ms > Some(500)
        });
        p.pause();
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(p.state().state, PlaybackState::Paused);
        assert_eq!(p.state().item_id, Some(1));
        assert!(starts.lock().unwrap().is_empty(), "no reopen while paused");
        p.play();
        wait_until("playing again", || {
            p.state().state == PlaybackState::Playing
        });
        assert_eq!(starts.lock().unwrap().len(), 1);
    }

    fn player_with(events: &Arc<Recorder>, first: Opener) -> Player {
        let next = player::NextProvider {
            which: Arc::new(|item| (item == 1).then_some(2)),
            open: Arc::new(|_, _, _| wav_opened(2)),
        };
        let events: Arc<dyn AppEvents> = Arc::clone(events) as _;
        let p = Player::start(Box::new(default_sink), events, Box::new(|_| {}), next).unwrap();
        p.load_with(1, Some(0), Cancel::default(), true, first);
        p.play();
        p
    }

    #[test]
    fn auto_play_off_late_stops_after_the_item_even_once_the_next_decodes() {
        let events = Arc::new(Recorder::default());
        let wanted = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let still = Arc::clone(&wanted);
        let next = player::NextProvider {
            which: Arc::new(move |item| {
                (item == 1 && still.load(std::sync::atomic::Ordering::SeqCst)).then_some(2)
            }),
            open: Arc::new(|_, _, _| wav_opened(8)),
        };
        let recorder: Arc<dyn AppEvents> = Arc::clone(&events) as _;
        let p = Player::start(Box::new(default_sink), recorder, Box::new(|_| {}), next).unwrap();
        p.load_with(
            1,
            Some(0),
            Cancel::default(),
            true,
            Box::new(|| wav_opened(8)),
        );
        p.play();
        // Item 2 is queued at once (8 s is under 30 s); the engine's ring runs 4 s ahead, so
        // by 4 s it's decoding. Turned off then, the 5 s check finds it with 3 s to go.
        wait_until("item 1 at 4 s", || {
            p.state().position_ms.is_some_and(|ms| ms > 4_000)
        });
        wanted.store(false, std::sync::atomic::Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(4_500));
        wait_until("item 1 ends", || p.state().state == PlaybackState::Ended);
        assert_eq!(p.state().item_id, Some(1));
        assert!(
            events.advanced.lock().unwrap().is_empty(),
            "item 2 never played"
        );
        assert_eq!(p.library_item(), Some(1));
    }

    #[test]
    fn a_replaced_next_item_plays_instead() {
        let events = Arc::new(Recorder::default());
        let next_is = Arc::new(std::sync::Mutex::new(2_u64));
        let which = Arc::clone(&next_is);
        let next = player::NextProvider {
            which: Arc::new(move |item| (item == 1).then(|| *which.lock().unwrap())),
            open: Arc::new(|_, _, _| wav_opened(2)),
        };
        let recorder: Arc<dyn AppEvents> = Arc::clone(&events) as _;
        let p = Player::start(Box::new(default_sink), recorder, Box::new(|_| {}), next).unwrap();
        p.load_with(
            1,
            Some(0),
            Cancel::default(),
            true,
            Box::new(|| wav_opened(6)),
        );
        p.play();
        // Item 2 is queued (and decoding by 2 s); then item 3 is wanted instead.
        wait_until("item 1 at 3 s", || {
            p.state().position_ms.is_some_and(|ms| ms > 3_000)
        });
        *next_is.lock().unwrap() = 3;
        p.recheck_next();
        std::thread::sleep(Duration::from_millis(3_500));
        wait_until("item 3 follows", || *events.advanced.lock().unwrap() == [3]);
        assert_eq!(p.library_item(), Some(3));
    }

    #[test]
    fn auto_play_off_and_on_again_near_the_end_plays_the_next_once() {
        let events = Arc::new(Recorder::default());
        let wanted = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let still = Arc::clone(&wanted);
        let next = player::NextProvider {
            which: Arc::new(move |item| {
                (item == 1 && still.load(std::sync::atomic::Ordering::SeqCst)).then_some(2)
            }),
            open: Arc::new(|_, _, _| wav_opened(2)),
        };
        let recorder: Arc<dyn AppEvents> = Arc::clone(&events) as _;
        let p = Player::start(Box::new(default_sink), recorder, Box::new(|_| {}), next).unwrap();
        p.load_with(
            1,
            Some(0),
            Cancel::default(),
            true,
            Box::new(|| wav_opened(5)),
        );
        p.play();
        wait_until("item 1 at 2 s", || {
            p.state().position_ms.is_some_and(|ms| ms > 2_000)
        });
        // Off (item 2 is already decoding), then on again: one new instance of 2 follows.
        let set = |on: bool| {
            wanted.store(on, std::sync::atomic::Ordering::SeqCst);
            p.recheck_next();
            std::thread::sleep(Duration::from_millis(300));
        };
        set(false);
        set(true);
        wait_until("item 2 follows", || *events.advanced.lock().unwrap() == [2]);
        wait_until("and ends", || p.state().state == PlaybackState::Ended);
        assert_eq!(*events.advanced.lock().unwrap(), [2], "once");
        assert_eq!(p.state().item_id, Some(2));
        assert!(events.errors.lock().unwrap().is_empty());
    }

    #[test]
    fn a_load_that_fails_to_open_leaves_nothing_to_follow() {
        let events = Arc::new(Recorder::default());
        let p = player_with(&events, Box::new(|| wav_opened(2)));
        // Item 2 is queued behind item 1 at once; then a load fails.
        std::thread::sleep(Duration::from_millis(500));
        p.load_with(
            9,
            Some(0),
            Cancel::default(),
            true,
            Box::new(|| Err("offline".into())),
        );
        wait_until("the load fails", || {
            !events.errors.lock().unwrap().is_empty()
        });
        p.play();
        // Item 1 plays out (1.5 s left) and playback ends there: item 2 (2 s) never plays.
        std::thread::sleep(Duration::from_millis(2_500));
        assert_eq!(p.state().state, PlaybackState::Ended);
    }

    /// A decoder that stalls after `chunks` chunks, like a stream short of data, until its
    /// source is cancelled.
    struct Stall {
        inner: Box<dyn Decoder>,
        chunks: usize,
        cancel: Cancel,
    }

    impl Decoder for Stall {
        fn format(&self) -> audio_engine::decode::Format {
            self.inner.format()
        }
        fn duration_ms(&self) -> Option<u64> {
            self.inner.duration_ms()
        }
        fn next_chunk(
            &mut self,
            out: &mut Vec<f32>,
        ) -> Result<bool, audio_engine::decode::DecodeError> {
            if self.chunks == 0 {
                while !self.cancel.is_cancelled() {
                    std::thread::sleep(Duration::from_millis(5));
                }
                return Err(std::io::Error::other("cancelled").into());
            }
            self.chunks -= 1;
            self.inner.next_chunk(out)
        }
        fn seek(&mut self, ms: u64) -> Result<u64, audio_engine::decode::DecodeError> {
            self.inner.seek(ms)
        }
    }

    #[test]
    fn leaving_a_stalled_stream_reports_no_error() {
        let events = Arc::new(Recorder::default());
        // The source's cancel is its entry's: a load cancels it.
        let cancel = Cancel::default();
        let stalled = cancel.clone();
        let next = player::NextProvider {
            which: Arc::new(|_| None),
            open: Arc::new(|_, _, _| wav_opened(2)),
        };
        let recorder: Arc<dyn AppEvents> = Arc::clone(&events) as _;
        let p = Player::start(Box::new(default_sink), recorder, Box::new(|_| {}), next).unwrap();
        p.load_with(
            1,
            Some(0),
            cancel,
            true,
            Box::new(move || {
                let mut opened = wav_opened(10)?;
                opened.decoder = Box::new(Stall {
                    inner: opened.decoder,
                    chunks: 3,
                    cancel: stalled,
                });
                Ok(opened)
            }),
        );
        p.play();
        wait_until("it stalls", || p.state().state == PlaybackState::Buffering);
        std::thread::sleep(Duration::from_millis(300));
        // The other one opens slowly: the stalled one's failure arrives meanwhile.
        p.load_with(
            3,
            Some(0),
            Cancel::default(),
            true,
            Box::new(|| {
                std::thread::sleep(Duration::from_millis(500));
                wav_opened(2)
            }),
        );
        wait_until("the other one plays", || {
            let s = p.state();
            s.item_id == Some(3) && s.state == PlaybackState::Playing
        });
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(*events.errors.lock().unwrap(), []);
    }

    #[test]
    fn an_item_of_unknown_duration_is_followed_at_its_end() {
        let events = Arc::new(Recorder::default());
        let p = player_with(&events, Box::new(|| odd_opened(1, false, None)));
        wait_until("item 2 follows", || *events.advanced.lock().unwrap() == [2]);
        wait_until("and plays", || {
            let s = p.state();
            s.item_id == Some(2) && s.state == PlaybackState::Playing
        });
    }

    #[test]
    fn nothing_follows_an_item_that_failed() {
        let events = Arc::new(Recorder::default());
        // Item 2 is queued at once (1 s is under 30 s from the end); 1 fails partway.
        let p = player_with(&events, Box::new(|| odd_opened(1, true, Some(3))));
        wait_until("item 1 fails", || !events.errors.lock().unwrap().is_empty());
        std::thread::sleep(Duration::from_millis(1_500));
        assert!(events.advanced.lock().unwrap().is_empty());
        assert_ne!(p.state().item_id, Some(2));
        assert_eq!(events.errors.lock().unwrap()[0].0, Some(1));
    }

    /// Polls `read` until `done` holds (5 s at most) and returns the value.
    async fn poll<T, F: std::future::Future<Output = T>>(
        read: impl Fn() -> F,
        done: impl Fn(&T) -> bool,
    ) -> T {
        for _ in 0..500 {
            let v = read().await;
            if done(&v) {
                return v;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("never");
    }

    #[tokio::test]
    async fn library_errors_map_to_app_errors() {
        let url = serve_bodies(vec!["<html>hello</html>"]).await;
        let app = app();
        let err = app.subscribe(url).await.unwrap_err();
        assert!(
            matches!(&err, AppError::NotAFeed(m) if m.starts_with("not a podcast feed")),
            "{err:?}"
        );
        let err = app
            .subscribe("http://127.0.0.1:0/".into())
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Network(_)), "{err:?}");
        assert!(matches!(
            AppError::from(LibraryError::NotFound),
            AppError::Internal(_)
        ));
        let bad = AppConfig {
            data_dir: "/nonexistent/podist".into(),
            ..config()
        };
        let err =
            App::build(&bad, Arc::new(Recorder::default()), Box::new(default_sink)).unwrap_err();
        assert!(
            matches!(&err, AppError::Internal(m) if m.contains("database")),
            "{err:?}"
        );
    }

    #[tokio::test]
    async fn work_runs_on_the_core_runtime() {
        let name = app()
            .run(async { Ok(std::thread::current().name().map(str::to_owned)) })
            .await
            .unwrap();
        assert_eq!(name.as_deref(), Some("podist-core"));
    }

    #[tokio::test]
    async fn cancelling_the_call_aborts_the_work() {
        let app = app();
        let (alive, gone) = tokio::sync::oneshot::channel::<()>();
        let call = app.run(async move {
            let _alive = alive; // dropped only if the task is aborted
            std::future::pending::<Result<(), AppError>>().await
        });
        // Kotlin cancelling = the call future being dropped before it completes.
        assert!(
            tokio::time::timeout(Duration::from_millis(50), call)
                .await
                .is_err()
        );
        let aborted = tokio::time::timeout(Duration::from_secs(5), gone).await;
        assert!(
            matches!(aborted, Ok(Err(_))),
            "task still running: {aborted:?}"
        );
    }

    #[tokio::test]
    async fn panicking_work_is_an_internal_error() {
        let err = app()
            .run::<(), _>(async { panic!("boom") })
            .await
            .unwrap_err();
        assert!(
            matches!(&err, AppError::Internal(m) if m.starts_with("task failed: ")),
            "{err}"
        );
        assert!(err.to_string().starts_with("internal error: "), "{err}");
    }

    #[tokio::test]
    async fn network_failure_maps_to_app_error() {
        // Nothing can ever accept on port 0.
        let err = app()
            .http_status("http://127.0.0.1:0/".into())
            .await
            .unwrap_err();
        assert!(
            matches!(&err, AppError::Network(m) if m.starts_with("network error: ")),
            "{err:?}"
        );
        // Flat error: Kotlin's exception message is exactly this Display text.
        assert!(err.to_string().starts_with("network error: "), "{err}");
    }
}
