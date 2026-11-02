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

#[test]
fn imports_without_a_date_are_redated_from_their_file_names() {
    let conn = crate::test_support::meetings_db();
    let source = |name: &str, start: Option<&str>| crate::recording_import::RecordingSource {
        path: format!("/x/{name}"),
        name: name.into(),
        duration_ms: 60_000,
        recorded_start: start.map(Into::into),
        recorded_end: None,
        timestamp_source: None,
        file_created_at: None,
        file_modified_at: None,
        offset_ms: 0,
    };
    let insert = |sources: Vec<crate::recording_import::RecordingSource>| {
        conn.execute("INSERT INTO meetings (session_id, title, platform, app_name, url, created_at, duration_ms, transcript_raw, category, recording_sources) VALUES (?1, 't', 'import', '', '', '2026-11-05T10:00:00+00:00', 60000, '', 'General', ?2)",
            params![format!("s{}", rand::random::<u32>()), serde_json::to_string(&sources).unwrap()]).unwrap();
        conn.last_insert_rowid()
    };
    let undated = insert(vec![source("70-2026-09-14-11-02-30.mp3", None)]);
    let dated = insert(vec![source(
        "71-2026-09-15-09-00-00.mp3",
        Some("2026-01-01T00:00:00+00:00"),
    )]);
    let nameless = insert(vec![source("meeting.mp3", None)]);
    assert_eq!(redate_meetings_from_file_names(&conn), 1);
    assert_eq!(redate_meetings_from_file_names(&conn), 0, "runs once");
    let created = |id: i64| {
        conn.query_row("SELECT created_at FROM meetings WHERE id = ?1", [id], |r| {
            r.get::<_, String>(0)
        })
        .unwrap()
    };
    assert!(created(undated).starts_with("2026-09-1"), "{}", created(undated));
    assert_eq!(created(dated), "2026-11-05T10:00:00+00:00");
    assert_eq!(created(nameless), "2026-11-05T10:00:00+00:00");
}

