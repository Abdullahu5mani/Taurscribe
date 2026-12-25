use super::*;

#[test]
fn imports_without_a_date_are_redated_from_their_file_names() {
    let conn = crate::app::test_support::meetings_db();
    let source = |name: &str, start: Option<&str>| crate::meetings::recording_import::RecordingSource {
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
    let insert = |sources: Vec<crate::meetings::recording_import::RecordingSource>| {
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
    let conn = crate::app::test_support::app_db();
    let source = |path: &std::path::Path| crate::meetings::recording_import::RecordingSource {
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
    let conn = crate::app::test_support::meetings_db();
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
    let conn = crate::app::test_support::meetings_db();
    let source = crate::meetings::recording_import::RecordingSource {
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
    let sources: Vec<crate::meetings::recording_import::RecordingSource> = serde_json::from_str(&json).unwrap();
    assert_eq!(sources[0].name, "part.wav");
    assert_eq!(sources[0].offset_ms, 0);
}

#[test]
fn test_legacy_wav_meetings_are_compressed() {
    let _serial = crate::meetings::meeting_audio::COMPRESS_TEST_LOCK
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

    let conn = crate::app::test_support::meetings_db();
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
    let conn = crate::app::test_support::meetings_db();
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
    let _serial = crate::meetings::meeting_audio::COMPRESS_TEST_LOCK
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
    let webm = crate::meetings::meeting_audio::compress_for_playback(&wav).unwrap();
    let original = std::fs::read(&webm).unwrap();
    let conn = crate::app::test_support::meetings_db();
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
