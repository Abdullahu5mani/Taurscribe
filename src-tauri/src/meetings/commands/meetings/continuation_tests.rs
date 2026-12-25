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

#[test]
fn continuation_preserves_review_and_adds_only_new_suggestions() {
    let conn = crate::app::test_support::meetings_db();
    let mut old = turn("speaker_you", "You", 0, 0);
    old.text = "I will send the proposal tomorrow.".into();
    let id = meeting_with(&conn, std::slice::from_ref(&old));
    let actions = vec![ActionItem {
        id: "action_1".into(),
        task: "Send proposal".into(),
        assignee: "Alice".into(),
        status: "done".into(),
        evidence: None,
    }];
    save_meeting_review_internal(
        &conn,
        id,
        "Approved title",
        "Planning",
        &["Approved summary".into()],
        &actions,
        &[],
    )
    .unwrap();
    let mut new = turn("speaker_you", "You", 0, 7000);
    new.text = "I will review the design tomorrow.".into();
    replace_meeting_content(&conn, id, 10000, None, "Continued speech", &[old, new]).unwrap();
    let (title, category, summary, saved_actions): (String, String, String, String) = conn
        .query_row(
            "SELECT title, category, summary, action_items FROM meetings WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(title, "Approved title");
    assert_eq!(category, "Planning");
    let summary: Vec<String> = serde_json::from_str(&summary).unwrap();
    assert_eq!(summary[0], "Approved summary");
    assert_eq!(summary.len(), 2);
    let saved: Vec<ActionItem> = serde_json::from_str(&saved_actions).unwrap();
    assert_eq!(saved.len(), 1, "Continuation must not add phrase-matched tasks");
    assert_eq!(saved[0], actions[0]);
}

#[test]
fn unreviewed_continuation_updates_generated_notes() {
    let conn = crate::app::test_support::meetings_db();
    let old = turn("speaker_you", "You", 0, 0);
    let id = meeting_with(&conn, std::slice::from_ref(&old));
    let mut new = turn("speaker_you", "You", 0, 7000);
    new.text = "I will fix the backend bug tomorrow.".into();
    replace_meeting_content(&conn, id, 10000, None, "Continued speech", &[old, new]).unwrap();
    let (category, reviewed): (String, bool) = conn
        .query_row("SELECT category, reviewed FROM meetings WHERE id=?1", [id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(category, "Engineering");
    assert!(!reviewed);
}

fn content_state(
    conn: &Connection,
    id: i64,
) -> (i64, i64, Option<String>, String, String, String, String, String, bool) {
    conn.query_row(
        "SELECT duration_ms, parts, audio_path, transcript_raw, title, summary, action_items, category, reviewed FROM meetings WHERE id=?1",
        [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)),
    ).unwrap()
}

#[test]
fn failed_continuation_turn_insert_preserves_entire_meeting_and_audio() {
    let dir = std::env::temp_dir().join(format!("ts_continue_failure_{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths: Vec<_> = ["old.webm", "old_clip.wav", "new.webm", "new_clip.wav"]
        .iter()
        .map(|name| dir.join(name))
        .collect();
    for path in &paths {
        std::fs::write(path, b"retained audio").unwrap();
    }
    let conn = crate::app::test_support::meetings_db();
    let mut old = turn("speaker_you", "You", 0, 0);
    old.snippet_path = Some(paths[1].to_string_lossy().into_owned());
    let id = insert_meeting(
        &conn,
        &NewMeeting {
            title: "Reviewed",
            platform: "meet",
            app_name: "Chrome",
            duration_ms: 6000,
            audio_path: Some(&paths[0].to_string_lossy()),
            transcript_raw: "Original speech",
            turns: std::slice::from_ref(&old),
            ..Default::default()
        },
    )
    .unwrap();
    save_meeting_review_internal(&conn, id, "Approved", "Planning", &["Approved note".into()], &[], &[]).unwrap();
    let before = content_state(&conn, id);
    let before_turns = stored_turns(&conn, id);
    let mut new = turn("speaker_remote_1", "Guest", 1, 6000);
    new.text = "reject".into();
    new.snippet_path = Some(paths[3].to_string_lossy().into_owned());
    conn.execute_batch("CREATE TRIGGER reject_continuation BEFORE INSERT ON meeting_turns WHEN NEW.text='reject' BEGIN SELECT RAISE(ABORT, 'injected failure'); END;").unwrap();

    assert!(replace_meeting_content(
        &conn,
        id,
        10000,
        Some(&paths[2].to_string_lossy()),
        "New speech",
        &[old, new]
    )
    .is_err());
    assert_eq!(content_state(&conn, id), before);
    assert_eq!(stored_turns(&conn, id), before_turns);
    for path in &paths {
        assert_eq!(std::fs::read(path).unwrap(), b"retained audio");
    }
    // Retrying after the failure must work on the same connection.
    conn.execute_batch("DROP TRIGGER reject_continuation;").unwrap();
    replace_meeting_content(
        &conn,
        id,
        10000,
        Some(&paths[2].to_string_lossy()),
        "Retried speech",
        &[],
    )
    .unwrap();
    assert!(!paths[0].exists());
    assert!(!paths[1].exists());
    assert!(paths[2].exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn invalid_review_json_blocks_continuation_without_erasing_saved_work() {
    for column in ["summary", "action_items"] {
        let conn = crate::app::test_support::meetings_db();
        let old = turn("speaker_you", "You", 0, 0);
        let id = meeting_with(&conn, std::slice::from_ref(&old));
        conn.execute(
            &format!("UPDATE meetings SET reviewed=1, {column}='invalid JSON' WHERE id=?1"),
            [id],
        )
        .unwrap();
        let before = content_state(&conn, id);
        let before_turns = stored_turns(&conn, id);
        assert!(replace_meeting_content(&conn, id, 10000, None, "New speech", &[old]).is_err());
        assert_eq!(content_state(&conn, id), before, "{column}");
        assert_eq!(stored_turns(&conn, id), before_turns);
    }
}

#[test]
fn continuation_keeps_deleted_tasks_deleted_and_includes_exact_boundary() {
    let conn = crate::app::test_support::meetings_db();
    let mut old = turn("speaker_you", "You", 0, 0);
    old.text = "I will send the proposal tomorrow.".into();
    let id = meeting_with(&conn, std::slice::from_ref(&old));
    save_meeting_review_internal(&conn, id, "Approved", "Planning", &[], &[], &[]).unwrap();
    let mut new = turn("speaker_you", "You", 0, 6000);
    new.text = "I will review the design tomorrow.".into();
    replace_meeting_content(&conn, id, 10000, None, "Continued speech", &[old.clone(), new.clone()]).unwrap();
    let actions: Vec<ActionItem> = serde_json::from_str(&content_state(&conn, id).6).unwrap();
    assert!(actions.is_empty(), "New actions require NuExtract draft review");
    // A subsequent part with no new task must preserve the exact action,
    // including its stable ID, instead of resurrecting the deleted proposal.
    replace_meeting_content(&conn, id, 14000, None, "Continued speech", &[old, new]).unwrap();
    let after: Vec<ActionItem> = serde_json::from_str(&content_state(&conn, id).6).unwrap();
    assert_eq!(after, actions);
}

fn you(start_ms: u64, end_ms: u64, text: &str) -> DiarizedTurn {
    DiarizedTurn {
        speaker_id: "you".into(),
        speaker_name: "You".into(),
        start_ms,
        end_ms,
        channel: 0,
        text: text.into(),
        snippet_path: None,
        candidate_snippets: Vec::new(),
        current_snippet_idx: 0,
    }
}

fn scratch(label: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("taurscribe-{label}-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn saved(conn: &Connection, audio: &str) -> i64 {
    insert_meeting(
        conn,
        &NewMeeting {
            title: "Standup",
            platform: "meet",
            app_name: "Chrome",
            url: "https://meet.google.com/abc",
            duration_ms: 60_000,
            audio_path: Some(audio),
            transcript_raw: "part one",
            turns: &[you(0, 60_000, "part one")],
            ..Default::default()
        },
    )
    .unwrap()
}

/// New audio recorded for an archived meeting shows it in the list again.
#[test]
fn continuing_an_archived_meeting_brings_it_back_to_the_list() {
    let conn = crate::app::test_support::meetings_db();
    let dir = scratch("archived-continuation");
    let old = dir.join("part1.webm");
    std::fs::write(&old, b"old playback").unwrap();
    let id = saved(&conn, &old.to_string_lossy());
    set_meeting_archived_in(&conn, id, true).unwrap();
    let joined = dir.join("joined.wav").to_string_lossy().into_owned();
    replace_meeting_content(
        &conn,
        id,
        121_000,
        Some(&joined),
        "part one part two",
        &[you(0, 60_000, "part one"), you(61_000, 121_000, "part two")],
    )
    .unwrap();
    let archived: bool = conn
        .query_row("SELECT archived FROM meetings WHERE id=?1", [id], |r| r.get(0))
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        !archived,
        "the continued meeting (with the new recording) is still archived"
    );
}

/// A recorded call's working copy left by quitting mid-processing is
/// removed; a copy any meeting uses (even under an old folder), other
/// files, and recent copies are not.
#[test]
fn only_unreferenced_old_meeting_working_copies_are_swept() {
    let conn = crate::app::test_support::meetings_db();
    let dir = scratch("orphan-meeting-copy");
    let orphan = dir.join(format!("meeting_1700000000000_{:032x}.wav", 7u128));
    let used_name = format!("meeting_1700000000001_{:032x}.wav", 8u128);
    let used = dir.join(&used_name);
    // A meeting row whose stored folder is stale (moved storage).
    saved(&conn, &format!("/old/storage/meetings/audio/{used_name}"));
    let legacy = dir.join("meeting_1700000000002.wav");
    let import = dir.join("import_1700000000003.wav");
    let playback = dir.join(format!("meeting_1700000000004_{:032x}.webm", 9u128));
    for file in [&orphan, &used, &legacy, &import, &playback] {
        std::fs::write(file, vec![0u8; 4096]).unwrap();
    }
    // Too recent for a one-day grace period: nothing goes.
    assert_eq!(
        remove_orphaned_meeting_audio(&conn, &dir, std::time::Duration::from_secs(24 * 60 * 60)),
        0
    );
    assert!(orphan.exists());
    let freed = remove_orphaned_meeting_audio(&conn, &dir, std::time::Duration::ZERO);
    let remaining = [&used, &legacy, &import, &playback].map(|f| f.exists());
    let orphan_left = orphan.exists();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!orphan_left, "orphaned meeting copy was left on disk");
    assert_eq!(freed, 4096);
    assert_eq!(
        remaining, [true; 4],
        "a referenced or differently named file was removed"
    );
}

#[test]
fn working_copy_names_match_only_the_recorded_call_pattern() {
    assert!(is_meeting_working_copy_name(&format!(
        "meeting_1700000000000_{:032x}.wav",
        1u128
    )));
    for name in [
        "meeting_1700000000000.wav",
        "meeting_1700000000000_ABCDEF0123456789abcdef0123456789.wav",
        "meeting_x_00000000000000000000000000000001.wav",
        "meeting_1700000000000_00000000000000000000000000000001.wav.open",
        "recovered_meeting_1700000000000_00000000000000000000000000000001.wav",
    ] {
        assert!(!is_meeting_working_copy_name(name), "{name}");
    }
}

/// Deleting a meeting removes its tags through ON DELETE CASCADE. Bundled
/// SQLite turns foreign keys on by default (SQLITE_DEFAULT_FOREIGN_KEYS=1);
/// this keeps it that way.
#[test]
fn deleting_a_meeting_removes_its_tags() {
    let dir = scratch("tags-cascade");
    let conn = crate::library::db::open_app_db(&dir.join("test.db")).unwrap();
    let id = saved(&conn, &dir.join("a.webm").to_string_lossy());
    save_tags_in(&conn, id, vec!["client".into()]).unwrap();
    // The same statement delete_meeting_internal uses for the meeting row;
    // it issues no DELETE for meeting_tags.
    conn.execute("DELETE FROM meetings WHERE id = ?1", params![id]).unwrap();
    let tags: i64 = conn
        .query_row("SELECT COUNT(*) FROM meeting_tags WHERE meeting_id=?1", [id], |r| {
            r.get(0)
        })
        .unwrap();
    let fk: i64 = conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0)).unwrap();
    drop(conn);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(tags, 0, "orphaned tag rows remain (PRAGMA foreign_keys = {fk})");
}

#[test]
fn continuing_a_call_keeps_a_summary_the_user_saved() {
    let conn = crate::app::test_support::meetings_db();
    let mut old = turn("speaker_you", "You", 0, 0);
    old.text = "I will send the proposal tomorrow.".into();
    let id = meeting_with(&conn, std::slice::from_ref(&old));
    super::super::meeting_actions::save_summary_in(&conn, id, &["Ana sends the deck.".into()]).unwrap();
    let mut new = turn("speaker_you", "You", 0, 7000);
    new.text = "I will review the design tomorrow.".into();
    replace_meeting_content(&conn, id, 10000, None, "Continued speech", &[old, new]).unwrap();
    let summary: String = conn
        .query_row("SELECT summary FROM meetings WHERE id=?1", [id], |r| r.get(0))
        .unwrap();
    let summary: Vec<String> = serde_json::from_str(&summary).unwrap();
    assert_eq!(summary[0], "Ana sends the deck.");
}
