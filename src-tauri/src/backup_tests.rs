use super::*;
use crate::lock::Recover as _;
use std::io::Write;

#[test]
fn paths_in_the_meetings_folder_move_to_this_computers() {
    let new = Path::new("/Users/b/Library/Application Support/Taurscribe/meetings");
    let old = "/Users/a/Library/Application Support/Taurscribe/meetings";
    assert_eq!(
        rehome_value(&format!("{old}/audio/m.webm"), old, new)
            .unwrap()
            .as_deref(),
        Some("/Users/b/Library/Application Support/Taurscribe/meetings/audio/m.webm")
    );
    // A Windows backup restored on a Mac.
    assert_eq!(
        rehome_value(
            r"C:\Users\a\AppData\Local\Taurscribe\meetings\snippets\s.wav",
            r"C:\Users\a\AppData\Local\Taurscribe\meetings",
            new
        )
        .unwrap()
        .as_deref(),
        Some("/Users/b/Library/Application Support/Taurscribe/meetings/snippets/s.wav")
    );
    // Lists of clips.
    let list = serde_json::to_string(&[format!("{old}/snippets/1.wav"), "/elsewhere/2.wav".to_string()]).unwrap();
    let moved: Vec<String> = serde_json::from_str(&rehome_value(&list, old, new).unwrap().unwrap()).unwrap();
    assert_eq!(
        moved,
        [
            "/Users/b/Library/Application Support/Taurscribe/meetings/snippets/1.wav",
            "/elsewhere/2.wav"
        ]
    );
    // Files elsewhere, and a folder that only starts with the same name, stay put.
    assert_eq!(rehome_value("/Volumes/Drive/talk.wav", old, new).unwrap(), None);
    assert_eq!(rehome_value(&format!("{old}-old/a.wav"), old, new).unwrap(), None);
}

#[test]
fn files_in_a_backup_cant_land_outside_the_meetings_folder() {
    assert_eq!(
        safe_relative("audio/m.webm"),
        Some(PathBuf::from("audio").join("m.webm"))
    );
    assert_eq!(safe_relative("../../.ssh/key"), None);
    assert_eq!(safe_relative("/etc/passwd"), None);
    assert_eq!(safe_relative(""), None);
}

fn db(dir: &Path, name: &str) -> Connection {
    crate::db::open_app_db(&dir.join(name)).unwrap()
}

fn add_meeting(conn: &Connection, session: &str, title: &str, audio: &str) -> i64 {
    conn.execute(
        "INSERT INTO meetings(session_id,title,platform,app_name,url,created_at,duration_ms,audio_path,transcript_raw,category)
         VALUES(?1,?2,'zoom','Zoom','','2026-11-20T10:00:00Z',60000,?3,'hi','work')",
        rusqlite::params![session, title, audio],
    )
    .unwrap();
    let id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO meeting_turns(meeting_id,speaker_id,speaker_name,start_ms,end_ms,channel,text,snippet_path)
         VALUES(?1,'you','You',0,1000,0,'hello',?2)",
        rusqlite::params![id, format!("{audio}.snippet.wav")],
    )
    .unwrap();
    conn.execute("INSERT INTO meeting_tags(meeting_id,tag) VALUES(?1,'q4')", [id])
        .unwrap();
    id
}

fn add_dictation(conn: &Connection, at: &str, text: &str, sync_id: Option<&str>) {
    conn.execute(
        "INSERT INTO transcriptions(created_at,transcript,engine,duration_ms,grammar_llm_used,processing_time_ms,sync_id)
         VALUES(?1,?2,'granite',1000,0,10,?3)",
        rusqlite::params![at, text, sync_id],
    )
    .unwrap();
}

