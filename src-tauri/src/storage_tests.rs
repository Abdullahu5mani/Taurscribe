use super::move_ops::{
    publish_recordings_move, recover_recordings_move, remove_verified_sources, rewrite_recording_paths_in_db,
    run_guarded_location_switch, MoveJournal, Mover,
};
use super::speed::measure;
use super::usage::{app_dir_bytes, breakdown_for, data_size};
use super::*;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Barrier,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("ts-{name}-{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn has_prefix_entry(dir: &Path, prefix: &str) -> bool {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .any(|e| e.file_name().to_string_lossy().starts_with(prefix))
}

fn has_suffix_entry(dir: &Path, suffix: &str) -> bool {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .any(|e| e.file_name().to_string_lossy().ends_with(suffix))
}

#[test]
fn speed_test_runs_and_cleans_up() {
    let dir = TempDir::new("speed");
    let r = measure(dir.path()).unwrap();
    assert!(r.write_mb_s > 0.0 && r.read_mb_s > 0.0);
    assert!(!has_prefix_entry(dir.path(), ".taurscribe-speed-test"));
}

#[test]
fn concurrent_speed_tests_on_same_folder_succeed_and_clean_up() {
    let dir = TempDir::new("speed-concurrent");
    let barrier = Arc::new(Barrier::new(2));
    let workers: Vec<_> = (0..2)
        .map(|_| {
            let path = dir.path().to_path_buf();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                measure(&path)
            })
        })
        .collect();
    for worker in workers {
        let r = worker.join().unwrap().unwrap();
        assert!(r.write_mb_s > 0.0 && r.read_mb_s > 0.0);
    }
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn write_atomic_handles_concurrent_writes_and_same_stem_siblings() {
    let dir = TempDir::new("write-atomic");
    let target = dir.path().join("state.json");
    let sibling = dir.path().join("state.bak");
    let barrier = Arc::new(Barrier::new(6));

    let mut workers = Vec::new();
    for id in 0..4usize {
        let target = target.clone();
        let barrier = barrier.clone();
        workers.push(std::thread::spawn(move || {
            barrier.wait();
            for iter in 0..25usize {
                let payload = serde_json::json!({
                    "writer": id,
                    "iter": iter,
                    "padding": "x".repeat(512),
                })
                .to_string();
                let res = write_atomic(&target, payload.as_bytes());
                #[cfg(unix)]
                res.unwrap();
                #[cfg(windows)]
                if let Err(e) = res {
                    assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied, "unexpected error: {e}");
                }
            }
        }));
    }
    for id in 0..2usize {
        let sibling = sibling.clone();
        let barrier = barrier.clone();
        workers.push(std::thread::spawn(move || {
            barrier.wait();
            for iter in 0..25usize {
                let body = format!("sibling-{id}-{iter}");
                let res = write_atomic(&sibling, body.as_bytes());
                #[cfg(unix)]
                res.unwrap();
                #[cfg(windows)]
                if let Err(e) = res {
                    assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied, "unexpected error: {e}");
                }
            }
        }));
    }
    for worker in workers {
        worker.join().unwrap();
    }

    let final_json: serde_json::Value = serde_json::from_slice(&std::fs::read(&target).unwrap()).unwrap();
    assert_eq!(final_json["padding"].as_str().map(str::len), Some(512));
    assert!(std::fs::read_to_string(&sibling).unwrap().starts_with("sibling-"));
    assert!(!has_suffix_entry(dir.path(), ".tmp"), "leftover .tmp files found");
}

#[test]
fn write_atomic_cleans_up_temp_file_on_failure() {
    let dir = TempDir::new("write-atomic-fail");
    // Renaming a file over an existing directory fails on all platforms.
    let target_dir = dir.path().join("occupied");
    std::fs::create_dir(&target_dir).unwrap();
    assert!(write_atomic(&target_dir, b"cannot replace directory").is_err());
    assert!(!has_suffix_entry(dir.path(), ".tmp"), "temp file leaked after rename error");
}

