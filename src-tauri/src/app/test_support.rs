//! Shared fixtures for unit tests.
use rusqlite::Connection;

/// An in-memory database with the meetings schema (meetings, turns, vault, ...).
pub fn meetings_db() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    crate::meetings::commands::meetings::ensure_meetings_schema(&conn).unwrap();
    conn
}

/// An in-memory database with the whole app schema: history and meetings.
pub fn app_db() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    crate::library::db::ensure_schema(&conn).unwrap();
    conn
}

/// An empty folder of its own, removed when dropped.
pub struct TempDir(std::path::PathBuf);

impl TempDir {
    pub fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("taurscribe-test-{:032x}", rand::random::<u128>()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
