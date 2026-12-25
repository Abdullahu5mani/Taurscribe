use super::*;
use crate::app::lock::Recover as _;

#[test]
fn a_retranscription_replaces_the_text_and_its_versions() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE transcriptions(id INTEGER PRIMARY KEY, transcript TEXT, original_transcript TEXT,
           cleaned_transcript TEXT, grammar_llm_used INTEGER, engine TEXT, model_id TEXT,
           processing_time_ms INTEGER, review_audio_path TEXT, kind TEXT, source_path TEXT);
         INSERT INTO transcriptions VALUES (1,'','',NULL,0,'qwen3','qwen3-asr-1.7b-q8',9000,'/a/dictation_x.wav','dictation',NULL);
         INSERT INTO transcriptions VALUES (2,'file text','file text','Cleaned.',1,'whisper','base',10,NULL,'file','/music/talk.mp3');
         INSERT INTO transcriptions VALUES (3,'old','old',NULL,0,'whisper','base',10,NULL,'dictation',NULL);",
    )
    .unwrap();
    assert_eq!(history_audio(&conn, 1).unwrap(), "/a/dictation_x.wav");
    assert_eq!(history_audio(&conn, 2).unwrap(), "/music/talk.mp3");
    assert!(history_audio(&conn, 3).is_err(), "an old dictation without kept audio");
    assert!(history_audio(&conn, 99).is_err());

    replace_with_retranscription(&conn, 2, "new text", "parakeet", Some("parakeet-tdt-0.6b-v3"), 1200).unwrap();
    let row: (String, String, Option<String>, i64, String, String, i64) = conn
        .query_row(
            "SELECT transcript, original_transcript, cleaned_transcript, grammar_llm_used, engine, model_id, processing_time_ms
             FROM transcriptions WHERE id=2",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
        )
        .unwrap();
    assert_eq!(
        row,
        (
            "new text".into(),
            "new text".into(),
            None,
            0,
            "parakeet".into(),
            "parakeet-tdt-0.6b-v3".into(),
            1200
        )
    );
    assert!(replace_with_retranscription(&conn, 99, "x", "whisper", None, 1).is_err());
}

#[test]
fn the_last_transcript_is_the_newest_dictation_not_a_file() {
    let conn = Connection::open_in_memory().unwrap();
    init_history_schema(&conn).unwrap();
    assert_eq!(latest_dictation_text(&conn).unwrap(), None);
    let row = |created_at, transcript, source_path| NewHistoryRow {
        created_at,
        transcript,
        engine: "granite",
        audio_source: Some("microphone"),
        source_path,
        ..Default::default()
    };
    insert_history(&conn, &row("2026-12-02T10:00:00Z", "older dictation", None)).unwrap();
    insert_history(&conn, &row("2026-12-02T10:01:00Z", "the last one", None)).unwrap();
    // A file transcribed afterwards isn't "the last transcript" you dictated.
    insert_history(&conn, &row("2026-12-02T10:02:00Z", "a file", Some("/imports/talk.mp3"))).unwrap();
    assert_eq!(latest_dictation_text(&conn).unwrap().as_deref(), Some("the last one"));
}

#[test]
fn file_titles_persist_without_changing_sources_or_other_libraries() {
    let conn = Connection::open_in_memory().unwrap();
    init_history_schema(&conn).unwrap();
    let file = insert_history(
        &conn,
        &NewHistoryRow {
            created_at: "2026-10-26T12:00:00Z",
            transcript: "file words",
            engine: "granite",
            audio_source: Some("microphone"),
            source_path: Some("/imports/microphone"),
            import_method: Some("picker"),
            job_id: Some("file-job"),
            ..Default::default()
        },
    )
    .unwrap();
    let mic = insert_history(
        &conn,
        &NewHistoryRow {
            created_at: "2026-10-26T12:00:01Z",
            transcript: "mic words",
            engine: "granite",
            audio_source: Some("microphone"),
            ..Default::default()
        },
    )
    .unwrap();
    rename_file_title(&conn, Some(file), None, "Product review").unwrap();
    init_history_schema(&conn).unwrap();
    let files = query_history(&conn, 50, 0, Some("file")).unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].display_name.as_deref(), Some("Product review"));
    assert_eq!(files[0].audio_source.as_deref(), Some("microphone"));
    assert_eq!(files[0].source_path.as_deref(), Some("/imports/microphone"));
    let dictations = query_history(&conn, 50, 0, Some("dictation")).unwrap();
    assert_eq!(dictations.len(), 1);
    assert_eq!(dictations[0].id, mic);
    assert!(rename_file_title(&conn, Some(mic), None, "Not a file").is_err());
    assert!(rename_file_title(&conn, None, Some("missing-job"), "Missing").is_err());
    assert!(rename_file_title(&conn, Some(file), None, "  ").is_err());
    rename_file_title(&conn, None, Some("file-job"), "Renamed again").unwrap();
    assert_eq!(
        query_history(&conn, 50, 0, Some("file")).unwrap()[0]
            .display_name
            .as_deref(),
        Some("Renamed again")
    );
}