#[test]
fn guarded_location_switch_validates_before_unload_and_publishes_after_guards_drop() {
    struct DropGuard(Arc<AtomicBool>);
    impl Drop for DropGuard {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    // 1. Same-folder target: no copy, so models stay loaded.
    let dir = TempDir::new("switch-order");
    let old = dir.path().join("models");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("weights.bin"), b"model-bytes").unwrap();
    let unloaded_called = Arc::new(AtomicBool::new(false));
    let mut published = None;
    let dropped = Arc::new(AtomicBool::new(false));
    run_guarded_location_switch(
        DropGuard(dropped.clone()),
        old.clone(),
        old.clone(),
        true,
        |_| {
            unloaded_called.store(true, Ordering::SeqCst);
            Ok((true, true))
        },
        |plan| {
            assert!(plan.copy_bytes.is_none());
            Ok(())
        },
        |asr, llm| published = Some((asr, llm, dropped.load(Ordering::SeqCst))),
    )
    .unwrap();
    assert!(!unloaded_called.load(Ordering::SeqCst));
    assert_eq!(published, Some((false, false, true)));

    // 2. Conflicting destination file: preflight fails before unload.
    let conflict = dir.path().join("conflict");
    std::fs::create_dir_all(&conflict).unwrap();
    std::fs::write(conflict.join("weights.bin"), b"different!!").unwrap();
    let unloaded_called = Arc::new(AtomicBool::new(false));
    let mut published = None;
    let dropped = Arc::new(AtomicBool::new(false));
    let err = run_guarded_location_switch(
        DropGuard(dropped.clone()),
        old.clone(),
        conflict,
        true,
        |_| {
            unloaded_called.store(true, Ordering::SeqCst);
            Ok((true, true))
        },
        |_| Ok(()),
        |asr, llm| published = Some((asr, llm, dropped.load(Ordering::SeqCst))),
    )
    .unwrap_err();
    assert!(err.contains("different file"), "unexpected error: {err}");
    assert!(!unloaded_called.load(Ordering::SeqCst));
    assert_eq!(published, Some((false, false, true)));

    // 3. Target inside old folder: preflight fails before unload.
    let unloaded_called = Arc::new(AtomicBool::new(false));
    let dropped = Arc::new(AtomicBool::new(false));
    assert!(run_guarded_location_switch(
        DropGuard(dropped),
        old.clone(),
        old.join("nested"),
        true,
        |_| {
            unloaded_called.store(true, Ordering::SeqCst);
            Ok((true, true))
        },
        |_| Ok(()),
        |_, _| {},
    )
    .is_err());
    assert!(!unloaded_called.load(Ordering::SeqCst));

    // 4. Valid copy: unload runs while guard is held; notifications publish only after guard drops,
    //    even if the copy/apply step fails afterward.
    let valid_dst = dir.path().join("target");
    let dropped = Arc::new(AtomicBool::new(false));
    let mut unload_saw_guard_alive = false;
    let mut publish_saw_guard_dropped = false;
    let mut published_flags = (false, false);
    let err = run_guarded_location_switch(
        DropGuard(dropped.clone()),
        old,
        valid_dst,
        true,
        |guard| {
            unload_saw_guard_alive = !guard.0.load(Ordering::SeqCst);
            Ok((true, true))
        },
        |plan| {
            assert_eq!(plan.copy_bytes, Some(11));
            assert!(!dropped.load(Ordering::SeqCst));
            Err::<(), String>("simulated copy failure".into())
        },
        |asr, llm| {
            publish_saw_guard_dropped = dropped.load(Ordering::SeqCst);
            published_flags = (asr, llm);
        },
    )
    .unwrap_err();
    assert_eq!(err, "simulated copy failure");
    assert!(unload_saw_guard_alive, "unload must run while exclusion guard is held");
    assert!(
        publish_saw_guard_dropped,
        "MODEL_UNLOADED / GRAMMAR_LLM_UNLOADED must publish only after guards drop"
    );
    assert_eq!(published_flags, (true, true));
}

fn db_with_paths(audio: &[&str], snippets: &str) -> rusqlite::Connection {
    let conn = crate::test_support::meetings_db();
    for (i, a) in audio.iter().enumerate() {
        conn.execute(
            "INSERT INTO meetings (session_id, title, platform, app_name, url, created_at, duration_ms, audio_path, transcript_raw, category)
             VALUES (?1, 't', 'p', 'a', '', '', 0, ?2, '', 'general')",
            rusqlite::params![format!("s{i}"), a],
        )
        .unwrap();
    }
    conn.execute(
        "INSERT INTO meeting_turns (meeting_id, speaker_id, speaker_name, start_ms, end_ms, channel, text, snippet_path, candidate_snippets)
         VALUES (1, 'x', 'X', 0, 1, 1, '', NULL, ?1)",
        [snippets],
    )
    .unwrap();
    conn
}

