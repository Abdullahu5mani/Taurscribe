use super::*;
#[test]
fn tags_background_and_undo_survive_reopening_without_losing_transcript() {
    let root = std::env::temp_dir().join(format!("ts-history-persistence-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(&root).unwrap();
    let db = root.join("history.db");
    let conn = Connection::open(&db).unwrap();
    ensure_meetings_schema(&conn).unwrap();
    let turns = vec![DiarizedTurn {
        speaker_id: "guest".into(),
        speaker_name: "Guest".into(),
        start_ms: 0,
        end_ms: 5000,
        channel: 1,
        text: "Retained meeting transcript".into(),
        snippet_path: None,
        candidate_snippets: vec![],
        current_snippet_idx: 0,
    }];
    let id = insert_meeting(
        &conn,
        &NewMeeting {
            title: "History fixture",
            platform: "test",
            app_name: "test",
            duration_ms: 5000,
            transcript_raw: "Retained meeting transcript",
            turns: &turns,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        save_tags_in(
            &conn,
            id,
            vec!["  Project A ".into(), "project a".into(), "Review".into()]
        )
        .unwrap(),
        vec!["Project A", "Review"]
    );
    assert!(save_tags_in(&conn, id, vec!["x".repeat(41)]).is_err());
    let merged = merge_speakers_internal(&conn, id, "guest", "background").unwrap();
    drop(conn);
    let conn = Connection::open(&db).unwrap();
    ensure_meetings_schema(&conn).unwrap();
    assert_eq!(
        conn.query_row("SELECT speaker_count FROM meetings WHERE id=?1", [id], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        conn.query_row("SELECT transcript_raw FROM meetings WHERE id=?1", [id], |row| row
            .get::<_, String>(0))
            .unwrap(),
        "Retained meeting transcript"
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM meeting_tags WHERE meeting_id=?1", [id], |row| row
            .get::<_, i64>(0))
            .unwrap(),
        2
    );
    undo_merge_internal(&conn, id, merged.id).unwrap();
    assert_eq!(
        conn.query_row(
            "SELECT speaker_id FROM meeting_turns WHERE meeting_id=?1",
            [id],
            |row| row.get::<_, String>(0)
        )
        .unwrap(),
        "guest"
    );
    drop(conn);
    std::fs::remove_dir_all(root).unwrap();
}