#[test]
fn review_preserves_both_versions_through_edits_and_restores() {
    let conn = mem_db();
    let id = insert_history(
        &conn,
        &NewHistoryRow {
            created_at: "2026-10-25",
            transcript: "buy apples oranges and spinach",
            engine: "qwen3",
            ..Default::default()
        },
    )
    .unwrap();
    update_history_row(&conn, id, "Buy apples.", true, None).unwrap();
    revise_history(
        &conn,
        id,
        TranscriptRevision::Edited,
        Some("Buy apples, oranges, and spinach.".into()),
    )
    .unwrap();
    let row = query_history(&conn, 1, 0, None).unwrap().remove(0);
    assert_eq!(
        row.original_transcript.as_deref(),
        Some("buy apples oranges and spinach")
    );
    assert_eq!(row.cleaned_transcript.as_deref(), Some("Buy apples."));
    assert_eq!(
        revise_history(&conn, id, TranscriptRevision::Original, None).unwrap(),
        "buy apples oranges and spinach"
    );
    assert_eq!(
        revise_history(&conn, id, TranscriptRevision::Cleaned, None).unwrap(),
        "Buy apples."
    );
    assert!(revise_history(&conn, id, TranscriptRevision::Edited, Some(" ".into())).is_err());
    assert!(revise_history(&conn, 999, TranscriptRevision::Original, None).is_err());
}

#[test]
fn legacy_history_does_not_invent_a_pre_cleanup_version() {
    let conn = mem_db();
    conn.execute("INSERT INTO transcriptions(created_at,transcript,engine,grammar_llm_used) VALUES('old','Already cleaned','whisper',1)", []).unwrap();
    assert!(query_history(&conn, 1, 0, None).unwrap()[0]
        .original_transcript
        .is_none());
    assert!(revise_history(&conn, 1, TranscriptRevision::Original, None).is_err());
}

fn mem_db() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    init_history_schema(&conn).unwrap();
    conn
}

fn save_file_job(conn: &Connection, job_id: Option<&str>) -> AppResult<i64> {
    insert_history(
        conn,
        &NewHistoryRow {
            created_at: "2026-10-07T12:00:00.500+00:00",
            transcript: "synthetic transcript",
            engine: "granite",
            duration_ms: Some(1000),
            processing_time_ms: Some(250),
            model_id: Some("granite-test"),
            audio_source: Some("file"),
            source_path: Some("/synthetic/memo.wav"),
            import_method: Some("picker"),
            job_id,
            ..Default::default()
        },
    )
}

#[test]
fn retry_after_a_lost_save_reply_keeps_one_history_row_and_original_metadata() {
    let conn = mem_db();
    let first = save_file_job(&conn, Some("same-run")).unwrap();
    let retry = insert_history(
        &conn,
        &NewHistoryRow {
            created_at: "2026-10-07T13:00:00+00:00",
            transcript: "changed retry",
            engine: "whisper",
            source_path: Some("/other.wav"),
            import_method: Some("drop"),
            job_id: Some("same-run"),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(retry, first);
    let rows = query_history(&conn, 10, 0, Some("file")).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].transcript, "synthetic transcript");
    assert_eq!(rows[0].engine, "granite");
    assert_eq!(rows[0].created_at, "2026-10-07T12:00:00.500+00:00");
    assert_eq!(rows[0].source_path.as_deref(), Some("/synthetic/memo.wav"));
}

#[test]
fn reruns_and_legacy_saves_remain_distinct_history_entries() {
    let conn = mem_db();
    let ids = [
        save_file_job(&conn, Some("first-run")).unwrap(),
        save_file_job(&conn, Some("second-run")).unwrap(),
        save_file_job(&conn, None).unwrap(),
        save_file_job(&conn, None).unwrap(),
    ];
    let distinct: std::collections::HashSet<_> = ids.into_iter().collect();
    assert_eq!(distinct.len(), 4);
    assert_eq!(query_history(&conn, 10, 0, Some("file")).unwrap().len(), 4);
}

#[test]
fn failed_history_writes_do_not_consume_a_job_identity() {
    let conn = mem_db();
    conn.execute_batch("CREATE TRIGGER reject_save BEFORE INSERT ON transcriptions BEGIN SELECT RAISE(ABORT, 'synthetic write failure'); END;").unwrap();
    assert!(save_file_job(&conn, Some("retry-after-failure")).is_err());
    assert_eq!(query_history(&conn, 10, 0, None).unwrap().len(), 0);
    conn.execute_batch("DROP TRIGGER reject_save;").unwrap();
    save_file_job(&conn, Some("retry-after-failure")).unwrap();
    assert_eq!(query_history(&conn, 10, 0, None).unwrap().len(), 1);
}

