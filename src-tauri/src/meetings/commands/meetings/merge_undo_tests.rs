use super::vault_enrollment_tests::vault_rows;
use super::*;

fn turn(speaker_id: &str, name: &str, channel: u8, start_ms: u64) -> DiarizedTurn {
    DiarizedTurn {
        speaker_id: speaker_id.to_string(),
        speaker_name: name.to_string(),
        start_ms,
        end_ms: start_ms + 2000,
        channel,
        text: format!("{} speaking", name),
        snippet_path: None,
        candidate_snippets: Vec::new(),
        current_snippet_idx: 0,
    }
}

fn meeting_with(conn: &Connection, turns: &[DiarizedTurn]) -> i64 {
    insert_meeting(
        conn,
        &NewMeeting {
            title: "Sync",
            platform: "meet",
            app_name: "Google Chrome",
            duration_ms: 6000,
            transcript_raw: "text",
            turns,
            ..Default::default()
        },
    )
    .unwrap()
}

fn speakers_of(conn: &Connection, m: i64) -> Vec<(String, String, i64)> {
    let mut stmt = conn
        .prepare("SELECT speaker_id, speaker_name, channel FROM meeting_turns WHERE meeting_id = ?1 ORDER BY start_ms")
        .unwrap();
    stmt.query_map([m], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn speaker_count_of(conn: &Connection, m: i64) -> i64 {
    conn.query_row("SELECT speaker_count FROM meetings WHERE id = ?1", [m], |r| r.get(0))
        .unwrap()
}

#[test]
fn merging_speakers_moves_turns_and_undo_restores_them() {
    let conn = crate::app::test_support::meetings_db();
    let mut a = turn("speaker_remote_1", "Speaker 1", 1, 0);
    a.snippet_path = Some("/clips/one.wav".into());
    let mut b = turn("speaker_remote_3", "Speaker 3", 1, 5000);
    b.snippet_path = Some("/clips/three.wav".into());
    let m = meeting_with(
        &conn,
        &[
            turn("speaker_you", "You", 0, 0),
            a,
            turn("speaker_remote_2", "Speaker 2", 1, 2500),
            b,
        ],
    );
    let before = speakers_of(&conn, m);
    assert_eq!(speaker_count_of(&conn, m), 4);

    let merge = merge_speakers_internal(&conn, m, "speaker_remote_3", "speaker_remote_1").unwrap();
    assert_eq!(
        (merge.from_speaker_name.as_str(), merge.into_speaker_name.as_str()),
        ("Speaker 3", "Speaker 1")
    );
    let after = speakers_of(&conn, m);
    assert_eq!(after[3], ("speaker_remote_1".into(), "Speaker 1".into(), 1));
    assert_eq!(speaker_count_of(&conn, m), 3);
    let clip: Option<String> = conn
        .query_row(
            "SELECT snippet_path FROM meeting_turns WHERE meeting_id = ?1 AND start_ms = 5000",
            [m],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(clip.as_deref(), Some("/clips/one.wav"));

    undo_merge_internal(&conn, m, merge.id).unwrap();
    assert_eq!(speakers_of(&conn, m), before);
    assert_eq!(speaker_count_of(&conn, m), 4);
    let clip: Option<String> = conn
        .query_row(
            "SELECT snippet_path FROM meeting_turns WHERE meeting_id = ?1 AND start_ms = 5000",
            [m],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(clip.as_deref(), Some("/clips/three.wav"));
    assert!(speaker_merges(&conn, m).unwrap().is_empty());
}

#[test]
fn merges_are_undone_newest_first() {
    let conn = crate::app::test_support::meetings_db();
    let m = meeting_with(
        &conn,
        &[
            turn("speaker_remote_1", "Speaker 1", 1, 0),
            turn("speaker_remote_2", "Speaker 2", 1, 2500),
            turn("speaker_remote_3", "Speaker 3", 1, 5000),
        ],
    );
    let before = speakers_of(&conn, m);
    let first = merge_speakers_internal(&conn, m, "speaker_remote_2", "speaker_remote_1").unwrap();
    let second = merge_speakers_internal(&conn, m, "speaker_remote_3", "speaker_remote_1").unwrap();
    assert_eq!(speaker_count_of(&conn, m), 1);
    assert_eq!(
        speaker_merges(&conn, m)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        [second.id, first.id]
    );

    assert!(undo_merge_internal(&conn, m, first.id).is_err());
    undo_merge_internal(&conn, m, second.id).unwrap();
    undo_merge_internal(&conn, m, first.id).unwrap();
    assert_eq!(speakers_of(&conn, m), before);
    assert!(undo_merge_internal(&conn, m, first.id).is_err());
}

#[test]
fn merge_undo_preserves_a_vault_rename_made_after_the_merge() {
    let conn = crate::app::test_support::meetings_db();
    conn.execute("INSERT INTO speaker_vault (id,name,created_at,last_seen) VALUES ('person_alice','Alice','2026-10-19','2026-10-19')", []).unwrap();
    let m = meeting_with(
        &conn,
        &[
            turn("person_alice", "Alice", 1, 0),
            turn("speaker_remote_2", "Speaker 2", 1, 2500),
        ],
    );
    let merge = merge_speakers_internal(&conn, m, "person_alice", "speaker_remote_2").unwrap();
    // Alice no longer has a visible turn here, but the undo snapshot still references her.
    rename_vault_speaker_internal(&conn, "person_alice", "Alicia").unwrap();
    assert_eq!(speaker_merges(&conn, m).unwrap()[0].from_speaker_name, "Alicia");
    undo_merge_internal(&conn, m, merge.id).unwrap();
    assert_eq!(speakers_of(&conn, m)[0].1, "Alicia");
}

#[test]
fn undo_merge_failure_rolls_back_restored_turns_and_keeps_the_undo_record() {
    let conn = crate::app::test_support::meetings_db();
    let m = meeting_with(&conn, &[turn("a", "A", 1, 0), turn("b", "B", 1, 2500)]);
    let merge = merge_speakers_internal(&conn, m, "a", "b").unwrap();
    let before = speakers_of(&conn, m);
    conn.execute_batch(
        "CREATE TRIGGER reject_undo BEFORE DELETE ON meeting_speaker_merges BEGIN SELECT RAISE(ABORT, 'blocked'); END;",
    )
    .unwrap();
    assert!(undo_merge_internal(&conn, m, merge.id).is_err());
    assert_eq!(speakers_of(&conn, m), before);
    assert_eq!(speaker_merges(&conn, m).unwrap().len(), 1);
    assert_eq!(speaker_count_of(&conn, m), 1);
}

#[test]
fn merge_undo_keeps_a_meeting_only_alias_until_an_explicit_global_rename() {
    let conn = crate::app::test_support::meetings_db();
    conn.execute("INSERT INTO speaker_vault (id,name,created_at,last_seen) VALUES ('person_alice','Alice','2026-10-19','2026-10-19')", []).unwrap();
    let m = meeting_with(&conn, &[turn("person_alice", "Alice", 1, 0), turn("b", "B", 1, 2500)]);
    rename_speaker_internal(&conn, m, "person_alice", "Presenter", false).unwrap();
    let merge = merge_speakers_internal(&conn, m, "person_alice", "b").unwrap();
    assert_eq!(speaker_merges(&conn, m).unwrap()[0].from_speaker_name, "Presenter");
    undo_merge_internal(&conn, m, merge.id).unwrap();
    assert_eq!(speakers_of(&conn, m)[0].1, "Presenter");
    let merge = merge_speakers_internal(&conn, m, "person_alice", "b").unwrap();
    rename_vault_speaker_internal(&conn, "person_alice", "Alicia").unwrap();
    undo_merge_internal(&conn, m, merge.id).unwrap();
    assert_eq!(speakers_of(&conn, m)[0].1, "Alicia");
}

#[test]
fn failed_undo_snapshot_rename_rolls_back_the_vault_and_visible_names() {
    let conn = crate::app::test_support::meetings_db();
    conn.execute("INSERT INTO speaker_vault (id,name,created_at,last_seen) VALUES ('person_alice','Alice','2026-10-19','2026-10-19')", []).unwrap();
    let m = meeting_with(&conn, &[turn("person_alice", "Alice", 1, 0), turn("b", "B", 1, 2500)]);
    let other = meeting_with(&conn, &[turn("person_alice", "Alice", 1, 0)]);
    let merge = merge_speakers_internal(&conn, m, "person_alice", "b").unwrap();
    conn.execute_batch("CREATE TRIGGER reject_snapshot BEFORE UPDATE ON meeting_speaker_merges BEGIN SELECT RAISE(ABORT, 'blocked'); END;").unwrap();
    assert!(rename_vault_speaker_internal(&conn, "person_alice", "Alicia").is_err());
    assert_eq!(vault_rows(&conn)[0].1, "Alice");
    assert_eq!(speakers_of(&conn, other)[0].1, "Alice");
    undo_merge_internal(&conn, m, merge.id).unwrap();
    assert_eq!(speakers_of(&conn, m)[0].1, "Alice");
}

#[test]
fn merging_a_speaker_into_itself_or_a_missing_one_fails() {
    let conn = crate::app::test_support::meetings_db();
    let m = meeting_with(&conn, &[turn("speaker_remote_1", "Speaker 1", 1, 0)]);
    assert!(merge_speakers_internal(&conn, m, "speaker_remote_1", "speaker_remote_1").is_err());
    assert!(merge_speakers_internal(&conn, m, "speaker_remote_9", "speaker_remote_1").is_err());
    assert!(merge_speakers_internal(&conn, m, "speaker_remote_1", "speaker_remote_9").is_err());
    assert!(speaker_merges(&conn, m).unwrap().is_empty());
}

#[test]
fn deleting_a_meeting_removes_its_merges() {
    let conn = crate::app::test_support::meetings_db();
    let m = meeting_with(
        &conn,
        &[
            turn("speaker_remote_1", "Speaker 1", 1, 0),
            turn("speaker_remote_2", "Speaker 2", 1, 2500),
        ],
    );
    merge_speakers_internal(&conn, m, "speaker_remote_2", "speaker_remote_1").unwrap();
    delete_meeting_internal(&conn, m).unwrap();
    let left: i64 = conn
        .query_row("SELECT COUNT(*) FROM meeting_speaker_merges", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 0);
}

#[test]
fn ipc_lock_merge_undo_restores_speaker_ids() {
    let conn = crate::app::test_support::meetings_db();
    let meeting = meeting_with(
        &conn,
        &[
            turn("speaker_remote_1", "Speaker 1", 1, 0),
            turn("speaker_remote_2", "Speaker 2", 1, 2500),
        ],
    );
    let ids = |conn: &Connection, meeting: i64| -> Vec<String> {
        speakers_of(conn, meeting).into_iter().map(|row| row.0).collect()
    };
    let before = ids(&conn, meeting);
    assert_eq!(
        before,
        vec!["speaker_remote_1".to_string(), "speaker_remote_2".to_string()]
    );
    let merge = merge_speakers_internal(&conn, meeting, "speaker_remote_2", "speaker_remote_1").unwrap();
    assert_eq!(
        ids(&conn, meeting),
        vec!["speaker_remote_1".to_string(), "speaker_remote_1".to_string()]
    );
    undo_merge_internal(&conn, meeting, merge.id).unwrap();
    assert_eq!(ids(&conn, meeting), before);
}

/// UI-2: the list counts real speakers like the detail does. Background noise
/// is no person, merges and their undo update the count, and a count stored by
/// an older version (with the noise speaker, or before a merge) is corrected
/// when read, without a migration.
#[test]
fn the_list_counts_real_speakers_like_the_detail() {
    let conn = crate::app::test_support::meetings_db();
    let listed = |conn: &Connection, m: i64| {
        list_meetings_in(conn, None, None, None, None, None)
            .unwrap()
            .into_iter()
            .find(|r| r.id == m)
            .unwrap()
            .speaker_count
    };
    let m = meeting_with(
        &conn,
        &[
            turn("speaker_you", "You", 0, 0),
            turn("speaker_remote_1", "Speaker 1", 1, 1000),
            turn("speaker_remote_2", "Speaker 2", 1, 2000),
            turn("background", "Background noise", 1, 3000),
        ],
    );
    assert_eq!(speaker_count_of(&conn, m), 3, "stored without the noise speaker");
    assert_eq!(listed(&conn, m), 3);

    // Noise put into "Background noise" by a merge: one person fewer; undo restores it.
    let merge = merge_speakers_internal(&conn, m, "speaker_remote_2", "background").unwrap();
    assert_eq!((speaker_count_of(&conn, m), listed(&conn, m)), (2, 2));
    assert_eq!(super::persist::read_meeting_header(&conn, m).unwrap().speaker_count, 2);
    undo_merge_internal(&conn, m, merge.id).unwrap();
    assert_eq!((speaker_count_of(&conn, m), listed(&conn, m)), (3, 3));

    // An older version stored 4 (noise counted): list and detail header say 3.
    conn.execute("UPDATE meetings SET speaker_count = 4 WHERE id = ?1", [m])
        .unwrap();
    assert_eq!(listed(&conn, m), 3);
    assert_eq!(super::persist::read_meeting_header(&conn, m).unwrap().speaker_count, 3);

    // A meeting without turns keeps its stored count.
    let empty = meeting_with(&conn, &[]);
    assert_eq!(listed(&conn, empty), speaker_count_of(&conn, empty));
}
