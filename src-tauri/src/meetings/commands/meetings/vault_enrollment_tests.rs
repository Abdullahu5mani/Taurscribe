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

pub(crate) fn vault_rows(conn: &Connection) -> Vec<(String, String, i64)> {
    let mut stmt = conn
        .prepare("SELECT id, name, meeting_count FROM speaker_vault ORDER BY created_at")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn a_vault_rename_cannot_create_a_namesake_and_does_not_count_as_seen() {
    let conn = crate::app::test_support::meetings_db();
    conn.execute("INSERT INTO speaker_vault (id,name,created_at,last_seen) VALUES ('person_alice','Alice','2026-10-01','2026-10-01'),('person_bob','Bob','2026-10-01','2026-10-02')", []).unwrap();
    assert!(rename_vault_speaker_internal(&conn, "person_bob", "alice").is_err());
    let name: String = conn
        .query_row("SELECT name FROM speaker_vault WHERE id='person_bob'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(name, "Bob");
    // A different spelling of one's own name is fine, and is not an appearance.
    rename_vault_speaker_internal(&conn, "person_alice", "ALICE").unwrap();
    let (name, seen): (String, String) = conn
        .query_row(
            "SELECT name, last_seen FROM speaker_vault WHERE id='person_alice'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((name.as_str(), seen.as_str()), ("ALICE", "2026-10-01"));
}

#[test]
fn naming_a_caller_enrolls_a_person_and_links_the_meeting() {
    let conn = crate::app::test_support::meetings_db();
    let m = meeting_with(
        &conn,
        &[
            turn("speaker_you", "You", 0, 0),
            turn("speaker_remote_1", "Remote Participant", 1, 2500),
        ],
    );

    rename_speaker_internal(&conn, m, "speaker_remote_1", "Alice", true).unwrap();

    let vault = vault_rows(&conn);
    assert_eq!(vault.len(), 1);
    assert!(
        vault[0].0.starts_with("person_"),
        "vault ids are permanent, not per-meeting labels"
    );
    assert_eq!((vault[0].1.as_str(), vault[0].2), ("Alice", 1));
    let linked: String = conn
        .query_row(
            "SELECT speaker_id FROM meeting_turns WHERE meeting_id = ?1 AND channel = 1",
            params![m],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(linked, vault[0].0);
}

#[test]
fn same_name_in_another_meeting_links_to_the_same_person() {
    let conn = crate::app::test_support::meetings_db();
    let a = meeting_with(&conn, &[turn("speaker_remote_1", "Remote Participant", 1, 0)]);
    let b = meeting_with(&conn, &[turn("speaker_remote_1", "Remote Participant", 1, 0)]);
    rename_speaker_internal(&conn, a, "speaker_remote_1", "Alice", true).unwrap();
    rename_speaker_internal(&conn, b, "speaker_remote_1", "alice", true).unwrap();

    let vault = vault_rows(&conn);
    assert_eq!(vault.len(), 1, "no duplicate person for the same name");
    assert_eq!(vault[0].2, 2);
}

#[test]
fn different_callers_with_the_same_per_meeting_label_stay_separate() {
    // Every meeting labels its first caller speaker_remote_1; that label must
    // never merge different people.
    let conn = crate::app::test_support::meetings_db();
    let a = meeting_with(&conn, &[turn("speaker_remote_1", "Remote Participant", 1, 0)]);
    let b = meeting_with(&conn, &[turn("speaker_remote_1", "Remote Participant", 1, 0)]);
    rename_speaker_internal(&conn, a, "speaker_remote_1", "Alice", true).unwrap();
    rename_speaker_internal(&conn, b, "speaker_remote_1", "Bob", true).unwrap();

    let names: Vec<String> = vault_rows(&conn).into_iter().map(|v| v.1).collect();
    assert_eq!(names, vec!["Alice".to_string(), "Bob".to_string()]);
}

#[test]
fn a_recognized_person_counts_once_per_meeting() {
    let conn = crate::app::test_support::meetings_db();
    let a = meeting_with(&conn, &[turn("speaker_remote_1", "Remote Participant", 1, 0)]);
    rename_speaker_internal(&conn, a, "speaker_remote_1", "Alice", true).unwrap();
    let alice = vault_rows(&conn)[0].0.clone();

    // Next meeting: the diarizer recognized Alice in three turns.
    meeting_with(
        &conn,
        &[
            turn(&alice, "Alice", 1, 0),
            turn(&alice, "Alice", 1, 3000),
            turn(&alice, "Alice", 1, 6000),
        ],
    );
    assert_eq!(vault_rows(&conn)[0].2, 2);
}

#[test]
fn meeting_rename_updates_all_linked_turns_and_rolls_back_any_failure() {
    let conn = crate::app::test_support::meetings_db();
    let first = meeting_with(&conn, &[turn("remote", "Speaker 1", 1, 0)]);
    rename_speaker_internal(&conn, first, "remote", "Alice", true).unwrap();
    let person = vault_rows(&conn)[0].0.clone();
    let second = meeting_with(&conn, &[turn(&person, "Alice", 1, 0)]);
    rename_speaker_internal(&conn, first, &person, "Alicia", true).unwrap();
    assert_eq!(speakers_of(&conn, first)[0].1, "Alicia");
    assert_eq!(speakers_of(&conn, second)[0].1, "Alicia");
    assert_eq!(vault_rows(&conn)[0].1, "Alicia");
    conn.execute_batch("CREATE TRIGGER reject_person_name BEFORE UPDATE OF name ON speaker_vault BEGIN SELECT RAISE(ABORT,'blocked'); END;").unwrap();
    assert!(rename_speaker_internal(&conn, first, &person, "Lost name", true).is_err());
    assert_eq!(speakers_of(&conn, first)[0].1, "Alicia");
    assert_eq!(vault_rows(&conn)[0].1, "Alicia");
    conn.execute_batch("DROP TRIGGER reject_person_name;").unwrap();
    conn.execute_batch(&format!("CREATE TRIGGER reject_linked_name BEFORE UPDATE OF speaker_name ON meeting_turns WHEN NEW.meeting_id={second} BEGIN SELECT RAISE(ABORT,'blocked'); END;")).unwrap();
    assert!(rename_speaker_internal(&conn, first, &person, "Other lost name", true).is_err());
    assert_eq!(speakers_of(&conn, first)[0].1, "Alicia");
    assert_eq!(speakers_of(&conn, second)[0].1, "Alicia");
    assert_eq!(vault_rows(&conn)[0].1, "Alicia");
}

#[test]
fn linking_two_groups_to_one_person_recounts_speakers_without_counting_the_meeting_twice() {
    let conn = crate::app::test_support::meetings_db();
    let id = meeting_with(
        &conn,
        &[turn("one", "Speaker 1", 1, 0), turn("two", "Speaker 2", 1, 3000)],
    );
    rename_speaker_internal(&conn, id, "one", "Alice", true).unwrap();
    rename_speaker_internal(&conn, id, "two", "Alice", true).unwrap();
    assert_eq!(speaker_count_of(&conn, id), 1);
    assert_eq!(vault_rows(&conn).len(), 1);
    assert_eq!(vault_rows(&conn)[0].2, 1);
    assert_eq!(speakers_of(&conn, id)[0].0, speakers_of(&conn, id)[1].0);
}

#[test]
fn vault_rename_updates_all_linked_meetings() {
    let conn = crate::app::test_support::meetings_db();
    let meeting_id = meeting_with(&conn, &[turn("speaker_remote_1", "Remote Participant", 1, 0)]);
    rename_speaker_internal(&conn, meeting_id, "speaker_remote_1", "Alice", true).unwrap();
    let person_id = vault_rows(&conn)[0].0.clone();
    meeting_with(&conn, &[turn(&person_id, "Alice", 1, 0)]);

    rename_vault_speaker_internal(&conn, &person_id, "Alicia").unwrap();
    assert_eq!(vault_rows(&conn)[0].1, "Alicia");
    let old_names: i64 = conn
        .query_row(
            "SELECT count(*) FROM meeting_turns WHERE speaker_id = ?1 AND speaker_name != 'Alicia'",
            params![person_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(old_names, 0);
}

#[test]
fn deleting_meeting_keeps_vault_referenced_clip() {
    let dir = std::env::temp_dir().join(format!("taurscribe_vault_clip_{}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    let kept = dir.join("kept.wav");
    let removed = dir.join("removed.wav");
    std::fs::write(&kept, b"clip").unwrap();
    std::fs::write(&removed, b"clip").unwrap();
    let conn = crate::app::test_support::meetings_db();
    let mut speaker = turn("speaker_remote_1", "Alice", 1, 0);
    speaker.snippet_path = Some(kept.to_string_lossy().to_string());
    speaker.candidate_snippets = vec![
        kept.to_string_lossy().to_string(),
        removed.to_string_lossy().to_string(),
    ];
    let meeting_id = meeting_with(&conn, &[speaker]);
    conn.execute("INSERT INTO speaker_vault (id, name, created_at, last_seen, snippet_path) VALUES ('person_1', 'Alice', '', '', ?1)", params![kept.to_string_lossy()]).unwrap();

    delete_meeting_internal(&conn, meeting_id).unwrap();
    assert!(kept.exists());
    assert!(!removed.exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn the_local_user_is_never_enrolled() {
    let conn = crate::app::test_support::meetings_db();
    let m = meeting_with(&conn, &[turn("speaker_you", "You", 0, 0)]);
    rename_speaker_internal(&conn, m, "speaker_you", "Abdullah", true).unwrap();
    assert!(vault_rows(&conn).is_empty());
}

#[test]
fn voiceprints_are_averaged_not_overwritten() {
    let a = vec![1.0f32, 0.0];
    let b = vec![0.0f32, 1.0];
    let mean = average_embedding(&a, 1, &b);
    assert!(
        (mean[0] - mean[1]).abs() < 1e-6,
        "one old + one new sample weigh equally"
    );
    let mean3 = average_embedding(&a, 3, &b);
    assert!(mean3[0] > mean3[1], "three earlier samples outweigh one new one");
}

#[test]
fn ipc_lock_rename_stays_in_one_meeting() {
    let conn = crate::app::test_support::meetings_db();
    let first = meeting_with(&conn, &[turn("speaker_remote_1", "Speaker 1", 1, 0)]);
    let second = meeting_with(&conn, &[turn("speaker_remote_1", "Speaker 1", 1, 0)]);
    rename_speaker_internal(&conn, first, "speaker_remote_1", "Ada", false).unwrap();
    assert_eq!(
        speakers_of(&conn, first),
        vec![("speaker_remote_1".into(), "Ada".into(), 1)]
    );
    assert_eq!(
        speakers_of(&conn, second),
        vec![("speaker_remote_1".into(), "Speaker 1".into(), 1)]
    );
}

#[test]
fn a_wrongly_matched_speaker_can_be_given_someone_elses_name() {
    let conn = crate::app::test_support::meetings_db();
    let first = meeting_with(&conn, &[turn("one", "Speaker 1", 1, 0)]);
    rename_speaker_internal(&conn, first, "one", "Dana", true).unwrap();
    let second = meeting_with(&conn, &[turn("two", "Speaker 1", 1, 0)]);
    rename_speaker_internal(&conn, second, "two", "Ben", true).unwrap();
    let id_of = |name: &str| vault_rows(&conn).into_iter().find(|p| p.1 == name).unwrap().0;
    let (dana, ben) = (id_of("Dana"), id_of("Ben"));
    // The app took Ben for Dana in a third meeting; the user corrects it.
    let third = meeting_with(&conn, &[turn(&dana, "Dana", 1, 0)]);
    rename_speaker_internal(&conn, third, &dana, "ben", true).unwrap();
    assert_eq!(speakers_of(&conn, third)[0], (ben, "Ben".to_string(), 1));
    assert_eq!(speakers_of(&conn, first)[0], (dana, "Dana".to_string(), 1));
    assert_eq!(vault_rows(&conn).len(), 2);
}

#[test]
fn names_that_differ_only_in_an_accented_capital_are_one_person() {
    let conn = crate::app::test_support::meetings_db();
    let first = meeting_with(&conn, &[turn("speaker_remote_1", "Speaker 1", 1, 0)]);
    let second = meeting_with(&conn, &[turn("speaker_remote_1", "Speaker 1", 1, 0)]);
    rename_speaker_internal(&conn, first, "speaker_remote_1", "Émile Zola", true).unwrap();
    rename_speaker_internal(&conn, second, "speaker_remote_1", "émile zola", true).unwrap();
    let people: Vec<String> = conn
        .prepare("SELECT name FROM speaker_vault ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(people, ["Émile Zola"], "one person became two");

    // The vault refuses a namesake however its capitals are written.
    conn.execute(
        "INSERT INTO speaker_vault (id, name, created_at, last_seen) VALUES ('p_other', 'Zoë', '', '')",
        [],
    )
    .unwrap();
    assert!(rename_vault_speaker_internal(&conn, "p_other", "ÉMILE ZOLA").is_err());
    // Changing only the capitals of your own name is still allowed.
    rename_vault_speaker_internal(&conn, "p_other", "ZOË").unwrap();
}
