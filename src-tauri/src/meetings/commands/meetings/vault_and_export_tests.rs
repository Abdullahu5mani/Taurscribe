use super::*;
use crate::meetings::meeting_summary::ActionItem;

fn scratch(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ts_vault_{label}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn vault_with(conn: &Connection, current: Option<&str>, candidates: &[&str]) {
    conn.execute(
        "INSERT INTO speaker_vault (id, name, created_at, last_seen, snippet_path, candidate_snippets) VALUES ('p1', 'Alice', '', '', ?1, ?2)",
        params![current, serde_json::to_string(candidates).unwrap()],
    )
    .unwrap();
}

#[test]
fn cycling_a_vault_sample_moves_to_the_next_clip_and_wraps() {
    let dir = scratch("cycle");
    let clips: Vec<String> = (0..3)
        .map(|i| {
            let p = dir.join(format!("c{i}.wav"));
            std::fs::write(&p, b"RIFF").unwrap();
            p.to_string_lossy().into_owned()
        })
        .collect();
    let conn = crate::app::test_support::meetings_db();
    vault_with(
        &conn,
        Some(&clips[0]),
        &clips.iter().map(String::as_str).collect::<Vec<_>>(),
    );

    assert_eq!(cycle_vault_snippet_in(&conn, "p1").unwrap(), (clips[1].clone(), 1));
    assert_eq!(cycle_vault_snippet_in(&conn, "p1").unwrap(), (clips[2].clone(), 2));
    assert_eq!(
        cycle_vault_snippet_in(&conn, "p1").unwrap(),
        (clips[0].clone(), 0),
        "wraps around"
    );
    let saved: String = conn
        .query_row("SELECT snippet_path FROM speaker_vault WHERE id='p1'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(saved, clips[0], "the choice is saved");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn deleted_clips_are_skipped_and_a_lone_clip_says_there_is_nothing_else() {
    let dir = scratch("skip");
    let keep = dir.join("keep.wav");
    let other = dir.join("other.wav");
    std::fs::write(&keep, b"RIFF").unwrap();
    std::fs::write(&other, b"RIFF").unwrap();
    let gone = dir.join("deleted.wav");
    let (keep, other, gone) = (
        keep.to_string_lossy().into_owned(),
        other.to_string_lossy().into_owned(),
        gone.to_string_lossy().into_owned(),
    );
    let conn = crate::app::test_support::meetings_db();
    vault_with(&conn, Some(&keep), &[&keep, &gone, &other]);
    assert_eq!(
        cycle_vault_snippet_in(&conn, "p1").unwrap().0,
        other,
        "the deleted clip is skipped"
    );

    std::fs::remove_file(&keep).unwrap();
    assert!(cycle_vault_snippet_in(&conn, "p1")
        .unwrap_err()
        .contains("No other voice samples"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cycling_with_no_samples_or_an_unknown_person_is_an_error_not_a_panic() {
    let conn = crate::app::test_support::meetings_db();
    assert!(cycle_vault_snippet_in(&conn, "nobody")
        .unwrap_err()
        .contains("not found"));
    vault_with(&conn, None, &[]);
    assert!(cycle_vault_snippet_in(&conn, "p1").is_err());
    conn.execute(
        "UPDATE speaker_vault SET candidate_snippets = 'not json' WHERE id = 'p1'",
        [],
    )
    .unwrap();
    assert!(cycle_vault_snippet_in(&conn, "p1").is_err());
}

#[test]
fn cycling_a_speakers_clip_skips_missing_files_and_updates_all_their_turns() {
    let dir = scratch("cycle-turns");
    let clip = |name: &str, exists: bool| {
        let path = dir.join(name);
        if exists {
            std::fs::write(&path, b"RIFF").unwrap();
        }
        path.to_string_lossy().into_owned()
    };
    let (a, gone, c) = (clip("a.wav", true), clip("gone.wav", false), clip("c.wav", true));
    let conn = crate::app::test_support::meetings_db();
    conn.execute(
        "INSERT INTO meetings (session_id, title, platform, app_name, url, created_at, duration_ms, transcript_raw, category) VALUES ('s', 't', 'p', 'a', '', '2026-11-01T10:00:00+00:00', 9000, '', 'General')",
        [],
    )
    .unwrap();
    let meeting = conn.last_insert_rowid();
    let candidates = serde_json::to_string(&[&a, &gone, &c]).unwrap();
    for start in [0, 4000] {
        conn.execute(
            "INSERT INTO meeting_turns (meeting_id, speaker_id, speaker_name, start_ms, end_ms, channel, text, snippet_path, candidate_snippets, current_snippet_idx) VALUES (?1, 'sam', 'Sam', ?2, ?3, 0, 'hi', ?4, ?5, 0)",
            params![meeting, start, start + 1000, a, candidates],
        )
        .unwrap();
    }
    assert_eq!(
        cycle_speaker_turn_snippet_in(&conn, meeting, "sam").unwrap(),
        (c.clone(), 2)
    );
    let shown: Vec<String> = conn
        .prepare("SELECT snippet_path FROM meeting_turns WHERE meeting_id = ?1")
        .unwrap()
        .query_map([meeting], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(shown, [c.clone(), c]);
    // Back to the first existing clip, still skipping the missing one.
    assert_eq!(cycle_speaker_turn_snippet_in(&conn, meeting, "sam").unwrap(), (a, 0));
    assert!(cycle_speaker_turn_snippet_in(&conn, meeting, "nobody").is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_current_clip_missing_from_the_list_starts_at_the_first_existing_one() {
    let dir = scratch("first");
    let a = dir.join("a.wav");
    std::fs::write(&a, b"RIFF").unwrap();
    let a = a.to_string_lossy().into_owned();
    assert_eq!(
        next_existing_snippet(std::slice::from_ref(&a), Some("/elsewhere/old.wav")),
        Some((a.clone(), 0))
    );
    assert_eq!(next_existing_snippet(std::slice::from_ref(&a), None), Some((a, 0)));
    let _ = std::fs::remove_dir_all(&dir);
}

fn sample_meeting() -> MeetingDetailRecord {
    let turn = |name: &str, start_ms: u64, text: &str| crate::meetings::diarization::DiarizedTurn {
        speaker_id: name.to_lowercase(),
        speaker_name: name.into(),
        start_ms,
        end_ms: start_ms + 1000,
        channel: 0,
        text: text.into(),
        snippet_path: None,
        candidate_snippets: Vec::new(),
        current_snippet_idx: 0,
    };
    MeetingDetailRecord {
        origin_device: None,
        word_timings: vec![],
        turn_ids: vec![],
        transcription_model: None,
        id: 7,
        session_id: "s".into(),
        title: "Budget review".into(),
        platform: "In person".into(),
        app_name: "".into(),
        url: "".into(),
        created_at: "2026-10-07T12:00:00Z".into(),
        duration_ms: 3_725_000,
        audio_path: None,
        transcript_raw: "".into(),
        summary: vec!["Budget approved".into()],
        action_items: vec![
            ActionItem {
                id: "a1".into(),
                task: "Send numbers".into(),
                assignee: "Sam".into(),
                status: "done".into(),
                evidence: None,
            },
            ActionItem {
                id: "a2".into(),
                task: "Book room".into(),
                assignee: "  ".into(),
                status: "todo".into(),
                evidence: None,
            },
        ],
        category: "Planning".into(),
        speaker_count: 2,
        turns: vec![
            turn("You", 5_000, "Let's start."),
            turn("Sam", 3_723_000, "Done, an hour later."),
        ],
        audio_missing: false,
        clips_missing: 0,
        recording_sources: vec![],
        merges: vec![],
    }
}

#[test]
fn notes_export_as_text_markdown_and_json() {
    let m = sample_meeting();
    let text = render_meeting_notes(&m, "TXT").unwrap();
    assert!(text.starts_with("TITLE: Budget review\nCATEGORY: Planning\n"));
    assert!(text.contains("[X] Send numbers (@Sam)\n"));
    assert!(
        text.contains("[ ] Book room\n"),
        "no empty (@) for an unassigned item: {text}"
    );
    assert!(text.contains("[00:05] You: Let's start.\n"));
    assert!(text.contains("[62:03] Sam: Done, an hour later.\n"));

    let md = render_meeting_notes(&m, "markdown").unwrap();
    assert!(md.starts_with("# Budget review\n"));
    assert!(md.contains("- [x] **Send numbers** — *Assignee: @Sam*\n"));
    assert!(md.contains("- [ ] **Book room**\n"));
    assert!(md.contains("**00:05 You**: Let's start."));
    assert_eq!(
        render_meeting_notes(&m, "anything-else").unwrap(),
        md,
        "Markdown is the default"
    );

    let json: serde_json::Value = serde_json::from_str(&render_meeting_notes(&m, "json").unwrap()).unwrap();
    assert_eq!(json["title"], "Budget review");
    assert_eq!(json["turns"].as_array().unwrap().len(), 2);
    assert_eq!(json["action_items"][1]["status"], "todo");
}

#[test]
fn saved_notes_name_you_the_way_the_screen_does() {
    let saved = |format: &str, settings: serde_json::Value| {
        let mut meeting = sample_meeting();
        meeting.action_items[1].assignee = "You".into();
        render_notes_for_owner(meeting, format, Some(&settings)).unwrap()
    };
    let named = serde_json::json!({ "your_name": " Dana " });

    let md = saved("markdown", named.clone());
    assert!(md.contains("**00:05 Dana**: Let's start."), "{md}");
    assert!(md.contains("- [ ] **Book room** — *Assignee: @Dana*\n"), "{md}");
    assert!(md.contains("*Assignee: @Sam*"), "{md}");
    let text = saved("txt", named.clone());
    assert!(text.contains("[00:05] Dana: Let's start.\n"), "{text}");
    assert!(text.contains("[ ] Book room (@Dana)\n"), "{text}");
    assert!(text.contains("[62:03] Sam: Done, an hour later.\n"), "{text}");
    let json: serde_json::Value = serde_json::from_str(&saved("json", named)).unwrap();
    assert_eq!(json["turns"][0]["speaker_name"], "Dana");
    assert_eq!(json["action_items"][1]["assignee"], "Dana");

    for unset in [serde_json::json!({}), serde_json::json!({ "your_name": "  " })] {
        let md = saved("markdown", unset);
        assert!(md.contains("**00:05 You**: Let's start."), "{md}");
        assert!(md.contains("*Assignee: @You*"), "{md}");
    }
}

#[test]
fn notes_are_written_to_the_chosen_file_and_a_bad_folder_is_reported() {
    let dir = scratch("notes");
    let file = dir.join("Budget_review_transcript.md");
    write_notes(&file, "# Budget review\n").unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "# Budget review\n");
    let err = write_notes(&dir.join("missing-folder").join("x.md"), "x").unwrap_err();
    assert!(err.starts_with("Couldn't write"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_empty_meeting_still_exports() {
    let mut m = sample_meeting();
    m.summary.clear();
    m.action_items.clear();
    m.turns.clear();
    for format in ["txt", "md", "json"] {
        assert!(!render_meeting_notes(&m, format).unwrap().is_empty(), "{format}");
    }
}

#[test]
fn exported_notes_give_the_date_as_people_read_it() {
    let mut meeting = sample_meeting();
    meeting.created_at = "2026-12-21T01:30:00.123456+00:00".into();
    let local = chrono::DateTime::parse_from_rfc3339(&meeting.created_at)
        .unwrap()
        .with_timezone(&chrono::Local);
    for format in ["markdown", "text"] {
        let notes = render_meeting_notes(&meeting, format).unwrap();
        assert!(!notes.contains("T01:30:00"), "{notes}");
        assert!(notes.contains(&local.format("%Y-%m-%d %H:%M").to_string()), "{notes}");
    }
}