#[test]
fn empty_history_job_ids_are_rejected_without_writing() {
    let conn = mem_db();
    for id in ["", " ", "\n"] {
        assert!(save_file_job(&conn, Some(id)).is_err());
    }
    assert_eq!(query_history(&conn, 10, 0, None).unwrap().len(), 0);
}

#[test]
fn job_identity_survives_reopening_and_concurrent_retries() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory = std::env::temp_dir().join(format!("taurscribe-history-retries-{}-{nonce}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("history.db");
    let first = {
        let conn = Connection::open(&path).unwrap();
        init_history_schema(&conn).unwrap();
        save_file_job(&conn, Some("persistent-run")).unwrap()
    };
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
    let workers: Vec<_> = (0..4)
        .map(|_| {
            let path = path.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                let conn = Connection::open(path).unwrap();
                init_history_schema(&conn).unwrap();
                barrier.wait();
                let original = save_file_job(&conn, Some("persistent-run")).unwrap();
                barrier.wait();
                (original, save_file_job(&conn, Some("concurrent-new-run")).unwrap())
            })
        })
        .collect();
    let mut concurrent_id = None;
    for worker in workers {
        let (original, inserted) = worker.join().unwrap();
        assert_eq!(original, first);
        assert_ne!(inserted, first);
        assert_eq!(*concurrent_id.get_or_insert(inserted), inserted);
    }
    {
        let conn = Connection::open(&path).unwrap();
        assert_eq!(query_history(&conn, 10, 0, None).unwrap().len(), 2);
        assert_ne!(save_file_job(&conn, Some("new-run")).unwrap(), first);
        assert_eq!(query_history(&conn, 10, 0, None).unwrap().len(), 3);
    }
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn legacy_history_migration_preserves_old_rows_and_supports_retry_identity() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("CREATE TABLE transcriptions (id INTEGER PRIMARY KEY AUTOINCREMENT, created_at TEXT NOT NULL, transcript TEXT NOT NULL, engine TEXT NOT NULL, duration_ms INTEGER, grammar_llm_used INTEGER NOT NULL);
        INSERT INTO transcriptions VALUES (1, '2026-01-01T12:00:00+00:00', 'old dictation', 'whisper', 100, 0);").unwrap();
    init_history_schema(&conn).unwrap();
    init_history_schema(&conn).unwrap();
    let first = save_file_job(&conn, Some("migrated-run")).unwrap();
    assert_eq!(save_file_job(&conn, Some("migrated-run")).unwrap(), first);
    let rows = query_history(&conn, 10, 0, None).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].transcript, "old dictation");
    assert_eq!(rows[1].kind, "dictation");
}

#[test]
fn rows_from_the_same_second_come_back_newest_first() {
    let conn = mem_db();
    for text in ["first", "second", "third"] {
        insert_history(
            &conn,
            &NewHistoryRow {
                created_at: "2026-09-27T10:00:00.5+00:00",
                transcript: text,
                engine: "whisper",
                ..Default::default()
            },
        )
        .unwrap();
    }
    insert_history(
        &conn,
        &NewHistoryRow {
            created_at: "2026-09-26T10:00:00+00:00",
            transcript: "older",
            engine: "whisper",
            ..Default::default()
        },
    )
    .unwrap();
    let rows = query_history(&conn, 10, 0, None).unwrap();
    let texts: Vec<&str> = rows.iter().map(|r| r.transcript.as_str()).collect();
    assert_eq!(texts, ["third", "second", "first", "older"]);
    let page: Vec<String> = query_history(&conn, 2, 1, None)
        .unwrap()
        .into_iter()
        .map(|r| r.transcript)
        .collect();
    assert_eq!(page, ["second", "first"]);
}

#[test]
fn completion_order_is_preserved_when_an_older_file_is_saved_later_in_the_same_second() {
    let conn = mem_db();
    // A retry of an older completed file can have a higher insertion id.
    insert_history(
        &conn,
        &NewHistoryRow {
            created_at: "2026-10-07T12:00:00.900+00:00",
            transcript: "newer completion",
            engine: "granite",
            audio_source: Some("newer.wav"),
            ..Default::default()
        },
    )
    .unwrap();
    insert_history(
        &conn,
        &NewHistoryRow {
            created_at: "2026-10-07T12:00:00.100+00:00",
            transcript: "older completion saved later",
            engine: "granite",
            audio_source: Some("older.wav"),
            ..Default::default()
        },
    )
    .unwrap();
    let rows = query_history(&conn, 2, 0, Some("file")).unwrap();
    assert_eq!(rows[0].transcript, "newer completion");
}