#[test]
fn adding_a_backup_brings_in_only_what_is_missing_with_its_turns_and_tags() {
    let dir = std::env::temp_dir().join(format!("taurscribe-backup-merge-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    let (src, dst) = (db(&dir, "src.db"), db(&dir, "dst.db"));
    let old = "/old/meetings";
    add_meeting(&src, "s-shared", "Shared standup", "/old/meetings/audio/a.webm");
    add_meeting(&src, "s-new", "Only in the backup", "/old/meetings/audio/b.webm");
    add_meeting(
        &dst,
        "s-shared",
        "Shared standup (edited here)",
        "/new/meetings/audio/a.webm",
    );
    add_dictation(&src, "2026-11-20T10:00:00Z", "same text", None);
    add_dictation(&src, "2026-11-21T10:00:00Z", "synced one", Some("sync-1"));
    add_dictation(&src, "2026-11-22T10:00:00Z", "only in backup", None);
    add_dictation(&dst, "2026-11-20T10:00:00Z", "same text", None);
    add_dictation(&dst, "2026-11-23T10:00:00Z", "synced one, edited", Some("sync-1"));

    let report = merge(&src, &dst, old, Path::new("/new/meetings")).unwrap();
    assert_eq!((report.meetings_added, report.meetings_skipped), (1, 1));
    assert_eq!((report.dictations_added, report.dictations_skipped), (1, 2));

    // What was here is untouched; the new meeting has its turn, tag and moved paths.
    let title: String = dst
        .query_row("SELECT title FROM meetings WHERE session_id='s-shared'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(title, "Shared standup (edited here)");
    let (id, audio): (i64, String) = dst
        .query_row(
            "SELECT id, audio_path FROM meetings WHERE session_id='s-new'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(report.meeting_ids, [id]);
    assert_eq!(
        audio,
        Path::new("/new/meetings")
            .join("audio")
            .join("b.webm")
            .to_string_lossy()
    );
    let (turns, snippet): (i64, String) = dst
        .query_row(
            "SELECT count(*), max(snippet_path) FROM meeting_turns WHERE meeting_id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(turns, 1);
    assert!(snippet.starts_with("/new/meetings"), "{snippet}");
    let tags: i64 = dst
        .query_row("SELECT count(*) FROM meeting_tags WHERE meeting_id=?1", [id], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(tags, 1);
    let dictations: i64 = dst
        .query_row("SELECT count(*) FROM transcriptions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(dictations, 3);

    // Adding the same backup again changes nothing.
    let again = merge(&src, &dst, old, Path::new("/new/meetings")).unwrap();
    assert_eq!((again.meetings_added, again.dictations_added), (0, 0));
    drop((src, dst));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn speakers_already_here_keep_their_own_voiceprints() {
    let dir = std::env::temp_dir().join(format!("taurscribe-backup-voices-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    let (src, dst) = (db(&dir, "src.db"), db(&dir, "dst.db"));
    for (conn, id, name) in [(&src, "p1", "Priya"), (&src, "p2", "Sam"), (&dst, "p9", "priya")] {
        conn.execute(
            "INSERT INTO speaker_vault(id,name,created_at,sample_count,last_seen,features_json) VALUES(?1,?2,'2026-11-01',1,'2026-11-01','[]')",
            [id, name],
        )
        .unwrap();
    }
    src.execute("INSERT INTO speaker_voiceprints(person_id,embedding_json,clip_path,created_at) VALUES('p2','[1]','/old/meetings/c.wav','2026-11-01')", [])
        .unwrap();
    let report = merge(&src, &dst, "/old/meetings", Path::new("/new/meetings")).unwrap();
    assert_eq!(report.speakers_added, 1);
    let people: i64 = dst
        .query_row("SELECT count(*) FROM speaker_vault", [], |r| r.get(0))
        .unwrap();
    assert_eq!(people, 2);
    let clip: String = dst
        .query_row(
            "SELECT clip_path FROM speaker_voiceprints WHERE person_id='p2'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(clip.starts_with("/new/meetings"), "{clip}");
    drop((src, dst));
    let _ = std::fs::remove_dir_all(dir);
}

/// The whole thing against a disposable profile: back up, lose a meeting,
/// add it back, then replace everything and swap it in as a restart would.
/// TAURSCRIBE_TEST_MODE=1 TAURSCRIBE_TEST_PROFILE=<name> cargo test --lib backup -- --ignored
#[test]
#[ignore]
fn a_backup_round_trips_through_add_and_replace() {
    let _guard = crate::test_profile::app_db_lock().lock_or_recover();
    assert!(
        crate::test_profile::identifier().unwrap().is_some(),
        "needs a test profile"
    );
    let data = crate::storage::app_data_root().unwrap();
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir_all(&data).unwrap();
    let recordings = recordings_dir().unwrap();
    std::fs::create_dir_all(recordings.join("audio")).unwrap();
    let audio = recordings.join("audio").join("meeting_1.webm");
    std::fs::write(&audio, b"pretend audio").unwrap();
    let settings = settings_path().unwrap();
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    std::fs::write(&settings, br#"{"theme":"dark"}"#).unwrap();
    let conn = crate::commands::meetings::open_connection().unwrap();
    add_meeting(&conn, "s-1", "Kept meeting", &audio.to_string_lossy());
    add_dictation(&conn, "2026-11-20T10:00:00Z", "a dictation", None);

    let file = data.join("test.taurscribe");
    let made = create(&file, true, true, &|_, _| {}).unwrap();
    assert_eq!((made.meetings, made.dictations, made.audio_files), (1, 1, 1));
    assert_eq!(inspect(&file).unwrap(), made);
    // Nothing half-written is left behind.
    assert!(!file.with_extension("taurscribe.partial").exists());

    // Lose the meeting and its audio; adding the backup brings both back.
    conn.execute("DELETE FROM meetings", []).unwrap();
    std::fs::remove_file(&audio).unwrap();
    let report = restore(&file, false, &|_, _| {}).unwrap();
    assert_eq!(
        (
            report.meetings_added,
            report.dictations_added,
            report.dictations_skipped,
            report.files_copied
        ),
        (1, 0, 1, 1)
    );
    assert_eq!(std::fs::read(&audio).unwrap(), b"pretend audio");
    let path: String = conn
        .query_row("SELECT audio_path FROM meetings WHERE session_id='s-1'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(path, audio.to_string_lossy());

    // Replace: staged, the current data saved first, then swapped in at startup.
    conn.execute("UPDATE meetings SET title='Changed after the backup'", [])
        .unwrap();
    std::fs::write(&settings, br#"{"theme":"light"}"#).unwrap();
    drop(conn);
    let report = restore(&file, true, &|_, _| {}).unwrap();
    assert!(report.restart);
    let safety = PathBuf::from(report.safety_backup.unwrap());
    assert_eq!(inspect(&safety).unwrap().meetings, 1);
    apply_pending_restore();
    assert!(!pending_dir().unwrap().exists());
    let conn = crate::commands::meetings::open_connection().unwrap();
    let title: String = conn.query_row("SELECT title FROM meetings", [], |r| r.get(0)).unwrap();
    assert_eq!(title, "Kept meeting");
    assert_eq!(std::fs::read_to_string(&settings).unwrap(), r#"{"theme":"dark"}"#);
    let replaced = std::fs::read_dir(safety_dir().unwrap())
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().starts_with("Replaced"));
    assert!(replaced);
    drop(conn);
    let _ = std::fs::remove_dir_all(&data);
    let _ = std::fs::remove_dir_all(settings.parent().unwrap());
}

fn reset_live(conn: &Connection) {
    for sql in [
        "DELETE FROM meeting_word_timings",
        "DELETE FROM meeting_turns",
        "DELETE FROM meeting_tags",
        "DELETE FROM meeting_bookmarks",
        "DELETE FROM meeting_speaker_merges",
        "DELETE FROM meetings",
        "DELETE FROM transcriptions",
        "DELETE FROM meeting_sync_state",
        "DELETE FROM dictation_sync_state",
    ] {
        if let Err(e) = conn.execute(sql, []) {
            assert!(e.to_string().contains("no such table"), "{sql}: {e}");
        }
    }
}

/// A finished snapshot keeps the meetings and drops this computer's sync cursors.
#[test]
fn a_finished_snapshot_omits_this_computers_sync_cursors() {
    let _guard = crate::test_profile::app_db_lock().lock_or_recover();
    let conn = crate::commands::meetings::open_connection().unwrap();
    reset_live(&conn);
    add_meeting(&conn, "s-kept", "Kept", "/tmp/none.webm");
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS meeting_sync_state (
            session_id  TEXT PRIMARY KEY,
            local_hash  TEXT NOT NULL,
            remote_hash TEXT NOT NULL,
            audio_key   TEXT,
            audio_sha   TEXT,
            synced_at   TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS dictation_sync_state (
            sync_id     TEXT PRIMARY KEY,
            local_hash  TEXT NOT NULL,
            remote_hash TEXT NOT NULL
        );
        DELETE FROM meeting_sync_state;
        DELETE FROM dictation_sync_state;
        INSERT INTO meeting_sync_state(session_id,local_hash,remote_hash,synced_at)
            VALUES('s-kept','cursor-local','cursor-remote','2026-11-20T10:00:00Z');
        INSERT INTO dictation_sync_state(sync_id,local_hash,remote_hash)
            VALUES('dict-cursor','cursor-local','cursor-remote');",
    )
    .unwrap();
    drop(conn);

    let dir = std::env::temp_dir().join(format!("taurscribe-backup-snap-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    let snap_path = dir.join("snap.db");
    let manifest = snapshot(&snap_path, true).unwrap();
    assert_eq!(manifest.meetings, 1);

    let snap = Connection::open(&snap_path).unwrap();
    let cursors = |conn: &Connection, table: &str| -> i64 {
        conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(cursors(&snap, "meeting_sync_state"), 0);
    assert_eq!(cursors(&snap, "dictation_sync_state"), 0);
    let title: String = snap
        .query_row("SELECT title FROM meetings WHERE session_id='s-kept'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(title, "Kept");
    drop(snap);

    let live = crate::commands::meetings::open_connection().unwrap();
    assert_eq!(cursors(&live, "meeting_sync_state"), 1);
    assert_eq!(cursors(&live, "dictation_sync_state"), 1);
    drop(live);
    let _ = std::fs::remove_dir_all(dir);
}

/// "Add" leaves session ids this computer already has, and copies a recording
/// only when that file is not already in the meetings folder.
#[test]
fn an_add_restore_skips_sessions_and_recordings_already_here() {
    let _guard = crate::test_profile::app_db_lock().lock_or_recover();
    let tag = format!("{:016x}", rand::random::<u64>());
    let already_name = format!("already-{tag}.webm");
    let fresh_name = format!("fresh-{tag}.webm");
    let root = recordings_dir().unwrap();
    std::fs::create_dir_all(root.join("audio")).unwrap();
    let already = root.join("audio").join(&already_name);
    let fresh = root.join("audio").join(&fresh_name);
    std::fs::write(&already, b"already here").unwrap();

    let live = crate::commands::meetings::open_connection().unwrap();
    reset_live(&live);
    add_meeting(&live, "s-here", "Edited here", &already.to_string_lossy());
    drop(live);

    let dir = std::env::temp_dir().join(format!("taurscribe-backup-add-{tag}"));
    std::fs::create_dir_all(&dir).unwrap();
    let src_path = dir.join("src.db");
    let src = crate::db::open_app_db(&src_path).unwrap();
    add_meeting(
        &src,
        "s-here",
        "From the backup",
        &format!("/old/meetings/audio/{already_name}"),
    );
    add_meeting(
        &src,
        "s-new",
        "Only in the backup",
        &format!("/old/meetings/audio/{fresh_name}"),
    );
    let packed = dir.join("packed.db");
    src.execute("VACUUM INTO ?1", [packed.to_string_lossy()]).unwrap();
    drop(src);

    let file = dir.join("add.taurscribe");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&file).unwrap());
    let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let manifest = Manifest {
        format: FORMAT,
        includes_audio: true,
        recordings_dir: "/old/meetings".into(),
        ..Default::default()
    };
    zip.start_file(MANIFEST, opts).unwrap();
    zip.write_all(&serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
    zip.start_file(DB_ENTRY, opts).unwrap();
    zip.write_all(&std::fs::read(&packed).unwrap()).unwrap();
    let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    zip.start_file(format!("{RECORDINGS}audio/{already_name}"), stored).unwrap();
    zip.write_all(b"from the backup").unwrap();
    zip.start_file(format!("{RECORDINGS}audio/{fresh_name}"), stored).unwrap();
    zip.write_all(b"fresh audio").unwrap();
    zip.finish().unwrap().sync_all().unwrap();

    let report = restore(&file, false, &|_, _| {}).unwrap();
    assert_eq!(
        (report.meetings_added, report.meetings_skipped, report.files_copied),
        (1, 1, 1)
    );
    assert!(!fresh.with_extension("restoring").exists());
    assert_eq!(std::fs::read(&already).unwrap(), b"already here");
    assert_eq!(std::fs::read(&fresh).unwrap(), b"fresh audio");

    let live = crate::commands::meetings::open_connection().unwrap();
    let kept: String = live
        .query_row("SELECT title FROM meetings WHERE session_id='s-here'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(kept, "Edited here");
    let (title, audio): (String, String) = live
        .query_row(
            "SELECT title, audio_path FROM meetings WHERE session_id='s-new'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(title, "Only in the backup");
    assert_eq!(audio, fresh.to_string_lossy());
    drop(live);
    let _ = std::fs::remove_file(&already);
    let _ = std::fs::remove_file(&fresh);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn interrupted_replace_staging_without_ready_marker_leaves_live_db_untouched() {
    let dir = std::env::temp_dir().join(format!("taurscribe-replace-ready-{:016x}", rand::random::<u64>()));
    let pending = dir.join("restore-pending");
    let aside = dir.join("backups").join("Replaced");
    let live_db = dir.join("transcript_history.db");
    let journal_path = dir.join("restore-journal.json");
    std::fs::create_dir_all(&pending).unwrap();
    std::fs::write(&live_db, b"original live db").unwrap();
    std::fs::write(pending.join("transcript_history.db"), b"new staged db").unwrap();

    // Without READY_MARKER, staging is incomplete and live_db must remain untouched.
    let applied = apply_pending_restore_with(&journal_path, &pending, || {
        panic!("incomplete pending directory must not start a restore");
    })
    .unwrap();
    assert!(!applied);
    assert_eq!(std::fs::read(&live_db).unwrap(), b"original live db");
    assert!(!journal_path.exists());

    // Once READY_MARKER is written, applying swaps staged_db into live_db and archives the original.
    crate::storage::write_atomic(&pending.join(READY_MARKER), b"ready").unwrap();
    let applied = apply_pending_restore_with(&journal_path, &pending, || {
        Ok(RestoreJournal {
            aside: aside.clone(),
            live_db: live_db.clone(),
            staged_db: pending.join("transcript_history.db"),
            live_settings: None,
            staged_settings: None,
            staged_recordings: None,
            recordings: PathBuf::new(),
            pending: pending.clone(),
        })
    })
    .unwrap();
    assert!(applied);
    assert_eq!(std::fs::read(&live_db).unwrap(), b"new staged db");
    assert_eq!(std::fs::read(aside.join("transcript_history.db")).unwrap(), b"original live db");
    assert!(!pending.exists());
    assert!(!journal_path.exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn replace_swap_failure_rolls_back_and_retry_never_overwrites_aside() {
    let dir = std::env::temp_dir().join(format!("taurscribe-replace-rb-{:016x}", rand::random::<u64>()));
    let pending = dir.join("restore-pending");
    let aside = dir.join("backups").join("Replaced");
    let live_db = dir.join("transcript_history.db");
    let live_wal = dir.join("transcript_history.db-wal");
    let staged_db = pending.join("transcript_history.db");
    let journal_path = dir.join("restore-journal.json");
    std::fs::create_dir_all(&pending).unwrap();
    std::fs::write(&live_db, b"original db").unwrap();
    std::fs::write(&live_wal, b"original wal").unwrap();
    std::fs::write(&staged_db, b"restored db").unwrap();

    let journal = RestoreJournal {
        aside: aside.clone(),
        live_db: live_db.clone(),
        staged_db: staged_db.clone(),
        live_settings: None,
        staged_settings: None,
        staged_recordings: None,
        recordings: PathBuf::new(),
        pending: pending.clone(),
    };
    crate::storage::write_atomic(&journal_path, &serde_json::to_vec(&journal).unwrap()).unwrap();

    // 1. If staged_db -> live_db fails after live_db moved aside, aside is rolled back immediately.
    let err = finish_restore_with(
        &journal,
        &journal_path,
        |_, _| Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "simulated swap failure")),
        |from, to| move_file_with(from, to, |a, b| std::fs::rename(a, b)),
    );
    assert!(err.is_err());
    assert_eq!(std::fs::read(&live_db).unwrap(), b"original db");
    assert_eq!(std::fs::read(&live_wal).unwrap(), b"original wal");
    assert!(staged_db.is_file());

    // 2. If a crash left the original DB in aside/ and a brand-new empty stub at live_db,
    // retrying finish_restore removes the stub without overwriting aside/transcript_history.db.
    std::fs::create_dir_all(&aside).unwrap();
    std::fs::rename(&live_db, aside.join("transcript_history.db")).unwrap();
    std::fs::rename(&live_wal, aside.join("transcript_history.db-wal")).unwrap();
    std::fs::write(&live_db, b"empty post-failure stub").unwrap();

    finish_restore(&journal, &journal_path).unwrap();
    assert_eq!(std::fs::read(&live_db).unwrap(), b"restored db");
    assert_eq!(
        std::fs::read(aside.join("transcript_history.db")).unwrap(),
        b"original db",
        "original DB in aside/ must never be overwritten by a retry stub"
    );
    assert!(!pending.exists());
    assert!(!journal_path.exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn replace_settings_swap_succeeds_via_cross_volume_copy_fallback() {
    let dir = std::env::temp_dir().join(format!("taurscribe-replace-xdev-{:016x}", rand::random::<u64>()));
    let pending = dir.join("restore-pending");
    let aside = dir.join("backups").join("Replaced");
    let live_db = dir.join("transcript_history.db");
    let staged_db = pending.join("transcript_history.db");
    let live_settings = dir.join("roaming").join("settings.json");
    let staged_settings = pending.join("settings.json");
    let journal_path = dir.join("restore-journal.json");
    std::fs::create_dir_all(&pending).unwrap();
    std::fs::create_dir_all(live_settings.parent().unwrap()).unwrap();
    std::fs::write(&live_db, b"old db").unwrap();
    std::fs::write(&staged_db, b"new db").unwrap();
    std::fs::write(&live_settings, br#"{"theme":"light"}"#).unwrap();
    std::fs::write(&staged_settings, br#"{"theme":"dark"}"#).unwrap();

    let journal = RestoreJournal {
        aside: aside.clone(),
        live_db: live_db.clone(),
        staged_db,
        live_settings: Some(live_settings.clone()),
        staged_settings: Some(staged_settings),
        staged_recordings: None,
        recordings: PathBuf::new(),
        pending: pending.clone(),
    };
    crate::storage::write_atomic(&journal_path, &serde_json::to_vec(&journal).unwrap()).unwrap();

    finish_restore_with(
        &journal,
        &journal_path,
        |from, to| std::fs::rename(from, to),
        |from, to| move_file_with(from, to, |_, _| Err(std::io::Error::other("EXDEV"))),
    )
    .unwrap();

    assert_eq!(std::fs::read(&live_db).unwrap(), b"new db");
    assert_eq!(std::fs::read(&live_settings).unwrap(), br#"{"theme":"dark"}"#);
    assert_eq!(
        std::fs::read(aside.join("settings.json")).unwrap(),
        br#"{"theme":"light"}"#
    );
    assert!(!pending.exists());
    assert!(!journal_path.exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn create_archive_omits_vanished_recording_without_zero_byte_entry_and_propagates_read_errors() {
    let dir = std::env::temp_dir().join(format!("taurscribe-archive-err-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    let snap = dir.join("snap.db");
    std::fs::write(&snap, b"sqlite-bytes").unwrap();
    let real_audio = dir.join("real.webm");
    std::fs::write(&real_audio, b"real audio").unwrap();
    let missing_audio = dir.join("vanished.webm");

    // 1. A vanished recording (NotFound) is skipped before start_file so no 0-byte zip entry is written.
    let ok_archive = dir.join("ok.taurscribe");
    let manifest = create_from_parts(
        &ok_archive,
        &snap,
        Manifest {
            format: FORMAT,
            includes_audio: true,
            ..Default::default()
        },
        None,
        &[
            ("audio/vanished.webm".into(), missing_audio, 999),
            ("audio/real.webm".into(), real_audio, 10),
        ],
        &|_, _| {},
    )
    .unwrap();
    assert_eq!(manifest.audio_files, 1);
    assert_eq!(manifest.audio_bytes, 10);
    let mut zip = zip::ZipArchive::new(std::fs::File::open(&ok_archive).unwrap()).unwrap();
    assert!(zip.by_name("recordings/audio/vanished.webm").is_err());
    assert_eq!(zip.by_name("recordings/audio/real.webm").unwrap().size(), 10);
    drop(zip);

    // 2. A non-NotFound error (passing a directory as a recording) fails cleanly with no partial left behind.
    let bad_dir = dir.join("not-a-file");
    std::fs::create_dir_all(&bad_dir).unwrap();
    let bad_archive = dir.join("bad.taurscribe");
    let err = create_from_parts(
        &bad_archive,
        &snap,
        Manifest {
            format: FORMAT,
            includes_audio: true,
            ..Default::default()
        },
        None,
        &[("audio/bad.webm".into(), bad_dir, 10)],
        &|_, _| {},
    );
    assert!(err.is_err());
    assert!(!bad_archive.exists());
    assert!(!bad_archive.with_extension(format!("{EXTENSION}.partial")).exists());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn merge_remaps_speaker_rejections_with_single_quotes_and_multiple_meetings() {
    let dir = std::env::temp_dir().join(format!("taurscribe-merge-rej-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    let (src, dst) = (db(&dir, "src.db"), db(&dir, "dst.db"));

    // Create an offset in dst so imported meeting IDs differ from src IDs.
    add_meeting(&dst, "s-dst-1", "Existing 1", "/new/meetings/d1.webm");
    add_meeting(&dst, "s-dst-2", "Existing 2", "/new/meetings/d2.webm");
    add_meeting(&dst, "s-shared", "Shared", "/new/meetings/shared.webm");

    let m_shared = add_meeting(&src, "s-shared", "Shared in backup", "/old/meetings/shared.webm");
    let m1 = add_meeting(&src, "s-new-1", "New 1", "/old/meetings/n1.webm");
    let m2 = add_meeting(&src, "s-new-2", "New 2", "/old/meetings/n2.webm");
    let t1: i64 = src
        .query_row("SELECT id FROM meeting_turns WHERE meeting_id=?1", [m1], |r| r.get(0))
        .unwrap();
    src.execute(
        "INSERT INTO meeting_word_timings(turn_id,text,start_ms,end_ms,audio_key,language,words) VALUES(?1,'hello',0,1000,'k','en','[]')",
        [t1],
    )
    .unwrap();

    let person_id = "o'brien's-id";
    src.execute(
        "INSERT INTO speaker_vault(id,name,created_at,sample_count,last_seen,features_json) VALUES(?1,?2,'2026-11-01',1,'2026-11-01','[]')",
        [person_id, "O'Brien"],
    )
    .unwrap();
    for (mid, clip) in [(m1, "/old/meetings/vp1.wav"), (m_shared, "/old/meetings/vp2.wav")] {
        src.execute(
            "INSERT INTO speaker_voiceprints(person_id,embedding_json,clip_path,meeting_id,created_at) VALUES(?1,'[1]',?2,?3,'2026-11-01')",
            rusqlite::params![person_id, clip, mid],
        )
        .unwrap();
    }
    for mid in [m1, m2, m_shared] {
        src.execute(
            "INSERT INTO speaker_rejections(person_id,meeting_id,speaker_id,embedding_json,created_at) VALUES(?1,?2,'spk_1','[1]','2026-11-01')",
            rusqlite::params![person_id, mid],
        )
        .unwrap();
    }

    let report = merge(&src, &dst, "/old/meetings", Path::new("/new/meetings")).unwrap();
    assert_eq!((report.meetings_added, report.meetings_skipped, report.speakers_added), (2, 1, 1));

    let new_m1: i64 = dst
        .query_row("SELECT id FROM meetings WHERE session_id='s-new-1'", [], |r| r.get(0))
        .unwrap();
    let new_m2: i64 = dst
        .query_row("SELECT id FROM meetings WHERE session_id='s-new-2'", [], |r| r.get(0))
        .unwrap();
    assert_ne!(new_m1, m1);
    assert_ne!(new_m2, m2);

    let mut rej_meetings: Vec<i64> = dst
        .prepare("SELECT meeting_id FROM speaker_rejections WHERE person_id=?1 ORDER BY meeting_id")
        .unwrap()
        .query_map([person_id], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    rej_meetings.sort();
    assert_eq!(rej_meetings, [new_m1, new_m2]);

    let vp_meetings: Vec<Option<i64>> = dst
        .prepare("SELECT meeting_id FROM speaker_voiceprints WHERE person_id=?1 ORDER BY id")
        .unwrap()
        .query_map([person_id], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(vp_meetings, [Some(new_m1), None]);

    let word_timings: i64 = dst
        .query_row(
            "SELECT count(*) FROM meeting_word_timings w JOIN meeting_turns t ON w.turn_id = t.id WHERE t.meeting_id=?1",
            [new_m1],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(word_timings, 1);

    drop((src, dst));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn speaker_merge_undo_records_point_at_this_computers_clips() {
    let new = Path::new("/Users/b/meetings");
    let old = "/Users/a/meetings";
    let candidates = serde_json::to_string(&[format!("{old}/snippets/c1.wav"), "/elsewhere/c2.wav".to_string()]).unwrap();
    let turns = serde_json::json!([
        {"id": 7, "speaker_id": "guest", "snippet_path": format!("{old}/snippets/s.wav"), "candidate_snippets": candidates},
        {"id": 8, "speaker_id": "guest", "snippet_path": null, "candidate_snippets": null}
    ])
    .to_string();
    let moved: serde_json::Value =
        serde_json::from_str(&rehome_value(&turns, old, new).unwrap().expect("paths were rewritten")).unwrap();
    assert_eq!(moved[0]["snippet_path"], "/Users/b/meetings/snippets/s.wav");
    let list: Vec<String> = serde_json::from_str(moved[0]["candidate_snippets"].as_str().unwrap()).unwrap();
    assert_eq!(list, ["/Users/b/meetings/snippets/c1.wav", "/elsewhere/c2.wav"]);
    assert_eq!(moved[0]["id"], 7);
    assert!(moved[1]["snippet_path"].is_null());
    // Nothing under the old folder: left as it was.
    let elsewhere = serde_json::json!([{"snippet_path": "/elsewhere/s.wav"}]).to_string();
    assert_eq!(rehome_value(&elsewhere, old, new).unwrap(), None);
}
