// SPDX-License-Identifier: GPL-3.0-or-later
//! The two databases (03, D25): `userdata.db` (what only the user can recreate, backed up)
//! and `cache.db` (rebuilt by refreshing, attached as `cache`). One connection sees both.
//!
//! Each file carries its schema version in `PRAGMA user_version` and is migrated on open,
//! one step per version. Timestamps are Unix seconds.

use std::path::Path;

use rusqlite::Connection;

/// A database failure. Not expected in normal use (disk full, corrupt file).
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("database: {0}")]
    Sql(#[from] rusqlite::Error),
    /// Written by a newer podist (e.g. a restored backup): this build can't read it.
    #[error("database: {schema} is version {version}, newer than this app knows")]
    TooNew { schema: String, version: i64 },
    /// A checkpoint couldn't finish: another connection held the log.
    #[error("database: checkpoint didn't finish")]
    Busy,
}

/// `userdata.db` migrations: entry `n` takes the file from version `n` to `n + 1`.
const USERDATA: &[&str] = &[
    include_str!("db/userdata_v1.sql"),
    include_str!("db/userdata_v2.sql"),
    include_str!("db/userdata_v3.sql"),
];

/// `cache.db` migrations (table names qualified with `cache.`).
const CACHE: &[&str] = &[
    include_str!("db/cache_v1.sql"),
    include_str!("db/cache_v2.sql"),
    include_str!("db/cache_v3.sql"),
    include_str!("db/cache_v4.sql"),
];

/// The library's databases on one connection.
#[derive(Debug)]
pub struct Db {
    conn: Connection,
}

impl Db {
    /// Opens (creating if needed) `userdata.db` and `cache.db` in `dir`, migrates both and
    /// drops cache rows of podcasts no longer subscribed.
    ///
    /// # Errors
    /// If a file can't be opened or migrated.
    pub fn open(dir: &Path) -> Result<Self, DbError> {
        let conn = Connection::open(dir.join("userdata.db"))?;
        conn.execute(
            "ATTACH DATABASE ?1 AS cache",
            [dir.join("cache.db").to_string_lossy()],
        )?;
        // WAL: readers don't block the writer. Ignored for in-memory databases.
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(Some("cache"), "journal_mode", "WAL")?;
        Self::init(conn)
    }

