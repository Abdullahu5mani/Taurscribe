//! Shared fixtures for unit tests.
use rusqlite::Connection;

/// An in-memory database with the meetings schema (meetings, turns, vault, ...).
pub fn meetings_db() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    crate::commands::meetings::ensure_meetings_schema(&conn).unwrap();
    conn
}

/// An in-memory database with the whole app schema: history and meetings.
pub fn app_db() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    crate::db::ensure_schema(&conn).unwrap();
    conn
}
