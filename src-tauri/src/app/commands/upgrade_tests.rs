//! A database written by an earlier release (tests/fixtures/db: the schema
//! created by the app's own code at commit c0dd6f0, 2026-10-23, with sample
//! rows) opened by this build: the schema upgrade runs, nothing is lost, and
//! the queries and writes that depend on the newer columns and tables work.
use crate::library::commands::history::{
    insert_history, query_history_where, revise_history, NewHistoryRow, TranscriptRevision,
};
use crate::library::commands::library::{insert_bookmark, list_bookmarks, search, LibraryQuery};
use crate::meetings::commands::meetings::list_meetings_in;
use rusqlite::Connection;

const FIXTURE: &str = include_str!("../../../tests/fixtures/db/history-2026-10-23.sql");

fn upgraded(name: &str) -> (Connection, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("taurscribe-upgrade-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("transcript_history.db");
    Connection::open(&path).unwrap().execute_batch(FIXTURE).unwrap();
    (crate::library::db::open_app_db(&path).unwrap(), dir)
}

#[test]
fn an_older_database_keeps_every_dictation_and_meeting_after_the_upgrade() {
    let (conn, dir) = upgraded("rows");
    let version: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(version, crate::library::db::SCHEMA_STAMP);
    let history = query_history_where(&conn, 50, 0, None, None).unwrap();
    assert_eq!(history.len(), 3);
    // Newest first by completion time, across the stored time zones.
    assert_eq!(history[0].transcript, "Imported lecture about photosynthesis.");
    assert_eq!(history[2].transcript, "Send the release notes to Priya before Friday.");
    // A row saved before `kind` existed is still classed as a dictation.
    assert_eq!(
        query_history_where(&conn, 50, 0, Some("dictation"), None)
            .unwrap()
            .len(),
        2
    );
    let meetings = list_meetings_in(&conn, None, None, None, Some(50), Some(0)).unwrap();
    assert_eq!(meetings.len(), 1);
    assert_eq!(meetings[0].title, "Budget sync");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn an_older_database_accepts_new_writes_and_searches() {
    let (conn, dir) = upgraded("writes");
    // A new dictation, then an edit that keeps the original version.
    let id = insert_history(
        &conn,
        &NewHistoryRow {
            created_at: "2026-11-11T12:00:00+00:00",
            transcript: "Ship it Friday",
            engine: "granite",
            duration_ms: Some(1000),
            processing_time_ms: Some(300),
            model_id: Some("granite-speech-5-nc"),
            audio_source: Some("microphone"),
            ..Default::default()
        },
    )
    .unwrap();
    revise_history(&conn, id, TranscriptRevision::Edited, Some("Ship it on Friday.".into())).unwrap();
    let row = query_history_where(&conn, 1, 0, None, Some(id)).unwrap().remove(0);
    assert_eq!(row.transcript, "Ship it on Friday.");
    assert_eq!(row.original_transcript.as_deref(), Some("Ship it Friday"));
    // Bookmarks live in a table the old database did not have.
    insert_bookmark(&conn, Some(1), None, 4_500, "Decision").unwrap();
    assert_eq!(list_bookmarks(&conn, 1).unwrap().len(), 1);
    // Search reaches old dictations and old meeting turns.
    let hits = search(
        &conn,
        &LibraryQuery {
            text: "budget".into(),
            kind: None,
            from: None,
            to: None,
            speaker: None,
        },
    )
    .unwrap();
    assert!(hits.iter().any(|h| h.kind == "meeting"), "{hits:?}");
    assert!(hits.iter().any(|h| h.text.contains("Quarterly budget")), "{hits:?}");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn opening_an_upgraded_database_again_changes_nothing() {
    let (conn, dir) = upgraded("again");
    let path = dir.join("transcript_history.db");
    let tables = |c: &Connection| -> Vec<String> {
        c.prepare("SELECT sql FROM sqlite_master WHERE sql IS NOT NULL ORDER BY name")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    let before = tables(&conn);
    drop(conn);
    let again = crate::library::db::open_app_db(&path).unwrap();
    assert_eq!(tables(&again), before);
    let _ = std::fs::remove_dir_all(dir);
}