#[test]
fn subsecond_history_pages_follow_completion_time_across_offsets_and_timezones() {
    let conn = mem_db();
    let mut expected = Vec::new();
    for i in 0..40 {
        let millis = (i * 137) % 1000;
        let stamp = if i % 2 == 0 {
            format!("2026-10-07T12:00:00.{millis:03}+00:00")
        } else {
            format!("2026-10-07T08:00:00.{millis:03}-04:00")
        };
        let id = insert_history(
            &conn,
            &NewHistoryRow {
                created_at: &stamp,
                transcript: &format!("synthetic row {i}"),
                engine: "whisper",
                ..Default::default()
            },
        )
        .unwrap();
        expected.push((
            chrono::DateTime::parse_from_rfc3339(&stamp).unwrap().timestamp_millis(),
            id,
        ));
    }
    expected.sort_by(|a, b| b.cmp(a));
    let mut actual = Vec::new();
    for offset in (0..40).step_by(7) {
        actual.extend(query_history(&conn, 7, offset, None).unwrap().iter().map(|row| row.id));
    }
    assert_eq!(actual, expected.iter().map(|(_, id)| *id).collect::<Vec<_>>());
}

#[test]
fn kind_filter_applies_before_the_limit() {
    let conn = mem_db();
    insert_history(
        &conn,
        &NewHistoryRow {
            created_at: "2026-09-26T10:00:00+00:00",
            transcript: "dictated",
            engine: "whisper",
            ..Default::default()
        },
    )
    .unwrap();
    for i in 0..5 {
        insert_history(
            &conn,
            &NewHistoryRow {
                created_at: &format!("2026-09-27T10:00:0{i}+00:00"),
                transcript: "file",
                engine: "whisper",
                audio_source: Some("talk.mp3"),
                ..Default::default()
            },
        )
        .unwrap();
    }
    // A row whose kind was never backfilled still counts by its source.
    conn.execute("INSERT INTO transcriptions (created_at, transcript, engine, grammar_llm_used) VALUES ('2026-09-25T10:00:00+00:00', 'legacy', 'whisper', 0)", []).unwrap();
    let dictations: Vec<String> = query_history(&conn, 2, 0, Some("dictation"))
        .unwrap()
        .into_iter()
        .map(|r| r.transcript)
        .collect();
    assert_eq!(dictations, ["dictated", "legacy"]);
    assert_eq!(query_history(&conn, 10, 0, Some("file")).unwrap().len(), 5);
    assert_eq!(query_history(&conn, 10, 0, None).unwrap().len(), 7);
}

#[test]
fn archived_entries_leave_the_feed_but_can_still_be_opened() {
    let conn = mem_db();
    let row = |text| NewHistoryRow {
        created_at: "2026-09-26T10:00:00+00:00",
        transcript: text,
        engine: "whisper",
        ..Default::default()
    };
    let kept = insert_history(&conn, &row("kept")).unwrap();
    let archived = insert_history(&conn, &row("archived")).unwrap();
    set_transcript_archived_in(&conn, archived, true).unwrap();
    let list = |archived| -> Vec<String> {
        let filter = HistoryFilter {
            kind: Some("dictation"),
            id: None,
            archived: Some(archived),
        };
        query_history_filtered(&conn, 10, 0, filter)
            .unwrap()
            .into_iter()
            .map(|r| r.transcript)
            .collect()
    };
    assert_eq!(list(false), ["kept"]);
    assert_eq!(list(true), ["archived"]);
    let opened = query_history_where(&conn, 1, 0, None, Some(archived))
        .unwrap()
        .remove(0);
    assert!(opened.archived);
    set_transcript_archived_in(&conn, archived, false).unwrap();
    assert_eq!(list(false).len(), 2);
    assert!(!query_history_where(&conn, 1, 0, None, Some(kept)).unwrap()[0].archived);
    assert!(set_transcript_archived_in(&conn, 999, true).is_err());
}

#[test]
fn a_saved_dictation_is_updated_with_the_final_text() {
    let conn = mem_db();
    let id = insert_history(
        &conn,
        &NewHistoryRow {
            created_at: "2026-09-27T10:00:00+00:00",
            transcript: "raw words",
            engine: "granite",
            duration_ms: Some(2000),
            processing_time_ms: Some(150),
            audio_source: Some("microphone"),
            ..Default::default()
        },
    )
    .unwrap();
    update_history_row(&conn, id, "Raw words.", true, Some(900)).unwrap();
    let r = &query_history(&conn, 1, 0, None).unwrap()[0];
    assert_eq!(
        (r.id, r.transcript.as_str(), r.grammar_llm_used, r.processing_time_ms),
        (id, "Raw words.", true, Some(900))
    );
    // Without a new time the backend's measurement stays.
    update_history_row(&conn, id, "Raw words!", false, None).unwrap();
    assert_eq!(
        query_history(&conn, 1, 0, None).unwrap()[0].processing_time_ms,
        Some(900)
    );
    assert!(update_history_row(&conn, id + 1, "x", false, None).is_err());
}