    /// Both databases in memory, for tests.
    ///
    /// # Errors
    /// Only if SQLite itself fails.
    pub fn open_in_memory() -> Result<Self, DbError> {
        let conn = Connection::open_in_memory()?;
        conn.execute("ATTACH DATABASE ':memory:' AS cache", [])?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self, DbError> {
        conn.pragma_update(None, "foreign_keys", true)?;
        migrate(&conn, "main", USERDATA)?;
        migrate(&conn, "cache", CACHE)?;
        // Writes that touch both files commit userdata first (03): a cache row can outlive
        // its subscription, never the other way round. Episodes go with their feed.
        conn.execute(
            "DELETE FROM cache.feed WHERE subscription_id NOT IN (SELECT id FROM main.subscription)",
            [],
        )?;
        // Downloads waiting for a slot when the app last stopped aren't waiting any more.
        conn.execute(
            "UPDATE cache.episode SET download_state = 'none' WHERE download_state = 'queued'",
            [],
        )?;
        Ok(Self { conn })
    }

    /// Moves `userdata.db`'s write-ahead log into the file and empties it, so a backup of
    /// the file alone has everything (05).
    ///
    /// # Errors
    /// If SQLite fails, or another connection kept it from finishing.
    pub fn checkpoint(&mut self) -> Result<(), DbError> {
        let busy: i64 = self
            .conn
            .query_row("PRAGMA main.wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
        if busy != 0 {
            return Err(DbError::Busy);
        }
        Ok(())
    }

    pub(crate) fn conn(&mut self) -> &mut Connection {
        &mut self.conn
    }
}

/// Runs the steps of `schema` past its `user_version`, each in its own transaction (a
/// failed step rolls back).
fn migrate(conn: &Connection, schema: &str, steps: &[&str]) -> Result<(), DbError> {
    let version: i64 = conn.pragma_query_value(Some(schema), "user_version", |r| r.get(0))?;
    let done = usize::try_from(version)
        .ok()
        .filter(|&v| v <= steps.len())
        .ok_or_else(|| DbError::TooNew {
            schema: schema.to_owned(),
            version,
        })?;
    for (i, step) in steps.iter().enumerate().skip(done) {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(step)?;
        tx.pragma_update(
            Some(schema),
            "user_version",
            i64::try_from(i + 1).unwrap_or(i64::MAX),
        )?;
        tx.commit()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tables(db: &mut Db, schema: &str) -> Vec<String> {
        let conn = db.conn();
        let mut stmt = conn
            .prepare(&format!(
                "SELECT name FROM {schema}.sqlite_master WHERE type = 'table' ORDER BY name"
            ))
            .unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn version(db: &mut Db, schema: &str) -> usize {
        let v: i64 = db
            .conn()
            .pragma_query_value(Some(schema), "user_version", |r| r.get(0))
            .unwrap();
        usize::try_from(v).unwrap()
    }

    #[test]
    fn creates_both_schemas_in_their_own_files() {
        let mut db = Db::open_in_memory().unwrap();
        assert_eq!(
            tables(&mut db, "main"),
            ["episode_state", "listen_session", "setting", "subscription"]
        );
        assert_eq!(
            tables(&mut db, "cache"),
            ["artwork", "episode", "feed", "silence", "silence_analysis"]
        );
        assert_eq!(version(&mut db, "main"), USERDATA.len());
        assert_eq!(version(&mut db, "cache"), CACHE.len());
    }

    #[test]
    fn reopening_keeps_data_and_drops_orphaned_cache_rows() {
        let dir = std::env::temp_dir().join(format!("podist-db-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        {
            let mut db = Db::open(&dir).unwrap();
            let c = db.conn();
            c.execute_batch(
                "INSERT INTO subscription (id, feed_url, added_at) VALUES (1, 'https://a/', 0);
                 INSERT INTO cache.feed (subscription_id, title) VALUES (1, 'A'), (2, 'gone');
                 INSERT INTO cache.episode (subscription_id, guid, title, enclosure_url, download_state)
                   VALUES (1, 'a1', 'A1', 'https://a/1.mp3', 'queued'),
                          (2, 'g1', 'G1', 'https://g/1.mp3', 'none');",
            )
            .unwrap();
        }
        let mut db = Db::open(&dir).unwrap();
        let c = db.conn();
        let feeds: Vec<String> = c
            .prepare("SELECT title FROM cache.feed")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(feeds, ["A"]);
        let episodes: i64 = c
            .query_row("SELECT count(*) FROM cache.episode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(episodes, 1, "the orphan's episodes go with it");
        let queued: i64 = c
            .query_row(
                "SELECT count(*) FROM cache.episode WHERE download_state = 'queued'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(queued, 0, "nothing waits for a slot after a restart");
        let mode: String = c
            .pragma_query_value(Some("cache"), "journal_mode", |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        // A checkpoint empties userdata.db's log into the file.
        db.conn()
            .execute("UPDATE subscription SET feed_url = 'https://b/'", [])
            .unwrap();
        let wal = dir.join("userdata.db-wal");
        assert!(std::fs::metadata(&wal).unwrap().len() > 0);
        db.checkpoint().unwrap();
        assert_eq!(std::fs::metadata(&wal).unwrap().len(), 0);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn listening_state_needs_its_subscription() {
        let mut db = Db::open_in_memory().unwrap();
        let err = db
            .conn()
            .execute(
                "INSERT INTO episode_state (subscription_id, guid, state_updated_at) VALUES (9, 'x', 0)",
                [],
            )
            .unwrap_err();
        assert!(err.to_string().contains("FOREIGN KEY"), "{err}");
    }

    #[test]
    fn a_newer_or_broken_schema_version_is_refused() {
        for v in [99, -1] {
            let conn = Connection::open_in_memory().unwrap();
            conn.execute("ATTACH DATABASE ':memory:' AS cache", [])
                .unwrap();
            conn.pragma_update(None, "user_version", v).unwrap();
            let err = Db::init(conn).unwrap_err();
            assert!(
                matches!(err, DbError::TooNew { version, .. } if version == v),
                "{err}"
            );
        }
    }

    #[test]
    fn a_failed_step_rolls_back() {
        let conn = Connection::open_in_memory().unwrap();
        let err = migrate(&conn, "main", &["CREATE TABLE a (x); CREATE TABLE a (x);"]);
        assert!(err.is_err());
        let v: i64 = conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        let tables: i64 = conn
            .query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get(0))
            .unwrap();
        assert_eq!((v, tables), (0, 0));
    }

    #[test]
    fn a_failed_open_is_a_db_error() {
        let err = Db::open(Path::new("/nonexistent/podist")).unwrap_err();
        assert!(err.to_string().starts_with("database: "), "{err}");
    }
}
