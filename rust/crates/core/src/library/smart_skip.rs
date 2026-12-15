// SPDX-License-Identifier: GPL-3.0-or-later
//! Smart skip on the library (10): the silences found in each downloaded file, and the skip
//! settings (global, and each podcast's smart single tap and skip-at-start snap).

use rusqlite::{OptionalExtension, params};

use super::{Library, LibraryError, SubscriptionId};
use crate::skip::{Silence, SkipSettings};

const BACK_KEY: &str = "skip_back_ms";
const FORWARD_KEY: &str = "skip_forward_ms";
const SMART_SINGLE_KEY: &str = "skip_smart_single";
const SINGLE_MAX_KEY: &str = "skip_single_max_ms";
const DOUBLE_MAX_KEY: &str = "skip_double_max_ms";
const MIN_SILENCE_KEY: &str = "skip_min_silence_ms";

/// A podcast's own smart-skip settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PodcastSkip {
    /// Smart single tap for this podcast; `None` follows the global setting.
    pub smart_single: Option<bool>,
    /// Skip at start snaps to the nearest silence (R15).
    pub snap: bool,
}

impl Library {
    /// The silences found in `episode`'s downloaded file, in order; `None` if that file
    /// (this version of it) hasn't been analysed.
    ///
    /// # Errors
    /// If the database fails.
    pub fn silences(&self, episode: i64) -> Result<Option<Vec<Silence>>, LibraryError> {
        Ok(self.with_db(|db| {
            let conn = db.conn();
            let current = conn
                .query_row(
                    "SELECT 1 FROM cache.silence_analysis a
                     JOIN cache.episode e ON e.id = a.episode_id
                     WHERE a.episode_id = ?1 AND e.download_state = 'complete'
                       AND a.file_etag IS e.file_etag AND a.file_bytes IS e.file_bytes",
                    [episode],
                    |_| Ok(()),
                )
                .optional()?;
            if current.is_none() {
                return Ok(None);
            }
            let mut stmt = conn.prepare(
                "SELECT start_ms, end_ms FROM cache.silence WHERE episode_id = ?1
                 ORDER BY start_ms",
            )?;
            let rows = stmt.query_map([episode], |r| {
                let ms = |i| r.get::<_, i64>(i).map(|v| u64::try_from(v).unwrap_or(0));
                Ok(Silence {
                    start_ms: ms(0)?,
                    end_ms: ms(1)?,
                })
            })?;
            rows.collect::<Result<Vec<_>, _>>().map(Some)
        })?)
    }

