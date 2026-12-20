// SPDX-License-Identifier: GPL-3.0-or-later
//! Smart download and cleanup on the library (04, R11, R12): gathers the plan's inputs from
//! the database and carries out what `plan` decides.

use std::path::PathBuf;

use rusqlite::{OptionalExtension, params};

use std::sync::{Arc, PoisonError};

use super::{DownloadState, EpisodeInfo, Library, LibraryError, in_order, now};
use crate::plan::{self, Delete, Episode, Inputs, Podcast, Skip, Want};

/// Settings for automatic downloads (04).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DownloadSettings {
    /// The total size downloads may take.
    pub cap_bytes: u64,
    /// Automatic downloads may use mobile data (only the next episode, 04; on by default,
    /// D58).
    pub mobile_allowed: bool,
    /// How many unplayed episodes a podcast subscribed from now on keeps downloaded (D84).
    pub keep_default: u32,
}

impl Default for DownloadSettings {
    fn default() -> Self {
        Self {
            cap_bytes: plan::DEFAULT_CAP_BYTES,
            mobile_allowed: true,
            keep_default: 2,
        }
    }
}

/// What a download plan did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlanReport {
    pub downloaded: Vec<(i64, Want)>,
    pub failed: Vec<(i64, Want, String)>,
    pub skipped: Vec<(i64, Want, Skip)>,
    /// Planned downloads left for a later run (past `max`).
    pub remaining: usize,
}

/// The download status (D91): what's downloaded and why, what the plan would download now,
/// and what's wanted but waiting, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadStatus {
    pub held: Vec<(i64, plan::Held)>,
    /// What the downloads take now, played ones included.
    pub used_bytes: u64,
    pub cap_bytes: u64,
    pub plan: plan::Plan,
}

const CAP_KEY: &str = "download_cap_bytes";
const MOBILE_KEY: &str = "download_on_mobile";
const KEEP_KEY: &str = "keep_downloaded_default";

impl Library {
    /// The settings for automatic downloads; the defaults (2 GB, mobile data, keep 2) until
    /// set.
    ///
    /// # Errors
    /// If the database fails.
    pub fn download_settings(&self) -> Result<DownloadSettings, LibraryError> {
        let get = |key: &str| -> Result<Option<String>, LibraryError> {
            Ok(self.with_db(|db| {
                db.conn()
                    .query_row("SELECT value FROM setting WHERE key = ?1", [key], |r| {
                        r.get(0)
                    })
                    .optional()
            })?)
        };
        let defaults = DownloadSettings::default();
        Ok(DownloadSettings {
            cap_bytes: get(CAP_KEY)?
                .and_then(|v| v.parse().ok())
                .unwrap_or(defaults.cap_bytes),
            mobile_allowed: get(MOBILE_KEY)?.map_or(defaults.mobile_allowed, |v| v == "1"),
            keep_default: get(KEEP_KEY)?
                .and_then(|v| v.parse().ok())
                .unwrap_or(defaults.keep_default),
        })
    }

    /// Stores the settings for automatic downloads.
    ///
    /// # Errors
    /// If the database fails.
    pub fn set_download_settings(&self, settings: DownloadSettings) -> Result<(), LibraryError> {
        self.with_db(|db| {
            // All or none: a failure part way must not leave some changed.
            let tx = db.conn().unchecked_transaction()?;
            let set = "INSERT INTO setting (key, value) VALUES (?1, ?2)
                       ON CONFLICT (key) DO UPDATE SET value = excluded.value";
            tx.execute(set, params![CAP_KEY, settings.cap_bytes.to_string()])?;
            tx.execute(
                set,
                params![MOBILE_KEY, if settings.mobile_allowed { "1" } else { "0" }],
            )?;
            // New podcasts keep at least one, like each podcast's own.
            tx.execute(
                set,
                params![KEEP_KEY, settings.keep_default.max(1).to_string()],
            )?;
            tx.commit()
        })?;
        Ok(())
    }

    /// Everything the plan and the cleanup look at, from the database: every podcast with
    /// its episodes in its order, the episode played last and the one that would follow it.
    ///
    /// # Errors
    /// If the database fails.
    pub fn plan_inputs(&self, free_bytes: u64, metered: bool) -> Result<Inputs, LibraryError> {
        let settings = self.download_settings()?;
        let subscriptions: Vec<(i64, i64, bool, u32)> = self.with_db(|db| {
            let conn = db.conn();
            let mut stmt = conn
                .prepare("SELECT id, added_at, auto_download, keep_downloaded FROM subscription")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            rows.collect::<Result<Vec<_>, _>>()
        })?;
        let mut podcasts = Vec::new();
        for (id, subscribed_at, auto_download, keep_downloaded) in subscriptions {
            let order = self.episode_order(id)?;
            podcasts.push(Podcast {
                id,
                subscribed_at,
                auto_download,
                keep_downloaded,
                order,
                episodes: self.plan_episodes(id, order)?,
            });
        }
        let current = self.last_played()?.map(|l| l.episode);
        let next = match current {
            Some(c) => self.next_episode(c)?,
            None => None,
        };
        Ok(Inputs {
            now: now(),
            podcasts,
            current,
            next,
            cap_bytes: settings.cap_bytes,
            free_bytes,
            metered,
            mobile_allowed: settings.mobile_allowed,
        })
    }