#[test]
fn inserted_rows_round_trip() {
    let conn = mem_db();
    insert_history(
        &conn,
        &NewHistoryRow {
            created_at: "2026-09-27T10:00:00+00:00",
            transcript: "hello",
            engine: "qwen3",
            duration_ms: Some(1200),
            grammar_llm_used: true,
            processing_time_ms: Some(300),
            model_id: Some("qwen3-asr-0.6b"),
            audio_source: Some("talk.mp3"),
            ..Default::default()
        },
    )
    .unwrap();
    let r = &query_history(&conn, 1, 0, None).unwrap()[0];
    assert_eq!(
        (r.engine.as_str(), r.duration_ms, r.grammar_llm_used),
        ("qwen3", Some(1200), true)
    );
    assert_eq!(
        (r.processing_time_ms, r.model_id.as_deref()),
        (Some(300), Some("qwen3-asr-0.6b"))
    );
    assert_eq!((r.audio_source.as_deref(), r.kind.as_str()), (Some("talk.mp3"), "file"));
}

#[test]
fn schema_migrates_an_old_table_and_backfills_kind() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE transcriptions (id INTEGER PRIMARY KEY AUTOINCREMENT, created_at TEXT NOT NULL, transcript TEXT NOT NULL,
           engine TEXT NOT NULL, duration_ms INTEGER, grammar_llm_used INTEGER NOT NULL);
         INSERT INTO transcriptions (created_at, transcript, engine, grammar_llm_used) VALUES ('2025-01-01T00:00:00+00:00', 'old', 'whisper', 0);",
    )
    .unwrap();
    init_history_schema(&conn).unwrap();
    init_history_schema(&conn).unwrap(); // idempotent
    let r = &query_history(&conn, 5, 0, None).unwrap()[0];
    assert_eq!(
        (r.transcript.as_str(), r.kind.as_str(), r.model_id.as_deref()),
        ("old", "dictation", None)
    );
    assert!(r.source_path.is_none());
    assert!(r.import_method.is_none());
}

#[test]
fn file_history_survives_reopening_and_removing_original_audio() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory = std::env::temp_dir().join(format!("taurscribe-history-{}-{nonce}", std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    let db = directory.join("history.db");
    let audio = directory.join("Example speech 音声.wav");
    std::fs::write(&audio, b"original audio stays here").unwrap();
    {
        let conn = Connection::open(&db).unwrap();
        init_history_schema(&conn).unwrap();
        for method in ["drop", "picker"] {
            insert_history(
                &conn,
                &NewHistoryRow {
                    created_at: "2026-09-30T14:01:02+00:00",
                    transcript: "Saved words.\nSecond line.",
                    engine: "qwen3",
                    duration_ms: Some(5200),
                    processing_time_ms: Some(310),
                    model_id: Some("qwen3-asr-0.6b"),
                    audio_source: Some("Example speech 音声.wav"),
                    source_path: audio.to_str(),
                    import_method: Some(method),
                    ..Default::default()
                },
            )
            .unwrap();
        }
    }
    assert_eq!(std::fs::read(&audio).unwrap(), b"original audio stays here");
    // History is useful after the user's original file has gone away.
    std::fs::remove_file(&audio).unwrap();
    {
        let conn = Connection::open(&db).unwrap();
        init_history_schema(&conn).unwrap();
        let rows = query_history(&conn, 25, 0, Some("file")).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].import_method.as_deref(), Some("picker"));
        assert_eq!(rows[1].import_method.as_deref(), Some("drop"));
        for row in rows {
            assert_eq!(row.source_path.as_deref(), audio.to_str());
            assert_eq!(row.transcript, "Saved words.\nSecond line.");
            assert_eq!(row.created_at, "2026-09-30T14:01:02+00:00");
            assert_eq!(row.model_id.as_deref(), Some("qwen3-asr-0.6b"));
            assert_eq!(row.audio_source.as_deref(), Some("Example speech 音声.wav"));
            assert_eq!((row.duration_ms, row.processing_time_ms), (Some(5200), Some(310)));
        }
    }
    assert_eq!(
        std::fs::read_dir(&directory).unwrap().count(),
        1,
        "Only the transcript database is retained"
    );
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn upgrading_existing_file_history_preserves_unknown_source_details() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("CREATE TABLE transcriptions (id INTEGER PRIMARY KEY, created_at TEXT NOT NULL, transcript TEXT NOT NULL, engine TEXT NOT NULL, duration_ms INTEGER, grammar_llm_used INTEGER NOT NULL, processing_time_ms INTEGER, model_id TEXT, audio_source TEXT, kind TEXT);
        INSERT INTO transcriptions VALUES (1, '2026-09-29T10:00:00+00:00', 'Existing file transcript', 'whisper', 1200, 0, 300, 'base.en', 'old.mp3', 'file');").unwrap();
    init_history_schema(&conn).unwrap();
    init_history_schema(&conn).unwrap();
    let row = &query_history(&conn, 25, 0, Some("file")).unwrap()[0];
    assert_eq!(row.id, 1);
    assert_eq!(row.transcript, "Existing file transcript");
    assert_eq!(row.audio_source.as_deref(), Some("old.mp3"));
    assert_eq!(row.model_id.as_deref(), Some("base.en"));
    assert!(row.source_path.is_none());
    assert!(row.import_method.is_none());
}

