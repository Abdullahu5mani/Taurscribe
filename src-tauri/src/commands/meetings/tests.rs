use super::*;

#[test]
fn search_results_say_where_the_words_were_said() {
    assert_eq!(
        match_excerpt("We should ship the Berkeley pricing by Friday", "berkeley"),
        "We should ship the Berkeley pricing by Friday"
    );
    let long = format!("{} needle {}", "a ".repeat(60), "b ".repeat(60));
    let e = match_excerpt(&long, "NEEDLE");
    assert!(e.starts_with('…') && e.ends_with('…') && e.contains("needle"));
    assert!(match_excerpt("café crème brûlée", "CRÈME").contains("crème"));
}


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
fn missing_clips_are_dropped_and_counted() {
    let dir = std::env::temp_dir().join(format!("ts_clips_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let kept = dir.join("b.wav");
    std::fs::write(&kept, b"x").unwrap();
    let gone = dir.join("a.wav").to_string_lossy().to_string();
    let kept = kept.to_string_lossy().to_string();
    let mut snip = Some(gone.clone());
    let mut cands = vec![gone, kept.clone()];
    let mut idx = 0;
    assert_eq!(drop_missing_clips(&mut snip, &mut cands, Some(&mut idx)), 1);
    assert_eq!(snip.as_deref(), Some(kept.as_str()));
    assert_eq!((cands.len(), idx), (1, 0));
    std::fs::remove_dir_all(&dir).ok();
}


#[test]
fn failed_turn_insert_rolls_back_meeting() {
    let conn = crate::test_support::meetings_db();
    conn.execute_batch("CREATE TRIGGER reject_second_turn BEFORE INSERT ON meeting_turns WHEN NEW.text = 'reject' BEGIN SELECT RAISE(ABORT, 'blocked'); END;").unwrap();
    let mut turns = vec![
        turn("speaker_you", "You", 0, 0),
        turn("speaker_remote_1", "Alice", 1, 3000),
    ];
    turns[1].text = "reject".into();
    assert!(insert_meeting(
        &conn,
        &NewMeeting {
            title: "Test",
            platform: "meet",
            app_name: "Chrome",
            duration_ms: 5000,
            transcript_raw: "speech",
            turns: &turns,
            ..Default::default()
        }
    )
    .is_err());
    let meetings: i64 = conn
        .query_row("SELECT count(*) FROM meetings", [], |row| row.get(0))
        .unwrap();
    let saved_turns: i64 = conn
        .query_row("SELECT count(*) FROM meeting_turns", [], |row| row.get(0))
        .unwrap();
    assert_eq!((meetings, saved_turns), (0, 0));
}

#[test]
fn failed_review_update_rolls_back_speaker_rename() {
    let conn = crate::test_support::meetings_db();
    let id = meeting_with(&conn, &[turn("speaker_you", "You", 0, 0)]);
    conn.execute_batch(
        "CREATE TRIGGER reject_review BEFORE UPDATE ON meetings BEGIN SELECT RAISE(ABORT, 'blocked'); END;",
    )
    .unwrap();

    let renames = vec![SpeakerRename {
        speaker_id: "speaker_you".into(),
        new_name: "Abdullah".into(),
    }];
    assert!(save_meeting_review_internal(&conn, id, "Changed", "General", &[], &[], &renames,).is_err());

    let name: String = conn
        .query_row(
            "SELECT speaker_name FROM meeting_turns WHERE meeting_id = ?1",
            params![id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(name, "You");
}

#[test]
fn test_meetings_db_schema_and_crud() {
    let conn = crate::test_support::meetings_db();

    let turns = vec![
        DiarizedTurn {
            speaker_id: "speaker_you".to_string(),
            speaker_name: "You".to_string(),
            start_ms: 0,
            end_ms: 3000,
            channel: 0,
            text: "Hello everyone, welcome to the weekly team sync.".to_string(),
            snippet_path: None,
            candidate_snippets: Vec::new(),
            current_snippet_idx: 0,
        },
        DiarizedTurn {
            speaker_id: "speaker_remote_1".to_string(),
            speaker_name: "Alice".to_string(),
            start_ms: 3500,
            end_ms: 8000,
            channel: 1,
            text: "I will deploy the new meeting catalog to production.".to_string(),
            snippet_path: Some("/tmp/snippet_test.wav".to_string()),
            candidate_snippets: vec!["/tmp/snippet_test.wav".to_string()],
            current_snippet_idx: 0,
        },
    ];

    let meeting_id = insert_meeting(
        &conn,
        &NewMeeting {
            title: "Team Standup",
            platform: "meet",
            app_name: "Google Chrome",
            url: "https://meet.google.com/test",
            duration_ms: 8000,
            audio_path: Some("/tmp/meeting_test.wav"),
            transcript_raw:
                "Hello everyone, welcome to the weekly team sync. I will deploy the new meeting catalog to production.",
            turns: &turns,
            ..Default::default()
        },
    )
    .unwrap();

    assert!(meeting_id > 0);

    // Verify turns were inserted
    let mut stmt = conn
        .prepare("SELECT count(*) FROM meeting_turns WHERE meeting_id = ?1")
        .unwrap();
    let turn_count: i64 = stmt.query_row(params![meeting_id], |r| r.get(0)).unwrap();
    assert_eq!(turn_count, 2);

    // An unnamed caller's per-meeting label must not become a vault person.
    let vault_count: i64 = conn
        .query_row("SELECT count(*) FROM speaker_vault", [], |r| r.get(0))
        .unwrap();
    assert_eq!(vault_count, 0);
}

#[test]
fn meetings_saved_after_the_migration_start_unreviewed() {
    let conn = crate::test_support::meetings_db();
    // A database from before the column existed, already holding a meeting.
    let legacy = meeting_with(&conn, &[turn("speaker_you", "You", 0, 0)]);
    conn.execute_batch("ALTER TABLE meetings DROP COLUMN reviewed;")
        .unwrap();
    ensure_meetings_schema(&conn).unwrap();
    ensure_meetings_schema(&conn).unwrap(); // later launches must not re-mark rows
    let new = meeting_with(&conn, &[turn("speaker_you", "You", 0, 0)]);
    let reviewed = |id: i64| -> bool {
        conn.query_row("SELECT reviewed FROM meetings WHERE id=?1", [id], |r| r.get(0))
            .unwrap()
    };
    assert!(
        reviewed(legacy),
        "meetings from before the column existed keep their notes"
    );
    assert!(
        !reviewed(new),
        "new meetings are not reviewed until the user saves a review"
    );
}

#[test]
fn legacy_meeting_reviews_are_preserved_by_migration() {
    let conn = crate::test_support::meetings_db();
    let id = meeting_with(&conn, &[turn("speaker_you", "You", 0, 0)]);
    conn.execute_batch("ALTER TABLE meetings DROP COLUMN reviewed;")
        .unwrap();
    conn.execute("UPDATE meetings SET summary='[\"Legacy approved summary\"]', category='Planning', action_items='[]' WHERE id=?1", [id]).unwrap();
    ensure_meetings_schema(&conn).unwrap();
    replace_meeting_content(
        &conn,
        id,
        10000,
        None,
        "Continued speech",
        &[turn("speaker_you", "You", 0, 0)],
    )
    .unwrap();
    let (summary, category): (String, String) = conn
        .query_row("SELECT summary,category FROM meetings WHERE id=?1", [id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!(summary, "[\"Legacy approved summary\"]");
    assert_eq!(category, "Planning");
}

#[test]
fn title_only_save_preserves_notes_actions_category_and_review_state() {
    let conn = crate::test_support::meetings_db();
    let id = meeting_with(&conn, &[turn("you", "You", 0, 0)]);
    conn.execute("UPDATE meetings SET summary='[\"New notes\"]',action_items='[\"New tasks\"]',category='Planning',reviewed=0 WHERE id=?1",[id]).unwrap();
    update_meeting_title_in(&conn, id, "  Correct title  ").unwrap();
    let saved: (String, String, String, String, bool) = conn
        .query_row(
            "SELECT title,summary,action_items,category,reviewed FROM meetings WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    assert_eq!(
        saved,
        (
            "Correct title".into(),
            "[\"New notes\"]".into(),
            "[\"New tasks\"]".into(),
            "Planning".into(),
            false
        )
    );
    assert!(update_meeting_title_in(&conn, id, "  ").is_err());
    assert!(update_meeting_title_in(&conn, id + 100, "Missing").is_err());
}


#[test]
fn a_recorded_meeting_is_filed_when_the_recording_began() {
    let conn = crate::test_support::meetings_db();
    let dir = std::env::temp_dir().join(format!("ts_started_{:08x}", rand::random::<u32>()));
    std::fs::create_dir_all(&dir).unwrap();
    let wav = dir.join("call.wav");
    std::fs::write(&wav, b"x").unwrap();
    // The recording ended (was last written) two hours ago and lasted 90 minutes.
    let ended = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 3600);
    std::fs::File::options()
        .write(true)
        .open(&wav)
        .unwrap()
        .set_modified(ended)
        .unwrap();
    let started = recording_started(&wav, 90 * 60_000);
    let ended: chrono::DateTime<Utc> = ended.into();
    assert_eq!(ended - started, chrono::Duration::minutes(90));

    let id = insert_meeting(
        &conn,
        &NewMeeting {
            title: "Call",
            platform: "Google Meet",
            app_name: "Chrome",
            duration_ms: 90 * 60_000,
            transcript_raw: "Hi",
            started_at: Some(started),
            ..Default::default()
        },
    )
    .unwrap();
    let created: String = conn
        .query_row("SELECT created_at FROM meetings WHERE id = ?1", [id], |r| r.get(0))
        .unwrap();
    let created = chrono::DateTime::parse_from_rfc3339(&created)
        .unwrap()
        .with_timezone(&Utc);
    assert!((created - started).num_seconds().abs() < 1, "{created} vs {started}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn meetings_that_began_together_page_without_repeats() {
    let conn = crate::test_support::meetings_db();
    let started = Utc::now() - chrono::Duration::hours(1);
    let ids: Vec<i64> = (0..3)
        .map(|i| {
            insert_meeting(
                &conn,
                &NewMeeting {
                    title: &format!("Call {i}"),
                    platform: "Imported recording",
                    app_name: "Taurscribe",
                    duration_ms: 1000,
                    transcript_raw: "Hi",
                    started_at: Some(started),
                    ..Default::default()
                },
            )
            .unwrap()
        })
        .collect();
    let page = |offset| {
        list_meetings_in(&conn, None, None, None, Some(1), Some(offset))
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect::<Vec<_>>()
    };
    let paged: Vec<i64> = (0..3).flat_map(page).collect();
    assert_eq!(paged, ids.into_iter().rev().collect::<Vec<_>>());
}