    /// A podcast's episodes as the plan sees them, in its order.
    fn plan_episodes(
        &self,
        podcast: i64,
        order: crate::policy::EpisodeOrder,
    ) -> Result<Vec<Episode>, LibraryError> {
        let rows: Vec<(Episode, EpisodeInfo)> = self.with_db(|db| {
            let conn = db.conn();
            let mut stmt = conn.prepare(
                "SELECT e.id, e.published_at, e.season, e.number, coalesce(s.played, 0),
                        s.played_at, coalesce(s.position_ms, 0), s.last_listened_at,
                        coalesce(s.kept, 0), e.download_state, e.downloaded_at,
                        CASE WHEN e.download_state = 'complete' THEN e.file_bytes
                             ELSE e.enclosure_length END,
                        coalesce(s.declined, 0)
                 FROM cache.episode e
                 LEFT JOIN episode_state s
                   ON s.subscription_id = e.subscription_id AND s.guid = e.guid
                 WHERE e.subscription_id = ?1",
            )?;
            let rows = stmt.query_map([podcast], |r| {
                let state = DownloadState::from_stored(&r.get::<_, String>(9)?);
                let complete = state == DownloadState::Complete;
                // For a failed download, `downloaded_at` holds when it failed.
                let at: Option<i64> = r.get(10)?;
                let episode = Episode {
                    id: r.get(0)?,
                    published_at: r.get(1)?,
                    played: r.get(4)?,
                    played_at: r.get(5)?,
                    position_ms: u64::try_from(r.get::<_, i64>(6)?).unwrap_or(0),
                    last_listened_at: r.get(7)?,
                    kept: r.get(8)?,
                    // A complete download without a time (from before it was recorded)
                    // counts as downloaded long ago.
                    downloaded_at: complete.then(|| at.unwrap_or(0)),
                    failed_at: at.filter(|_| state == DownloadState::Failed),
                    // Its file stays for a resume; without a time (from before one was
                    // recorded), written long ago.
                    unfinished_at: matches!(state, DownloadState::Partial | DownloadState::Failed)
                        .then(|| at.unwrap_or(0)),
                    bytes: r
                        .get::<_, Option<i64>>(11)?
                        .and_then(|n| u64::try_from(n).ok()),
                    declined: r.get(12)?,
                };
                let info = EpisodeInfo {
                    id: episode.id,
                    season: r.get(2)?,
                    number: r.get(3)?,
                    published_at: episode.published_at,
                    played: episode.played,
                };
                Ok((episode, info))
            })?;
            rows.collect::<Result<Vec<_>, _>>()
        })?;
        let infos: Vec<EpisodeInfo> = rows.iter().map(|(_, i)| i.clone()).collect();
        let mut by_id: std::collections::HashMap<i64, Episode> =
            rows.into_iter().map(|(e, _)| (e.id, e)).collect();
        Ok(in_order(&infos, order)
            .into_iter()
            .filter_map(|i| by_id.remove(&i.id))
            .collect())
    }

    /// Deletes what the cleanup policy says (04): each file goes and its episode is no
    /// longer downloaded; listening state stays. `holding`: episodes in use (the player's),
    /// never deleted. Returns what was deleted, and why.
    ///
    /// # Errors
    /// If the database fails.
    pub fn run_cleanup(&self, holding: &[i64]) -> Result<Vec<(i64, Delete)>, LibraryError> {
        // The cleanup looks at the cap, not at free space.
        let inputs = self.plan_inputs(u64::MAX, false)?;
        self.delete_downloads(plan::cleanup(&inputs, 0, holding))
    }

    /// Deletes downloads the user picked (D71), except any the caller holds (the player's):
    /// each is marked declined first, so automatic downloads leave it alone, then its file
    /// goes. Returns the ones deleted (one being written stays, and isn't).
    ///
    /// # Errors
    /// If the database fails.
    pub fn delete_by_user(
        &self,
        episodes: &[i64],
        holding: &[i64],
    ) -> Result<Vec<i64>, LibraryError> {
        let picked: Vec<i64> = episodes
            .iter()
            .copied()
            .filter(|e| !holding.contains(e))
            .collect();
        // Declined first, so a download run in between can't fetch it again...
        for &episode in &picked {
            self.set_declined(episode, true)?;
        }
        let deleted: Vec<i64> = self
            .delete_downloads(picked.iter().map(|&e| (e, Delete::Asked)).collect())?
            .into_iter()
            .map(|(e, _)| e)
            .collect();
        // ...and undone for any that stayed (being written, or the file wouldn't go).
        for &episode in picked.iter().filter(|e| !deleted.contains(e)) {
            self.set_declined(episode, false)?;
        }
        Ok(deleted)
    }