    /// Stores the silences found in all of `episode`'s file, for the version downloaded now.
    /// Nothing is stored unless the download is complete (a stream's analysis is redone).
    /// Returns whether they were stored.
    ///
    /// # Errors
    /// If the database fails.
    pub fn store_silences(&self, episode: i64, silences: &[Silence]) -> Result<bool, LibraryError> {
        Ok(self.with_db(|db| {
            let tx = db.conn().unchecked_transaction()?;
            let version: Option<(Option<String>, Option<i64>)> = tx
                .query_row(
                    "SELECT file_etag, file_bytes FROM cache.episode
                     WHERE id = ?1 AND download_state = 'complete'",
                    [episode],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((etag, bytes)) = version else {
                return Ok(false);
            };
            tx.execute("DELETE FROM cache.silence WHERE episode_id = ?1", [episode])?;
            tx.execute(
                "INSERT INTO cache.silence_analysis (episode_id, file_etag, file_bytes)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT (episode_id) DO UPDATE
                 SET file_etag = excluded.file_etag, file_bytes = excluded.file_bytes",
                params![episode, etag, bytes],
            )?;
            {
                let mut insert = tx.prepare(
                    "INSERT OR IGNORE INTO cache.silence (episode_id, file_etag, start_ms, end_ms)
                     VALUES (?1, ?2, ?3, ?4)",
                )?;
                let ms = |v: u64| i64::try_from(v).unwrap_or(i64::MAX);
                for s in silences {
                    insert.execute(params![episode, etag, ms(s.start_ms), ms(s.end_ms)])?;
                }
            }
            tx.commit()?;
            Ok::<_, rusqlite::Error>(true)
        })?)
    }

    /// The global skip settings (10); the defaults until set. Smart single tap here is the
    /// global one: [`Library::skip_settings_for`] applies a podcast's own.
    ///
    /// # Errors
    /// If the database fails.
    pub fn skip_settings(&self) -> Result<SkipSettings, LibraryError> {
        let d = SkipSettings::default();
        let get = |key: &str, default: u64| -> Result<u64, LibraryError> {
            Ok(self
                .setting(key)?
                .and_then(|v| v.parse().ok())
                .unwrap_or(default))
        };
        Ok(SkipSettings {
            back_ms: get(BACK_KEY, d.back_ms)?,
            forward_ms: get(FORWARD_KEY, d.forward_ms)?,
            smart_single: get(SMART_SINGLE_KEY, u64::from(d.smart_single))? == 1,
            single_max_ms: get(SINGLE_MAX_KEY, d.single_max_ms)?,
            double_max_ms: get(DOUBLE_MAX_KEY, d.double_max_ms)?,
            min_silence_ms: get(MIN_SILENCE_KEY, d.min_silence_ms)?,
        })
    }

    /// Stores the global skip settings.
    ///
    /// # Errors
    /// If the database fails.
    pub fn set_skip_settings(&self, s: &SkipSettings) -> Result<(), LibraryError> {
        let values = [
            (BACK_KEY, s.back_ms),
            (FORWARD_KEY, s.forward_ms),
            (SMART_SINGLE_KEY, u64::from(s.smart_single)),
            (SINGLE_MAX_KEY, s.single_max_ms),
            (DOUBLE_MAX_KEY, s.double_max_ms),
            (MIN_SILENCE_KEY, s.min_silence_ms),
        ];
        self.with_db(|db| {
            let tx = db.conn().unchecked_transaction()?;
            for (key, value) in values {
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

    /// The skip settings for `episode`: the global ones with its podcast's smart single tap.
    ///
    /// # Errors
    /// If the episode doesn't exist or the database fails.
    pub fn skip_settings_for(&self, episode: i64) -> Result<SkipSettings, LibraryError> {
        let global = self.skip_settings()?;
        let own = self.podcast_skip(self.podcast_of(episode)?)?;
        Ok(SkipSettings {
            smart_single: own.smart_single.unwrap_or(global.smart_single),
            ..global
        })
    }

    /// A podcast's own smart-skip settings.
    ///
    /// # Errors
    /// If the podcast doesn't exist or the database fails.
    pub fn podcast_skip(&self, id: SubscriptionId) -> Result<PodcastSkip, LibraryError> {
        self.with_db(|db| {
            db.conn()
                .query_row(
                    "SELECT smart_single_tap, skip_start_snap FROM subscription WHERE id = ?1",
                    [id],
                    |r| {
                        Ok(PodcastSkip {
                            smart_single: r.get(0)?,
                            snap: r.get(1)?,
                        })
                    },
                )
                .optional()
        })?
        .ok_or(LibraryError::NotFound)
    }

    /// Sets a podcast's own smart-skip settings.
    ///
    /// # Errors
    /// If the podcast doesn't exist or the database fails.
    pub fn set_podcast_skip(&self, id: SubscriptionId, s: PodcastSkip) -> Result<(), LibraryError> {
        let changed = self.with_db(|db| {
            db.conn().execute(
                "UPDATE subscription SET smart_single_tap = ?2, skip_start_snap = ?3
                 WHERE id = ?1",
                params![id, s.smart_single, s.snap],
            )
        })?;
        if changed == 0 {
            return Err(LibraryError::NotFound);
        }
        Ok(())
    }

    /// A stored setting's value, if set.
    pub(super) fn setting(&self, key: &str) -> Result<Option<String>, LibraryError> {
        Ok(self.with_db(|db| {
            db.conn()
                .query_row("SELECT value FROM setting WHERE key = ?1", [key], |r| {
                    r.get(0)
                })
                .optional()
        })?)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::db::Db;
    use crate::net::Http;

    fn library() -> Library {
        let dir: PathBuf = std::env::temp_dir().join(format!("podist-skip-{}", std::process::id()));
        let lib = Library::new(
            Db::open_in_memory().unwrap(),
            Http::new("t").unwrap(),
            dir.clone(),
            dir,
        );
        lib.with_db(|db| {
            db.conn()
                .execute_batch(
                    "INSERT INTO subscription (id, feed_url, added_at) VALUES (1, 'f', 0);
                     INSERT INTO cache.feed (subscription_id, title) VALUES (1, 'Show');
                     INSERT INTO cache.episode (id, subscription_id, guid, title, enclosure_url,
                                                download_state, file_etag, file_bytes)
                     VALUES (7, 1, 'a', 'A', 'u', 'complete', '\"v1\"', 1000),
                            (8, 1, 'b', 'B', 'u', 'partial', NULL, NULL);",
                )
                .unwrap();
        });
        lib
    }

    fn sil(start_ms: u64, end_ms: u64) -> Silence {
        Silence { start_ms, end_ms }
    }

    #[test]
    fn silences_belong_to_the_file_version_they_were_found_in() {
        let lib = library();
        assert_eq!(lib.silences(7).unwrap(), None, "not analysed");
        let found = [sil(5_000, 6_000), sil(1_000, 2_000)];
        assert!(lib.store_silences(7, &found).unwrap());
        assert_eq!(
            lib.silences(7).unwrap(),
            Some(vec![sil(1_000, 2_000), sil(5_000, 6_000)])
        );
        // Analysed again: replaced, not added to. None found is an answer too.
        assert!(lib.store_silences(7, &[]).unwrap());
        assert_eq!(lib.silences(7).unwrap(), Some(vec![]));
        assert!(lib.store_silences(7, &found[..1]).unwrap());
        // A new download of it: stale.
        lib.with_db(|db| {
            db.conn()
                .execute(
                    "UPDATE cache.episode SET file_etag = '\"v2\"' WHERE id = 7",
                    [],
                )
                .unwrap()
        });
        assert_eq!(lib.silences(7).unwrap(), None);
        // Not downloaded (a stream's .part): nothing stored.
        assert!(!lib.store_silences(8, &found).unwrap());
        assert_eq!(lib.silences(8).unwrap(), None);
        assert!(!lib.store_silences(99, &found).unwrap());
    }

    #[test]
    fn skip_settings_are_global_with_a_podcasts_own_smart_single_tap() {
        let lib = library();
        assert_eq!(lib.skip_settings().unwrap(), SkipSettings::default());
        let mine = SkipSettings {
            back_ms: 10_000,
            forward_ms: 45_000,
            smart_single: true,
            single_max_ms: 30_000,
            double_max_ms: 180_000,
            min_silence_ms: 400,
        };
        lib.set_skip_settings(&mine).unwrap();
        assert_eq!(lib.skip_settings().unwrap(), mine);
        assert_eq!(lib.skip_settings_for(7).unwrap(), mine);
        assert_eq!(
            lib.podcast_skip(1).unwrap(),
            PodcastSkip {
                smart_single: None,
                snap: false
            }
        );
        let own = PodcastSkip {
            smart_single: Some(false),
            snap: true,
        };
        lib.set_podcast_skip(1, own).unwrap();
        assert_eq!(lib.podcast_skip(1).unwrap(), own);
        assert!(!lib.skip_settings_for(7).unwrap().smart_single);
        assert!(matches!(
            lib.skip_settings_for(99),
            Err(LibraryError::NotFound)
        ));
        assert!(matches!(lib.podcast_skip(9), Err(LibraryError::NotFound)));
        assert!(matches!(
            lib.set_podcast_skip(9, own),
            Err(LibraryError::NotFound)
        ));
    }
}