#[test]
fn mistaken_meeting_import_moves_to_files_and_keeps_the_original() {
    let dir = std::env::temp_dir().join(format!("ts_move_files_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let original = dir.join("70-2026-09-14.mp3");
    std::fs::write(&original, b"audio").unwrap();
    let conn = crate::test_support::app_db();
    let source = |path: &std::path::Path| crate::recording_import::RecordingSource {
        path: path.to_string_lossy().into(),
        name: "70-2026-09-14.mp3".into(),
        duration_ms: 1000,
        recorded_start: Some("2026-09-14T15:02:30Z".into()),
        recorded_end: None,
        timestamp_source: None,
        file_created_at: None,
        file_modified_at: None,
        offset_ms: 0,
    };
    let id = insert_meeting(
        &conn,
        &NewMeeting {
            title: "Investor sync",
            platform: "Imported recording",
            app_name: "Taurscribe",
            duration_ms: 61_000,
            transcript_raw: "Hello there",
            sources: &[source(&original)],
            ..Default::default()
        },
    )
    .unwrap();
    save_transcription_model(&conn, id, Some("granite-speech-5-nc")).unwrap();

    let file_id = move_meeting_to_files_internal(&conn, id).unwrap();
    let meetings: i64 = conn
        .query_row("SELECT COUNT(*) FROM meetings WHERE id=?1", [id], |r| r.get(0))
        .unwrap();
    assert_eq!(meetings, 0);
    let (text, engine, path, method, name, created, duration): (String, String, String, String, String, String, i64) = conn.query_row(
        "SELECT transcript, engine, source_path, import_method, display_name, created_at, duration_ms FROM transcriptions WHERE id=?1", [file_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))).unwrap();
    assert_eq!(
        (text.as_str(), engine.as_str(), method.as_str(), name.as_str(), duration),
        ("Hello there", "granite", "meeting", "Investor sync", 61_000)
    );
    assert_eq!(path, original.to_string_lossy());
    assert!(created.starts_with("2026-09-14"), "keeps the recording date: {created}");
    assert!(original.exists(), "the original recording is never touched");

    // A recorded call (no source) or a missing original stays a meeting.
    let recorded = insert_meeting(
        &conn,
        &NewMeeting {
            title: "Call",
            platform: "Google Meet",
            app_name: "Chrome",
            duration_ms: 1000,
            transcript_raw: "Hi",
            ..Default::default()
        },
    )
    .unwrap();
    assert!(move_meeting_to_files_internal(&conn, recorded)
        .unwrap_err()
        .contains("one recording"));
    let gone = insert_meeting(
        &conn,
        &NewMeeting {
            title: "Gone",
            platform: "Imported recording",
            app_name: "Taurscribe",
            duration_ms: 1000,
            transcript_raw: "Hi",
            sources: &[source(&dir.join("missing.mp3"))],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(move_meeting_to_files_internal(&conn, gone)
        .unwrap_err()
        .contains("no longer at"));
    let kept: i64 = conn
        .query_row("SELECT COUNT(*) FROM meetings", [], |r| r.get(0))
        .unwrap();
    assert_eq!(kept, 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn only_unused_import_copies_are_removed() {
    let dir = std::env::temp_dir().join(format!("ts_orphan_imports_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let conn = crate::test_support::meetings_db();
    let used = dir.join("import_1_aaaa.wav");
    let orphan = dir.join("import_2_bbbb.wav");
    let recording = dir.join("meeting_3.wav");
    for path in [&used, &orphan, &recording] {
        std::fs::write(path, b"0123456789").unwrap();
    }
    insert_meeting(
        &conn,
        &NewMeeting {
            title: "Saved",
            platform: "Imported recording",
            app_name: "Taurscribe",
            duration_ms: 1000,
            audio_path: Some(&used.to_string_lossy()),
            transcript_raw: "Hi",
            ..Default::default()
        },
    )
    .unwrap();

    // A copy touched just now may belong to a running import.
    assert_eq!(
        remove_orphaned_import_audio(&conn, &dir, std::time::Duration::from_secs(3600)),
        0
    );
    assert!(orphan.exists());

    assert_eq!(remove_orphaned_import_audio(&conn, &dir, std::time::Duration::ZERO), 10);
    assert!(!orphan.exists(), "an import copy no meeting uses is removed");
    assert!(used.exists(), "a meeting's audio is never removed");
    assert!(recording.exists(), "only import working copies are considered");

    assert!(!remove_unused_import_audio(&conn, &used));
    assert!(used.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn imported_meeting_saves_source_timeline_and_capture_date_in_one_transaction() {
    let conn = crate::test_support::meetings_db();
    let source = crate::recording_import::RecordingSource {
        path: "/original/part.wav".into(),
        name: "part.wav".into(),
        duration_ms: 1000,
        recorded_start: Some("2026-10-08T12:00:00Z".into()),
        recorded_end: Some("2026-10-08T12:00:01Z".into()),
        timestamp_source: Some("Embedded recording timestamp".into()),
        file_created_at: None,
        file_modified_at: None,
        offset_ms: 0,
    };
    let id = insert_meeting(
        &conn,
        &NewMeeting {
            title: "Imported",
            platform: "Imported recording",
            app_name: "Taurscribe",
            duration_ms: 1000,
            transcript_raw: "Speech",
            sources: &[source],
            ..Default::default()
        },
    )
    .unwrap();
    let (created, json, parts): (String, String, i64) = conn
        .query_row(
            "SELECT created_at, recording_sources, parts FROM meetings WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(created, "2026-10-08T12:00:00+00:00");
    assert_eq!(parts, 1);
    let sources: Vec<crate::recording_import::RecordingSource> = serde_json::from_str(&json).unwrap();
    assert_eq!(sources[0].name, "part.wav");
    assert_eq!(sources[0].offset_ms, 0);
}

#[test]
fn test_legacy_wav_meetings_are_compressed() {
    let _serial = crate::meeting_audio::COMPRESS_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("taurscribe_legacy_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let wav = dir.join("meeting_legacy.wav");
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 48_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(&wav, spec).unwrap();
    for i in 0..48_000 * 3 {
        let t = i as f32 / 48_000.0;
        w.write_sample(0.1 * (t * 200.0 * std::f32::consts::TAU).sin()).unwrap();
        w.write_sample(0.05 * (t * 300.0 * std::f32::consts::TAU).sin())
            .unwrap();
    }
    w.finalize().unwrap();

    let conn = crate::test_support::meetings_db();
    let id = insert_meeting(
        &conn,
        &NewMeeting {
            title: "Old",
            platform: "meet",
            app_name: "Chrome",
            duration_ms: 3000,
            audio_path: Some(&wav.to_string_lossy()),
            transcript_raw: "hi",
            ..Default::default()
        },
    )
    .unwrap();

    assert_eq!(compress_legacy_meeting_audio(&conn), 1);
    let path: String = conn
        .query_row("SELECT audio_path FROM meetings WHERE id = ?1", params![id], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(
        path.ends_with(".webm") && std::path::Path::new(&path).exists(),
        "{}",
        path
    );
    assert!(!wav.exists());
    assert_eq!(compress_legacy_meeting_audio(&conn), 0);
    let _ = std::fs::remove_dir_all(&dir);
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
fn failed_audio_path_update_keeps_original_wav() {
    let dir = std::env::temp_dir().join(format!("taurscribe_conversion_failure_{}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    let wav = dir.join("meeting.wav");
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 48_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(&wav, spec).unwrap();
    for _ in 0..4_800 {
        writer.write_sample(0.1f32).unwrap();
    }
    writer.finalize().unwrap();
    let conn = crate::test_support::meetings_db();
    let id = insert_meeting(
        &conn,
        &NewMeeting {
            title: "Old",
            platform: "meet",
            app_name: "Chrome",
            duration_ms: 100,
            audio_path: Some(&wav.to_string_lossy()),
            transcript_raw: "hi",
            ..Default::default()
        },
    )
    .unwrap();
    conn.execute_batch("CREATE TRIGGER reject_audio_update BEFORE UPDATE OF audio_path ON meetings BEGIN SELECT RAISE(ABORT, 'blocked'); END;").unwrap();

    assert!(convert_meeting_audio(&conn, id, &wav).is_err());
    let saved: String = conn
        .query_row("SELECT audio_path FROM meetings WHERE id = ?1", params![id], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(saved, wav.to_string_lossy());
    assert!(wav.exists());
    assert!(!wav.with_extension("webm").exists());
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        1,
        "failed conversion leaked output"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn stale_audio_conversion_preserves_committed_playback() {
    let _serial = crate::meeting_audio::COMPRESS_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("taurscribe_stale_conversion_{}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    let wav = dir.join("meeting.wav");
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 48_000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(&wav, spec).unwrap();
    for _ in 0..4_800 {
        writer.write_sample(0.1f32).unwrap();
    }
    writer.finalize().unwrap();
    let webm = crate::meeting_audio::compress_for_playback(&wav).unwrap();
    let original = std::fs::read(&webm).unwrap();
    let conn = crate::test_support::meetings_db();
    let id = insert_meeting(
        &conn,
        &NewMeeting {
            title: "Saved",
            platform: "meet",
            app_name: "Chrome",
            duration_ms: 100,
            audio_path: Some(&webm.to_string_lossy()),
            transcript_raw: "hi",
            ..Default::default()
        },
    )
    .unwrap();

    // A background worker still holds the old WAV path after another
    // worker committed its playback copy. The stale CAS must not delete it.
    assert!(convert_meeting_audio(&conn, id, &wav).is_err());
    assert_eq!(std::fs::read(&webm).expect("committed playback was deleted"), original);
    assert!(wav.exists());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "stale output leaked");
    std::fs::remove_dir_all(dir).unwrap();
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
    let conn = crate::test_support::meetings_db();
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
    let conn = crate::test_support::meetings_db();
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
    let conn = crate::test_support::meetings_db();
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
        let conn = crate::test_support::meetings_db();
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
    let conn = crate::test_support::meetings_db();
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
    let conn = crate::test_support::meetings_db();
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
    let conn = crate::test_support::meetings_db();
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
    let conn = crate::test_support::meetings_db();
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
    let conn = crate::test_support::meetings_db();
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
    let conn = crate::test_support::meetings_db();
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
fn a_vault_rename_cannot_create_a_namesake_and_does_not_count_as_seen() {
    let conn = crate::test_support::meetings_db();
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
fn failed_undo_snapshot_rename_rolls_back_the_vault_and_visible_names() {
    let conn = crate::test_support::meetings_db();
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
    let conn = crate::test_support::meetings_db();
    let m = meeting_with(&conn, &[turn("speaker_remote_1", "Speaker 1", 1, 0)]);
    assert!(merge_speakers_internal(&conn, m, "speaker_remote_1", "speaker_remote_1").is_err());
    assert!(merge_speakers_internal(&conn, m, "speaker_remote_9", "speaker_remote_1").is_err());
    assert!(merge_speakers_internal(&conn, m, "speaker_remote_1", "speaker_remote_9").is_err());
    assert!(speaker_merges(&conn, m).unwrap().is_empty());
}

#[test]
fn deleting_a_meeting_removes_its_merges() {
    let conn = crate::test_support::meetings_db();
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

fn vault_rows(conn: &Connection) -> Vec<(String, String, i64)> {
    let mut stmt = conn
        .prepare("SELECT id, name, meeting_count FROM speaker_vault ORDER BY created_at")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn naming_a_caller_enrolls_a_person_and_links_the_meeting() {
    let conn = crate::test_support::meetings_db();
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
    let conn = crate::test_support::meetings_db();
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
    let conn = crate::test_support::meetings_db();
    let a = meeting_with(&conn, &[turn("speaker_remote_1", "Remote Participant", 1, 0)]);
    let b = meeting_with(&conn, &[turn("speaker_remote_1", "Remote Participant", 1, 0)]);
    rename_speaker_internal(&conn, a, "speaker_remote_1", "Alice", true).unwrap();
    rename_speaker_internal(&conn, b, "speaker_remote_1", "Bob", true).unwrap();

    let names: Vec<String> = vault_rows(&conn).into_iter().map(|v| v.1).collect();
    assert_eq!(names, vec!["Alice".to_string(), "Bob".to_string()]);
}

#[test]
fn a_recognized_person_counts_once_per_meeting() {
    let conn = crate::test_support::meetings_db();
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
fn meeting_rename_updates_all_linked_turns_and_rolls_back_any_failure() {
    let conn = crate::test_support::meetings_db();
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
    let conn = crate::test_support::meetings_db();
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
    let conn = crate::test_support::meetings_db();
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
    let conn = crate::test_support::meetings_db();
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
    let conn = crate::test_support::meetings_db();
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
