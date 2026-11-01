//! Opening the app's SQLite database (`transcript_history.db`, which holds
//! dictation history and meetings).
//!
//! Every connection gets a busy timeout, so a write from one command waits for
//! another instead of failing with "database is locked", and the file uses WAL
//! so readers never block the writer. The schema setup (about twenty
//! `CREATE ... IF NOT EXISTS` statements and column migrations) used to run on
//! every open; it now runs only when the database's `user_version` differs
//! from [`SCHEMA_STAMP`], a hash of the schema source files taken at build
//! time. Any edit to one of them re-runs the whole setup once on the next
//! launch, and a fresh or recreated database (version 0) always gets it. It is
//! a build stamp, not a migration number: the setup itself must stay safe to
//! run on any older database.
use rusqlite::Connection;
use std::path::Path;
use std::time::Duration;

const fn fnv1a(bytes: &[u8], mut hash: u32) -> u32 {
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u32;
        hash = hash.wrapping_mul(0x0100_0193);
        i += 1;
    }
    hash
}

/// Changes whenever any schema code changes. Kept
/// positive and non-zero: `user_version` is a signed 32-bit integer and 0
/// means "never set up".
pub(crate) const SCHEMA_STAMP: i32 = {
    // Every file whose code creates or alters a table in this database.
    let mut hash = 0x811c_9dc5;
    hash = fnv1a(include_bytes!("commands/history.rs"), hash);
    hash = fnv1a(include_bytes!("commands/meetings.rs"), hash);
    hash = fnv1a(include_bytes!("commands/library.rs"), hash);
    hash = fnv1a(include_bytes!("commands/align.rs"), hash);
    hash = fnv1a(include_bytes!("commands/voice_bank.rs"), hash);
    ((hash & 0x7fff_ffff) | 1) as i32
};

/// How long a statement waits for another connection's write to finish.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Busy timeout, WAL and `synchronous=NORMAL` (safe with WAL: a power loss
/// can only lose the last transactions, never corrupt the file).
pub(crate) fn configure(conn: &Connection) -> Result<(), String> {
    conn.busy_timeout(BUSY_TIMEOUT)
        .map_err(|e| format!("Could not set the database busy timeout: {e}"))?;
    // In-memory databases report "memory" and stay that way; that is fine.
    let _mode: String = conn
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
        .map_err(|e| format!("Could not enable the database journal: {e}"))?;
    conn.pragma_update(None, "synchronous", "NORMAL")
        .map_err(|e| format!("Could not set database durability: {e}"))
}

/// Opens the app database at `path`, configured, with the history and meetings
/// schema set up if this build has not set it up yet.
pub(crate) fn open_app_db(path: &Path) -> Result<Connection, String> {
    let conn = Connection::open(path).map_err(|e| format!("Failed to open the database at {}: {e}", path.display()))?;
    configure(&conn)?;
    ensure_schema(&conn)?;
    Ok(conn)
}

/// Runs both schema setups unless `user_version` already records this build's.
pub(crate) fn ensure_schema(conn: &Connection) -> Result<(), String> {
    let version: i32 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|e| format!("Could not read the database version: {e}"))?;
    if version == SCHEMA_STAMP {
        return Ok(());
    }
    crate::commands::history::init_history_schema(conn)?;
    crate::commands::meetings::ensure_meetings_schema(conn)?;
    conn.pragma_update(None, "user_version", SCHEMA_STAMP)
        .map_err(|e| format!("Could not record the database version: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tables(conn: &Connection) -> Vec<String> {
        conn.prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    #[test]
    fn a_new_database_gets_both_schemas_and_this_builds_stamp() {
        let dir = std::env::temp_dir().join(format!("taurscribe-db-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("fresh.db");
        let _ = std::fs::remove_file(&path);
        let conn = open_app_db(&path).unwrap();
        let names = tables(&conn);
        assert!(names.iter().any(|t| t == "transcriptions"), "{names:?}");
        assert!(names.iter().any(|t| t == "meetings"), "{names:?}");
        let version: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, SCHEMA_STAMP);
        let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        assert_eq!(mode, "wal");
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_schema_runs_again_when_the_stamp_differs() {
        let conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "user_version", 7).unwrap();
        ensure_schema(&conn).unwrap();
        assert!(tables(&conn).iter().any(|t| t == "transcriptions"));
        // With the stamp in place a dropped table is not recreated: the setup is skipped.
        conn.execute_batch("DROP TABLE transcriptions").unwrap();
        ensure_schema(&conn).unwrap();
        assert!(!tables(&conn).iter().any(|t| t == "transcriptions"));
    }
}