/// `base` joined with `rest` the way this OS joins paths (a backslash on
/// Windows), as the move code writes them.
fn native(base: &str, rest: &str) -> String {
    Path::new(base).join(rest).to_string_lossy().into_owned()
}

fn audio_paths(conn: &rusqlite::Connection) -> Vec<String> {
    conn.prepare("SELECT audio_path FROM meetings ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn a_failed_settings_save_puts_the_recording_paths_back() {
    let dir = TempDir::new("journal-save-fails");
    let journal = dir.path().join("storage-move.json");
    let mut conn = db_with_paths(&[&native("/data/meetings", "a.webm")], "[]");
    let entry = MoveJournal {
        old: "/data/meetings".into(),
        new: "/ext/rec".into(),
    };
    let err = publish_recordings_move(
        &journal,
        &entry,
        &mut |from, to| rewrite_recording_paths_in_db(&mut conn, from, to),
        || Err("disk full".into()),
    )
    .unwrap_err();
    assert_eq!(err, "disk full");
    assert_eq!(audio_paths(&conn), [native("/data/meetings", "a.webm")]);
    assert!(!journal.exists());
}

#[test]
fn recovering_the_move_before_compression_keeps_playback_reachable() {
    let _serial = crate::meeting_audio::COMPRESS_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let root = TempDir::new("move-before-compress");
    let old = root.path().join("old");
    let new = root.path().join("new");
    for dir in [&old, &new] {
        std::fs::create_dir_all(dir.join("audio")).unwrap();
    }
    let wav = old.join("audio/meeting_1.wav");
    let mut writer = hound::WavWriter::create(
        &wav,
        hound::WavSpec {
            channels: 1,
            sample_rate: 16000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        },
    )
    .unwrap();
    for i in 0..16000 {
        writer.write_sample(((i as f32 * 0.05).sin() * 3000.0) as i16).unwrap();
    }
    writer.finalize().unwrap();
    std::fs::copy(&wav, new.join("audio/meeting_1.wav")).unwrap();
    let mut conn = db_with_paths(&[wav.to_str().unwrap()], "[]");
    let journal = root.path().join("storage-move.json");
    write_atomic(
        &journal,
        &serde_json::to_vec(&MoveJournal {
            old: old.clone(),
            new: new.clone(),
        })
        .unwrap(),
    )
    .unwrap();
    rewrite_recording_paths_in_db(&mut conn, &old, &new).unwrap();
    recover_recordings_move(&journal, &old, &mut |from, to| {
        rewrite_recording_paths_in_db(&mut conn, from, to)
    })
    .unwrap();
    assert_eq!(crate::commands::meetings::compress_legacy_meeting_audio(&conn), 1);
    let paths = audio_paths(&conn);
    assert!(Path::new(&paths[0]).is_file(), "unreachable playback: {paths:?}");
    assert!(Path::new(&paths[0]).starts_with(&old));
}

#[test]
fn a_published_move_leaves_no_journal() {
    let dir = TempDir::new("journal-saved");
    let journal = dir.path().join("storage-move.json");
    let mut conn = db_with_paths(&[&native("/data/meetings", "a.webm")], "[]");
    let entry = MoveJournal {
        old: "/data/meetings".into(),
        new: "/ext/rec".into(),
    };
    publish_recordings_move(
        &journal,
        &entry,
        &mut |from, to| rewrite_recording_paths_in_db(&mut conn, from, to),
        || Ok(()),
    )
    .unwrap();
    assert_eq!(audio_paths(&conn), [native("/ext/rec", "a.webm")]);
    assert!(!journal.exists());
}

#[test]
fn a_move_interrupted_before_the_switch_was_saved_is_undone_at_start() {
    // The app stopped after the paths were rewritten, before storage.json
    // (still naming the old folder) was saved.
    let dir = TempDir::new("journal-interrupted");
    let journal = dir.path().join("storage-move.json");
    let mut conn = db_with_paths(&[&native("/ext/rec", "a.webm")], "[]");
    std::fs::write(
        &journal,
        serde_json::to_vec(&MoveJournal {
            old: "/data/meetings".into(),
            new: "/ext/rec".into(),
        })
        .unwrap(),
    )
    .unwrap();

    recover_recordings_move(&journal, Path::new("/data/meetings"), &mut |from, to| {
        rewrite_recording_paths_in_db(&mut conn, from, to)
    })
    .unwrap();
    assert_eq!(audio_paths(&conn), [native("/data/meetings", "a.webm")]);
    assert!(!journal.exists());
}

#[test]
fn a_move_that_finished_is_left_alone_at_start() {
    let dir = TempDir::new("journal-finished");
    let journal = dir.path().join("storage-move.json");
    let mut conn = db_with_paths(&[&native("/ext/rec", "a.webm")], "[]");
    std::fs::write(
        &journal,
        serde_json::to_vec(&MoveJournal {
            old: "/data/meetings".into(),
            new: "/ext/rec".into(),
        })
        .unwrap(),
    )
    .unwrap();
    recover_recordings_move(&journal, Path::new("/ext/rec"), &mut |from, to| {
        rewrite_recording_paths_in_db(&mut conn, from, to)
    })
    .unwrap();
    assert_eq!(audio_paths(&conn), [native("/ext/rec", "a.webm")]);
    assert!(!journal.exists());
    // No journal: nothing to do.
    recover_recordings_move(&journal, Path::new("/ext/rec"), &mut |_, _| {
        panic!("rewrote without a journal")
    })
    .unwrap();
}

#[test]
fn rewrite_paths_moves_only_old_folder_preserves_json_and_is_repeatable() {
    let root = TempDir::new("rewrite-paths");
    let old = root.path().join("recordings");
    let new = root.path().join("moved recordings");
    let old_audio = old.join("audio").join("meeting.wav");
    let new_audio = new.join("audio").join("meeting.wav");
    let outside = root.path().join("recordings-old").join("outside.wav");
    let old_snippet = old.join("snippets").join("a.wav");
    let new_snippet = new.join("snippets").join("a.wav");

    let mut conn = crate::test_support::meetings_db();
    for (i, audio) in [
        old_audio.to_string_lossy().into_owned(),
        outside.to_string_lossy().into_owned(),
        old.to_string_lossy().into_owned(),
    ]
    .iter()
    .enumerate()
    {
        conn.execute(
            "INSERT INTO meetings (session_id, title, platform, app_name, url, created_at, duration_ms, audio_path, transcript_raw, category)
             VALUES (?1, 't', 'p', 'a', '', '', 0, ?2, '', 'general')",
            rusqlite::params![format!("s{i}"), audio],
        )
        .unwrap();
    }
    let candidates =
        serde_json::to_string(&[old_snippet.to_string_lossy(), outside.to_string_lossy()]).unwrap();
    conn.execute(
        "INSERT INTO meeting_turns (meeting_id, speaker_id, speaker_name, start_ms, end_ms, channel, text, snippet_path, candidate_snippets)
         VALUES (1, 'x', 'X', 0, 1, 1, '', ?1, ?2)",
        rusqlite::params![old_snippet.to_string_lossy().as_ref(), candidates],
    )
    .unwrap();

    for _ in 0..2 {
        rewrite_recording_paths_in_db(&mut conn, &old, &new).unwrap();
    }
    assert_eq!(
        audio_paths(&conn),
        [
            new_audio.to_string_lossy().into_owned(),
            outside.to_string_lossy().into_owned(),
            new.to_string_lossy().into_owned(),
        ]
    );
    let (snippet, cands): (String, String) = conn
        .query_row(
            "SELECT snippet_path, candidate_snippets FROM meeting_turns",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(snippet, new_snippet.to_string_lossy());
    assert_eq!(
        serde_json::from_str::<Vec<String>>(&cands).unwrap(),
        [new_snippet.to_string_lossy(), outside.to_string_lossy()]
    );
}

#[cfg(unix)]
#[test]
fn rewrite_paths_does_not_repeat_when_new_path_extends_old() {
    let mut conn = db_with_paths(&["/data/meetings/a.webm"], r#"["/data/meetings/s1.wav"]"#);
    rewrite_recording_paths_in_db(&mut conn, Path::new("/data/meetings/"), Path::new("/data/meetings-ext"))
        .unwrap();
    assert_eq!(audio_paths(&conn), ["/data/meetings-ext/a.webm"]);
    let cands: String = conn
        .query_row("SELECT candidate_snippets FROM meeting_turns", [], |r| r.get(0))
        .unwrap();
    assert_eq!(cands, r#"["/data/meetings-ext/s1.wav"]"#);
}

#[test]
fn rewrite_paths_tolerates_missing_tables() {
    let mut conn = rusqlite::Connection::open_in_memory().unwrap();
    rewrite_recording_paths_in_db(&mut conn, Path::new("/a"), Path::new("/b")).unwrap();
}

#[test]
fn path_migration_rolls_back_if_any_column_update_fails() {
    let mut conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE meetings (audio_path TEXT);
         CREATE TABLE speaker_vault (snippet_path TEXT, candidate_snippets TEXT);
         INSERT INTO meetings VALUES ('/tmp/meetings/audio/a.wav');
         INSERT INTO speaker_vault VALUES ('/tmp/meetings/snippets/a.wav', NULL);
         CREATE TRIGGER reject_snippet_update BEFORE UPDATE OF snippet_path ON speaker_vault
         BEGIN SELECT RAISE(ABORT, 'blocked'); END;",
    )
    .unwrap();
    assert!(
        rewrite_recording_paths_in_db(&mut conn, Path::new("/tmp/meetings"), Path::new("/tmp/meetings2")).is_err()
    );
    let meeting_path: String = conn
        .query_row("SELECT audio_path FROM meetings", [], |row| row.get(0))
        .unwrap();
    assert_eq!(meeting_path, "/tmp/meetings/audio/a.wav");
}

#[test]
fn move_and_rollback_include_voiceprints_caches_and_nested_undo_paths() {
    let mut conn = crate::test_support::meetings_db();
    let old = Path::new("/old");
    let new = Path::new("/new");
    let clip = old.join("voicebank/clip.wav").to_string_lossy().into_owned();
    let voice = old.join("voicebank/clip_voice.wav").to_string_lossy().into_owned();
    let expected = new.join("voicebank/clip.wav").to_string_lossy().into_owned();
    conn.execute(
        "INSERT INTO speaker_voiceprints(person_id,embedding_json,clip_path,created_at) VALUES('alice','[1]',?1,'')",
        [&clip],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO voice_file_prints(path,embedding_json) VALUES(?1,'[1]')",
        [&voice],
    )
    .unwrap();
    let turns = serde_json::json!([{"turn_id":1,"speaker_id":"guest","speaker_name":"Guest","channel":1,"snippet_path":clip,"candidate_snippets":serde_json::to_string(&vec![&clip,"/external/keep.wav"]).unwrap(),"current_snippet_idx":0}]);
    // The merge row references a meeting (foreign key), so create meeting 1.
    conn.execute("INSERT INTO meetings(id,session_id,title,platform,app_name,url,created_at,duration_ms,transcript_raw,category) VALUES(1,'s','t','p','a','','',0,'','general')", []).unwrap();
    conn.execute("INSERT INTO meeting_speaker_merges(meeting_id,from_speaker_id,from_speaker_name,into_speaker_id,into_speaker_name,turns_json,created_at) VALUES(1,'guest','Guest','alice','Alice',?1,'')", [turns.to_string()]).unwrap();
    rewrite_recording_paths_in_db(&mut conn, old, new).unwrap();
    assert_eq!(
        conn.query_row("SELECT clip_path FROM speaker_voiceprints", [], |r| r.get::<_, String>(0))
            .unwrap(),
        expected
    );
    assert_eq!(
        conn.query_row("SELECT path FROM voice_file_prints", [], |r| r.get::<_, String>(0))
            .unwrap(),
        new.join("voicebank/clip_voice.wav").to_string_lossy()
    );
    let moved: serde_json::Value = serde_json::from_str(
        &conn
            .query_row("SELECT turns_json FROM meeting_speaker_merges", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap(),
    )
    .unwrap();
    assert_eq!(moved[0]["snippet_path"], expected);
    assert_eq!(
        serde_json::from_str::<Vec<String>>(moved[0]["candidate_snippets"].as_str().unwrap()).unwrap(),
        vec![expected, "/external/keep.wav".into()]
    );
    rewrite_recording_paths_in_db(&mut conn, new, old).unwrap();
    let restored: serde_json::Value = serde_json::from_str(
        &conn
            .query_row("SELECT turns_json FROM meeting_speaker_merges", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap(),
    )
    .unwrap();
    assert_eq!(restored, turns);
    assert_eq!(
        conn.query_row("SELECT clip_path FROM speaker_voiceprints", [], |r| r.get::<_, String>(0))
            .unwrap(),
        clip
    );
}

#[test]
fn review_audio_paths_move_and_roll_back_without_changing_import_sources() {
    let mut conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch("CREATE TABLE transcriptions(id INTEGER PRIMARY KEY,review_audio_path TEXT,source_path TEXT);INSERT INTO transcriptions VALUES(1,'/old/audio/dictation_test.wav','/external/source.wav');").unwrap();
    rewrite_recording_paths_in_db(&mut conn, Path::new("/old"), Path::new("/new")).unwrap();
    assert_eq!(
        conn.query_row("SELECT review_audio_path FROM transcriptions", [], |r| r.get::<_, String>(0))
            .unwrap(),
        // Joined with the platform's separator (`/new\audio/…` on Windows).
        Path::new("/new").join("audio/dictation_test.wav").to_string_lossy()
    );
    rewrite_recording_paths_in_db(&mut conn, Path::new("/new"), Path::new("/old")).unwrap();
    assert_eq!(
        conn.query_row("SELECT review_audio_path FROM transcriptions", [], |r| r.get::<_, String>(0))
            .unwrap(),
        Path::new("/old").join("audio/dictation_test.wav").to_string_lossy()
    );
    assert_eq!(
        conn.query_row("SELECT source_path FROM transcriptions", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "/external/source.wav"
    );
}

#[test]
fn nearest_existing_walks_up_to_a_real_folder() {
    let tmp = std::env::temp_dir();
    assert_eq!(
        nearest_existing(&tmp.join("no-such-dir-ts").join("deeper")),
        Some(tmp.clone())
    );
    assert_eq!(nearest_existing(&tmp), Some(tmp));
}

#[test]
fn dir_size_counts_nested_files() {
    let root = TempDir::new("size");
    std::fs::create_dir_all(root.path().join("x/y")).unwrap();
    std::fs::write(root.path().join("a"), [0u8; 10]).unwrap();
    std::fs::write(root.path().join("x/y/b"), [0u8; 5]).unwrap();
    assert_eq!(dir_size(root.path()), 15);
    assert_eq!(dir_size(&root.path().join("missing")), 0);
}

#[test]
fn windows_shared_program_dir_partitions_data_and_app_files_without_double_counting() {
    let root = TempDir::new("data-size");
    for dir in ["models", "meetings", "logs"] {
        std::fs::create_dir_all(root.path().join(dir)).unwrap();
    }
    std::fs::write(root.path().join("models/m.gguf"), [0u8; 1000]).unwrap();
    std::fs::write(root.path().join("meetings/a.wav"), [0u8; 500]).unwrap();
    std::fs::write(root.path().join("logs/taurscribe.log"), [0u8; 20]).unwrap();
    std::fs::write(root.path().join("settings.json"), [0u8; 11]).unwrap();
    std::fs::write(root.path().join("storage.json"), [0u8; 13]).unwrap();
    std::fs::write(root.path().join("sync.json"), [0u8; 17]).unwrap();
    std::fs::write(root.path().join("transcript_history.db"), [0u8; 7]).unwrap();
    std::fs::write(root.path().join("transcript_history.db-wal"), [0u8; 19]).unwrap();
    std::fs::write(root.path().join("transcript_history.db-shm"), [0u8; 23]).unwrap();
    std::fs::write(root.path().join("ggml-cuda.dll"), [0u8; 300]).unwrap();
    std::fs::write(root.path().join("taurscribe.exe"), [0u8; 400]).unwrap();

    let skip = [root.path().join("models"), root.path().join("meetings")];
    let expected_data = 20 + 11 + 13 + 17 + 7 + 19 + 23;
    let expected_app = 300 + 400;

    // Windows: program files and data share the same folder and must be disjoint.
    assert_eq!(app_dir_bytes(root.path()), expected_app);
    assert_eq!(data_size(root.path(), &skip, Some(root.path())), expected_data);
    // Mac/separate install dir: every non-skipped file in root counts as data.
    assert_eq!(data_size(root.path(), &skip, None), expected_data + expected_app);
}

#[test]
fn storage_breakdown_returns_zero_for_unavailable_custom_drive_without_creating_dirs() {
    let root = TempDir::new("breakdown-unplugged");
    std::fs::write(root.path().join("transcript_history.db"), [0u8; 42]).unwrap();

    let missing_base: Option<PathBuf> = {
        #[cfg(target_os = "macos")]
        {
            Some(PathBuf::from(format!(
                "/Volumes/taurscribe-unmounted-{:016x}",
                rand::random::<u64>()
            )))
        }
        #[cfg(target_os = "windows")]
        {
            ('D'..='Z')
                .rev()
                .map(|letter| PathBuf::from(format!("{letter}:\\")))
                .find(|drive| !drive.exists())
                .map(|drive| drive.join(format!("taurscribe-unmounted-{:016x}", rand::random::<u64>())))
        }
        #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
        {
            Some(PathBuf::from(format!(
                "/taurscribe-unmounted-{:016x}",
                rand::random::<u64>()
            )))
        }
    };
    let Some(missing_base) = missing_base else {
        return;
    };
    let missing_models = missing_base.join("models");
    let missing_recordings = missing_base.join("recordings");
    assert!(!area_available(&missing_models, true));
    assert!(!area_available(&missing_recordings, true));

    let breakdown = breakdown_for(
        root.path(),
        (&missing_models, true),
        (&missing_recordings, true),
        None,
        123,
    );
    assert_eq!(breakdown.app_bytes, 123);
    assert_eq!(breakdown.models_bytes, 0);
    assert_eq!(breakdown.recordings_bytes, 0);
    assert_eq!(breakdown.data_bytes, 42);
    assert!(!missing_models.exists());
    assert!(!missing_recordings.exists());
}

#[test]
fn move_contents_moves_nested_files_and_keeps_existing() {
    let root = TempDir::new("move");
    let (src, dst) = (root.path().join("a"), root.path().join("b"));
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    std::fs::write(src.join("one.bin"), b"hello").unwrap();
    std::fs::write(src.join("sub").join("two.bin"), b"world!").unwrap();
    std::fs::write(dst.join("one.bin"), b"hello").unwrap(); // already present
    let mut m = Mover::new(&|_, _| {}, 11);
    m.copy_contents(&src, &dst).unwrap();
    assert_eq!(std::fs::read(dst.join("sub").join("two.bin")).unwrap(), b"world!");
    assert!(src.join("one.bin").exists());
    remove_verified_sources(&src, &dst, &m.verified).unwrap();
    assert!(!src.join("one.bin").exists() && !src.join("sub").exists());
}

#[test]
fn move_refuses_same_size_different_content() {
    let root = TempDir::new("move-conflict");
    let (src, dst) = (root.path().join("a"), root.path().join("b"));
    std::fs::create_dir_all(&src).unwrap();
    std::fs::create_dir_all(&dst).unwrap();
    std::fs::write(src.join("recording.wav"), b"one!").unwrap();
    std::fs::write(dst.join("recording.wav"), b"two!").unwrap();
    let mut mover = Mover::new(&|_, _| {}, 4);
    assert!(Mover::check_conflicts(&src, &dst).is_err());
    assert!(mover.copy_contents(&src, &dst).is_err());
    assert_eq!(std::fs::read(src.join("recording.wav")).unwrap(), b"one!");
    assert_eq!(std::fs::read(dst.join("recording.wav")).unwrap(), b"two!");
}

#[test]
fn vm_nested_conflict_is_found_before_any_file_is_copied() {
    let root = TempDir::new("vm-conflict");
    let (src, dst) = (root.path().join("source"), root.path().join("destination"));
    std::fs::create_dir_all(src.join("nested")).unwrap();
    std::fs::create_dir_all(dst.join("nested")).unwrap();
    std::fs::write(src.join("first.wav"), b"safe to copy").unwrap();
    std::fs::write(src.join("nested").join("last.wav"), b"original").unwrap();
    std::fs::write(dst.join("nested").join("last.wav"), b"conflict").unwrap();

    assert!(Mover::check_conflicts(&src, &dst).is_err());
    assert!(!dst.join("first.wav").exists());
    assert_eq!(std::fs::read(src.join("nested").join("last.wav")).unwrap(), b"original");
    assert_eq!(std::fs::read(dst.join("nested").join("last.wav")).unwrap(), b"conflict");
}

#[test]
fn vm_failed_copy_keeps_both_files_and_removes_staging_file() {
    let root = TempDir::new("vm-stage");
    let src = root.path().join("source.wav");
    let dst = root.path().join("destination.wav");
    std::fs::write(&src, b"original audio").unwrap();
    std::fs::write(&dst, b"other audio").unwrap();
    let mut mover = Mover::new(&|_, _| {}, 14);
    assert!(mover.copy_file(&src, &dst).is_err());
    assert_eq!(std::fs::read(&src).unwrap(), b"original audio");
    assert_eq!(std::fs::read(&dst).unwrap(), b"other audio");
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 2);
}

#[test]
fn recordings_move_and_background_meeting_work_exclude_each_other() {
    let gate = RecordingsGate::new();

    // A move can't start while a sync pass or maintenance holds the folder.
    let work = gate.hold();
    assert!(gate.begin_move().is_err());
    drop(work);

    // Work started during a move waits until the move is done.
    let moving = gate.begin_move().unwrap();
    let started = AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            let _work = gate.hold();
            started.store(true, Ordering::SeqCst);
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!started.load(Ordering::SeqCst), "work ran during a recordings move");
        drop(moving);
    });
    assert!(started.load(Ordering::SeqCst));
    assert!(gate.begin_move().is_ok());
}

fn set_mtime(path: &Path, secs_ago: u64) {
    let when = std::time::SystemTime::now() - std::time::Duration::from_secs(secs_ago);
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(when)
        .unwrap();
}

#[test]
fn a_copied_recording_keeps_its_modified_time() {
    let root = TempDir::new("copy-mtime");
    let src = root.path().join("a.webm");
    let dst = root.path().join("b.webm");
    std::fs::write(&src, b"recording").unwrap();
    set_mtime(&src, 86_400);
    Mover::new(&|_, _| {}, 9).copy_file(&src, &dst).unwrap();
    let modified = |p: &Path| std::fs::metadata(p).unwrap().modified().unwrap();
    assert_eq!(modified(&dst), modified(&src));
}

#[test]
fn recording_keys_follow_a_recordings_move() {
    let root = TempDir::new("move-keys");
    let old = root.path().join("old");
    let new = root.path().join("new");
    std::fs::create_dir_all(old.join("audio")).unwrap();
    std::fs::create_dir_all(new.join("audio")).unwrap();
    let (old_a, old_b) = (old.join("audio/a.webm"), old.join("audio/b.webm"));
    std::fs::write(&old_a, b"recording a").unwrap();
    std::fs::write(&old_b, b"recording b").unwrap();
    set_mtime(&old_a, 86_400);
    set_mtime(&old_b, 86_400);
    let key = |p: &Path| crate::commands::align::audio_key(&p.to_string_lossy()).unwrap();
    let valid = key(&old_a);
    // Word timings worked out for an earlier version of b: they must stay stale.
    let stale = format!("{}:3:12345", old_b.to_string_lossy());

    // The move wrote fresh copies, so their modified times differ.
    let (new_a, new_b) = (new.join("audio/a.webm"), new.join("audio/b.webm"));
    std::fs::write(&new_a, b"recording a").unwrap();
    std::fs::write(&new_b, b"recording b").unwrap();
    assert_ne!(key(&new_a), valid.replace(&*old.to_string_lossy(), &new.to_string_lossy()));

    let mut conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE meeting_word_timings(turn_id INTEGER PRIMARY KEY,text TEXT,start_ms INTEGER,end_ms INTEGER,audio_key TEXT NOT NULL,language TEXT,words TEXT);
         CREATE TABLE meeting_sync_state(session_id TEXT PRIMARY KEY,local_hash TEXT,remote_hash TEXT,audio_key TEXT,audio_sha TEXT,synced_at TEXT);",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO meeting_word_timings VALUES(1,'Hi',0,1,?1,'en','[]'),(2,'Yo',0,1,?2,'en','[]')",
        [&valid, &stale],
    )
    .unwrap();
    conn.execute("INSERT INTO meeting_sync_state VALUES('m1','l','r',?1,'sha','')", [&valid])
        .unwrap();
    rewrite_recording_paths_in_db(&mut conn, &old, &new).unwrap();
    let timing = |id: i64| -> String {
        conn.query_row("SELECT audio_key FROM meeting_word_timings WHERE turn_id=?1", [id], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(timing(1), key(&new_a));
    assert_eq!(timing(2), format!("{}:3:12345", new_b.to_string_lossy()));
    let synced: String = conn
        .query_row("SELECT audio_key FROM meeting_sync_state", [], |r| r.get(0))
        .unwrap();
    assert_eq!(synced, key(&new_a));
}