#[test]
fn import_method_accepts_only_known_values() {
    assert!(matches!(
        serde_json::from_str::<FileImportMethod>("\"drop\"").unwrap(),
        FileImportMethod::Drop
    ));
    assert!(matches!(
        serde_json::from_str::<FileImportMethod>("\"picker\"").unwrap(),
        FileImportMethod::Picker
    ));
    assert!(serde_json::from_str::<FileImportMethod>("\"made_up\"").is_err());
}

#[test]
fn concurrent_history_initialization_migrates_once_without_losing_rows() {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory = std::env::temp_dir().join(format!("taurscribe-history-race-{}-{nonce}", std::process::id()));
    std::fs::create_dir(&directory).unwrap();
    let path = directory.join("history.db");
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TABLE transcriptions (id INTEGER PRIMARY KEY, created_at TEXT NOT NULL, transcript TEXT NOT NULL, engine TEXT NOT NULL, duration_ms INTEGER, grammar_llm_used INTEGER NOT NULL);
            INSERT INTO transcriptions VALUES (1, '2026-09-29T10:00:00+00:00', 'Keep existing words', 'whisper', NULL, 0);").unwrap();
    }
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
    let workers: Vec<_> = (0..4)
        .map(|_| {
            let path = path.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                let conn = Connection::open(path).unwrap();
                barrier.wait();
                init_history_schema(&conn).unwrap();
                let rows = query_history(&conn, 25, 0, None).unwrap();
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].transcript, "Keep existing words");
                assert!(rows[0].source_path.is_none());
                assert!(rows[0].import_method.is_none());
            })
        })
        .collect();
    for worker in workers {
        worker.join().unwrap();
    }
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn kind_backfill_matches_insert_rule() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE transcriptions (id INTEGER PRIMARY KEY, audio_source TEXT);
         INSERT INTO transcriptions (audio_source) VALUES (NULL), ('microphone'), ('talk.mp3');
         ALTER TABLE transcriptions ADD COLUMN kind TEXT;",
    )
    .unwrap();
    conn.execute(
        &format!("UPDATE transcriptions SET kind = {KIND_FROM_SOURCE_SQL} WHERE kind IS NULL"),
        [],
    )
    .unwrap();
    let rows: Vec<(Option<String>, String)> = conn
        .prepare("SELECT audio_source, kind FROM transcriptions ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    for (source, kind) in rows {
        assert_eq!(kind, kind_for_source(source.as_deref()));
    }
    assert_eq!(kind_for_source(Some("talk.mp3")), "file");
}

#[test]
fn init_history_schema_errors_on_readonly_db_missing_archived_and_on_backfill_failure() {
    let dir = std::env::temp_dir().join(format!("taurscribe-history-ro-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("legacy.db");
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE transcriptions (id INTEGER PRIMARY KEY, created_at TEXT NOT NULL, transcript TEXT NOT NULL, engine TEXT NOT NULL, duration_ms INTEGER, grammar_llm_used INTEGER NOT NULL);
             INSERT INTO transcriptions VALUES (1, '2026-01-01T00:00:00Z', 'old', 'whisper', 100, 0);",
        )
        .unwrap();
    }
    let ro = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    assert!(init_history_schema(&ro).is_err());
    assert!(init_history_schema_in_tx(&ro).is_err());
    drop(ro);
    let _ = std::fs::remove_dir_all(&dir);

    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE transcriptions (id INTEGER PRIMARY KEY, created_at TEXT NOT NULL, transcript TEXT NOT NULL, engine TEXT NOT NULL, duration_ms INTEGER, grammar_llm_used INTEGER NOT NULL, kind TEXT);
         INSERT INTO transcriptions VALUES (1, '2026-01-01T00:00:00Z', 'old', 'whisper', 100, 0, NULL);
         CREATE TRIGGER block_kind_backfill BEFORE UPDATE OF kind ON transcriptions
         BEGIN SELECT RAISE(ABORT, 'backfill blocked'); END;",
    )
    .unwrap();
    let err = init_history_schema(&conn).unwrap_err();
    assert!(err.message().contains("backfill blocked"), "unexpected error: {err}");
}

