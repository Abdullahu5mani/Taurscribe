use super::*;
#[test]
fn reprocessing_preserves_concurrent_edits_and_rolls_back_failed_writes() {
    let conn = crate::app::test_support::meetings_db();
    conn.execute("INSERT INTO meetings(id,session_id,title,platform,app_name,url,created_at,duration_ms,transcript_raw,category,summary) VALUES(1,'m','Meeting','meet','','','',10000,'Original','Planning',?1)",[r#"["Keep notes"]"#]).unwrap();
    let t = DiarizedTurn {
        speaker_id: "a".into(),
        speaker_name: "Dana".into(),
        start_ms: 0,
        end_ms: 10000,
        channel: 1,
        text: "Original".into(),
        snippet_path: None,
        candidate_snippets: vec![],
        current_snippet_idx: 0,
    };
    insert_turns(&conn, 1, std::slice::from_ref(&t)).unwrap();
    let original = turn_revision(&conn, 1).unwrap();
    conn.execute("UPDATE meeting_turns SET speaker_name='Edited' WHERE meeting_id=1", [])
        .unwrap();
    let new = DiarizedTurn {
        text: "New".into(),
        ..t
    };
    assert!(replace_separated_turns(&conn, 1, std::slice::from_ref(&new), &original)
        .unwrap_err()
        .contains("edited"));
    let edited = turn_revision(&conn, 1).unwrap();
    assert!(replace_separated_turns(&conn, 1, &[], &edited).is_err());
    conn.execute_batch(
        "CREATE TRIGGER reject_turn BEFORE INSERT ON meeting_turns BEGIN SELECT RAISE(ABORT,'blocked'); END;",
    )
    .unwrap();
    assert!(replace_separated_turns(&conn, 1, std::slice::from_ref(&new), &edited).is_err());
    assert_eq!(turn_revision(&conn, 1).unwrap(), edited);
    conn.execute_batch("DROP TRIGGER reject_turn;").unwrap();
    replace_separated_turns(&conn, 1, &[new], &edited).unwrap();
    let (raw, notes): (String, String) = conn
        .query_row("SELECT transcript_raw,summary FROM meetings WHERE id=1", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(raw, "New");
    assert_eq!(notes, r#"["Keep notes"]"#);
}