    /// Marks an episode declined or not (D71): a download the user asks for clears it.
    ///
    /// # Errors
    /// If the database fails.
    pub fn set_declined(&self, episode: i64, declined: bool) -> Result<(), LibraryError> {
        let at = now();
        self.with_db(|db| {
            db.conn().execute(
                "INSERT INTO episode_state (subscription_id, guid, declined, state_updated_at)
                 SELECT subscription_id, guid, ?2, ?3 FROM cache.episode WHERE id = ?1
                 ON CONFLICT (subscription_id, guid) DO UPDATE SET
                   declined = excluded.declined,
                   state_updated_at = excluded.state_updated_at",
                params![episode, declined, at],
            )
        })?;
        Ok(())
    }

    /// Deletes each download, file first: the row is cleared only once the file is gone,
    /// and one being written (its writer lock taken) is left alone.
    fn delete_downloads(
        &self,
        decided: Vec<(i64, Delete)>,
    ) -> Result<Vec<(i64, Delete)>, LibraryError> {
        let mut deleted = Vec::new();
        for (episode, why) in decided {
            let lock = Arc::clone(
                self.downloading
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .entry(episode)
                    .or_default(),
            );
            let Ok(_writer) = lock.try_lock() else {
                continue; // downloading again
            };
            // Asked for and waiting for a slot, or read from (the player has its `.part`
            // open): left alone.
            if self.download_pending(episode) || self.download_read(episode) {
                continue;
            }
            let path: Option<String> = self
                .with_db(|db| {
                    db.conn()
                        .query_row(
                            "SELECT file_path FROM cache.episode
                             WHERE id = ?1
                               AND download_state IN ('complete', 'partial', 'failed')",
                            [episode],
                            |r| r.get(0),
                        )
                        .optional()
                })?
                .flatten();
            let Some(path) = path.map(PathBuf::from) else {
                continue;
            };
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => continue, // still there: still counted, tried again next time
            }
            self.with_db(|db| {
                db.conn().execute(
                    "UPDATE cache.episode SET download_state = 'none', file_path = NULL,
                       file_etag = NULL, file_bytes = NULL, downloaded_at = NULL
                     WHERE id = ?1",
                    [episode],
                )
            })?;
            deleted.push((episode, why));
        }
        Ok(deleted)
    }

    /// How many downloads the plan wants now (nothing is downloaded): whether a download
    /// run is worth starting.
    ///
    /// # Errors
    /// If the database fails.
    pub fn planned_downloads(&self, free_bytes: u64, metered: bool) -> Result<usize, LibraryError> {
        Ok(plan::plan(&self.plan_inputs(free_bytes, metered)?)
            .download
            .len())
    }

    /// The download status (D91), with the device's free space and network now.
    ///
    /// # Errors
    /// If the database fails.
    pub fn download_status(
        &self,
        free_bytes: u64,
        metered: bool,
    ) -> Result<DownloadStatus, LibraryError> {
        let inputs = self.plan_inputs(free_bytes, metered)?;
        let used_bytes = inputs
            .podcasts
            .iter()
            .flat_map(|p| &p.episodes)
            .filter(|e| e.downloaded_at.is_some())
            .filter_map(|e| e.bytes)
            .sum();
        Ok(DownloadStatus {
            held: plan::held(&inputs),
            used_bytes,
            cap_bytes: inputs.cap_bytes,
            plan: plan::plan(&inputs),
        })
    }

    /// Downloads what the plan says (04), in priority order, at most `max` of them. Returns
    /// what was downloaded, what failed, what was skipped and why, and how many are left.
    ///
    /// # Errors
    /// If the database fails (a failed download is reported, not an error).
    pub async fn run_download_plan(
        &self,
        free_bytes: u64,
        metered: bool,
        holding: &[i64],
        max: usize,
    ) -> Result<PlanReport, LibraryError> {
        let inputs = self.plan_inputs(free_bytes, metered)?;
        let mut decided = plan::plan(&inputs);
        // At most `max` now (a bounded batch, 04); the rest is left for the next run.
        let remaining = decided.download.len().saturating_sub(max);
        decided.download.truncate(max);
        // Room for what's about to download: played downloads go first (04).
        let room: u64 = decided
            .download
            .iter()
            .filter_map(|&(id, _)| {
                inputs
                    .podcasts
                    .iter()
                    .flat_map(|p| &p.episodes)
                    .find(|e| e.id == id)
                    .and_then(|e| e.bytes)
            })
            .sum();
        if room > 0 {
            self.delete_downloads(plan::cleanup(&inputs, room, holding))?;
        }
        let mut report = PlanReport {
            skipped: decided.skipped,
            remaining,
            ..PlanReport::default()
        };
        for (episode, why) in decided.download {
            match self.download(episode).await {
                Ok(_) => report.downloaded.push((episode, why)),
                Err(e) => report.failed.push((episode, why, e.to_string())),
            }
        }
        Ok(report)
    }
}