#[test]
fn delete_history_entry_removes_owned_review_audio_only_after_commit() {
    let dir = std::env::temp_dir().join(format!("taurscribe-history-del-{:016x}", rand::random::<u64>()));
    let audio_root = dir.join("audio");
    std::fs::create_dir_all(&audio_root).unwrap();
    let owned = audio_root.join("dictation_0123456789abcdef0123456789abcdef.wav");
    let foreign = dir.join("dictation_0123456789abcdef0123456789abcdef.wav");
    std::fs::write(&owned, b"review audio").unwrap();
    std::fs::write(&foreign, b"outside file").unwrap();

    let conn = mem_db();
    let owned_id = insert_history(
        &conn,
        &NewHistoryRow {
            created_at: "2026-10-01T00:00:00Z",
            transcript: "with audio",
            engine: "whisper",
            ..Default::default()
        },
    )
    .unwrap();
    conn.execute(
        "UPDATE transcriptions SET review_audio_path=?2 WHERE id=?1",
        params![owned_id, owned.to_string_lossy()],
    )
    .unwrap();
    let foreign_id = insert_history(
        &conn,
        &NewHistoryRow {
            created_at: "2026-10-01T00:01:00Z",
            transcript: "foreign audio",
            engine: "whisper",
            ..Default::default()
        },
    )
    .unwrap();
    conn.execute(
        "UPDATE transcriptions SET review_audio_path=?2 WHERE id=?1",
        params![foreign_id, foreign.to_string_lossy()],
    )
    .unwrap();

    // If the DB delete aborts, the review audio must remain intact.
    conn.execute_batch(
        "CREATE TRIGGER block_delete BEFORE DELETE ON transcriptions
         BEGIN SELECT RAISE(ABORT, 'delete blocked'); END;",
    )
    .unwrap();
    assert!(delete_history_entry(&conn, owned_id, || Ok(audio_root.clone())).is_err());
    assert!(owned.exists(), "review audio must not be deleted when DB delete fails");
    assert_eq!(query_history(&conn, 10, 0, None).unwrap().len(), 2);

    conn.execute_batch("DROP TRIGGER block_delete;").unwrap();
    delete_history_entry(&conn, owned_id, || Ok(audio_root.clone())).unwrap();
    assert!(!owned.exists(), "owned review audio should be removed after commit");
    assert_eq!(query_history(&conn, 10, 0, None).unwrap().len(), 1);

    // A file outside the managed audio root must never be deleted.
    delete_history_entry(&conn, foreign_id, || Ok(audio_root.clone())).unwrap();
    assert!(foreign.exists(), "file outside meetings/audio must be left alone");
    assert_eq!(query_history(&conn, 10, 0, None).unwrap().len(), 0);

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_delete_called_off_keeps_the_dictation_and_its_recording() {
    let dir = std::env::temp_dir().join(format!("taurscribe-history-keep-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    let audio = dir.join("dictation_0123456789abcdef0123456789abcdef.wav");
    std::fs::write(&audio, b"review audio").unwrap();
    let conn = mem_db();
    let id = insert_history(
        &conn,
        &NewHistoryRow {
            created_at: "2026-10-01T00:00:00Z",
            transcript: "edited while syncing",
            engine: "whisper",
            ..Default::default()
        },
    )
    .unwrap();
    conn.execute(
        "UPDATE transcriptions SET review_audio_path=?2 WHERE id=?1",
        params![id, audio.to_string_lossy()],
    )
    .unwrap();

    // Sync calls a delete off when the dictation changed since it was read.
    let removed = delete_history_entry_if(&conn, id, || Ok(dir.clone()), |_| Ok(false)).unwrap();
    assert!(!removed);
    assert!(audio.exists());
    assert_eq!(query_history(&conn, 10, 0, None).unwrap().len(), 1);
    assert!(delete_history_entry_if(&conn, id, || Ok(dir.clone()), |_| Ok(true)).unwrap());
    assert!(!audio.exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

/// `save_transcript_history` inserts through `insert_history`. The same
/// `job_id` hits `ON CONFLICT(job_id) DO NOTHING` and returns the existing
/// row. A save with no job id is a new row. A later save that includes
/// `original_transcript` still updates that one row.
#[test]
fn ipc_lock_history_job_id_does_not_duplicate() {
    struct Cleanup {
        job: String,
        marker_a: String,
        marker_b: String,
    }
    impl Drop for Cleanup {
        fn drop(&mut self) {
            if let Ok(conn) = ensure_history_db() {
                let _ = conn.execute(
                    "DELETE FROM transcriptions WHERE job_id = ?1 OR transcript IN (?2, ?3)",
                    params![self.job.as_str(), self.marker_a.as_str(), self.marker_b.as_str()],
                );
            }
        }
    }

    let _guard = crate::app::test_profile::app_db_lock().lock_or_recover();
    let job = format!("ipc-lock-history-{}", std::process::id());
    let marker_a = format!("ipc-lock-plain-a-{}", std::process::id());
    let marker_b = format!("ipc-lock-plain-b-{}", std::process::id());
    let _cleanup = Cleanup {
        job: job.clone(),
        marker_a: marker_a.clone(),
        marker_b: marker_b.clone(),
    };

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let save = |transcript: String, job_id: Option<String>, original: Option<String>, completed: &str| {
                let completed = completed.to_string();
                async move {
                    save_transcript_history(
                        transcript,
                        "whisper".into(),
                        Some(1200),
                        false,
                        Some(30),
                        Some("whisper-tiny".into()),
                        Some("microphone".into()),
                        None,
                        None,
                        Some(completed),
                        job_id,
                        original,
                    )
                    .await
                    .unwrap();
                }
            };
            save(
                "first wording".into(),
                Some(job.clone()),
                None,
                "2026-12-04T20:00:00+00:00",
            )
            .await;
            save(
                "second wording".into(),
                Some(job.clone()),
                Some("raw second".into()),
                "2026-12-04T21:00:00+00:00",
            )
            .await;

            let conn = ensure_history_db().unwrap();
            let mine: Vec<_> = query_history(&conn, 100, 0, None)
                .unwrap()
                .into_iter()
                .filter(|row| row.job_id.as_deref() == Some(job.as_str()))
                .collect();
            assert_eq!(mine.len(), 1);
            assert_eq!(mine[0].transcript, "first wording");
            assert!(mine[0].created_at.starts_with("2026-12-04T20:00:00"));
            assert_eq!(mine[0].original_transcript.as_deref(), Some("raw second"));
            assert!(mine[0].cleaned_transcript.is_none());

            save(marker_a.clone(), None, None, "2026-12-04T22:00:00+00:00").await;
            save(marker_b.clone(), None, None, "2026-12-04T22:00:01+00:00").await;
            let plains: Vec<_> = query_history(&ensure_history_db().unwrap(), 100, 0, None)
                .unwrap()
                .into_iter()
                .filter(|row| row.transcript == marker_a || row.transcript == marker_b)
                .map(|row| row.transcript)
                .collect();
            assert_eq!(plains.len(), 2);
        });
}

#[cfg(test)]
mod query_plan_tests {
    use super::*;

    #[test]
    fn the_history_page_reads_in_index_order_without_sorting_the_table() {
        let conn = Connection::open_in_memory().unwrap();
        init_history_schema(&conn).unwrap();
        let plan: Vec<String> = conn
        .prepare("EXPLAIN QUERY PLAN SELECT id FROM transcriptions ORDER BY julianday(created_at) DESC, id DESC LIMIT 50")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(3))
        .unwrap()
        .map(Result::unwrap)
        .collect();
        assert!(
            plan.iter().any(|step| step.contains("idx_transcriptions_completed")),
            "{plan:?}"
        );
        assert!(!plan.iter().any(|step| step.contains("TEMP B-TREE")), "{plan:?}");
    }

    #[test]
    fn kind_for_source_agrees_with_kind_from_source_sql() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE transcriptions (id INTEGER PRIMARY KEY, audio_source TEXT);
         INSERT INTO transcriptions (audio_source) VALUES (NULL), ('microphone'), ('talk.mp3'), ('');",
        )
        .unwrap();
        let rows: Vec<(Option<String>, String)> = conn
            .prepare(&format!(
                "SELECT audio_source, {KIND_FROM_SOURCE_SQL} FROM transcriptions ORDER BY id"
            ))
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(rows.len(), 4);
        for (source, kind) in rows {
            assert_eq!(kind, kind_for_source(source.as_deref()));
        }
    }
}

#[test]
fn a_dictation_whose_review_copy_cannot_be_kept_still_saves_its_text() {
    let _guard = crate::app::test_profile::app_db_lock().lock_or_recover();
    let text = format!("review copy unavailable {}", rand::random::<u64>());
    let missing = std::env::temp_dir().join(format!("taurscribe-missing-{:016x}.wav", rand::random::<u64>()));
    let id = record_dictation_with_audio(&text, "whisper", Some(1000), Some(10), None, missing.to_str()).unwrap();
    let conn = ensure_history_db().unwrap();
    let (saved, audio): (String, Option<String>) = conn
        .query_row(
            "SELECT transcript, review_audio_path FROM transcriptions WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(saved, text);
    assert_eq!(audio, None);
    conn.execute("DELETE FROM transcriptions WHERE id=?1", [id]).unwrap();
}
