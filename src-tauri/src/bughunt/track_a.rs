#![allow(unused_imports, dead_code)]

use crate::library::meeting_sync::{
    clear_sync_cursors, set_meeting_sync, sync_pass, this_device, AudioRef, BookmarkDoc, Bundle, MeetingDoc,
    PassReport, TurnDoc,
};
use rusqlite::{params, Connection};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn temp_root(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("taurscribe-bughunt-a-{tag}-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(dir.join("shared")).unwrap();
    dir
}

struct CleanupDir(PathBuf);
impl Drop for CleanupDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

struct Peer {
    conn: Connection,
    recordings: PathBuf,
    include_audio: bool,
}

impl Peer {
    fn new(root: &Path, name: &str) -> Self {
        let recordings = root.join(format!("rec-{name}"));
        std::fs::create_dir_all(recordings.join("audio")).unwrap();
        Self {
            conn: crate::app::test_support::app_db(),
            recordings,
            include_audio: true,
        }
    }

    fn sync(&self, folder: &Path) -> PassReport {
        sync_pass(&self.conn, folder, self.include_audio, &self.recordings).unwrap()
    }

    fn add_meeting(&self, session: &str, title: &str, audio: Option<&[u8]>) -> i64 {
        let path = audio.map(|bytes| {
            let p = self.recordings.join("audio").join(format!("{session}.webm"));
            std::fs::write(&p, bytes).unwrap();
            p.to_string_lossy().into_owned()
        });
        self.conn
            .execute(
                "INSERT INTO meetings(session_id,title,platform,app_name,url,created_at,duration_ms,audio_path,transcript_raw,category,speaker_count)
                 VALUES(?1,?2,'Google Meet','Chrome','https://meet.example/abc','2026-11-17T10:00:00Z',60000,?3,'Hello there. Ship Friday.','work',2)",
                params![session, title, path],
            )
            .unwrap();
        let id = self.conn.last_insert_rowid();
        self.conn
            .execute(
                "INSERT INTO meeting_turns(meeting_id,speaker_id,speaker_name,start_ms,end_ms,channel,text) VALUES(?1,'you','You',0,1500,0,'Hello there.')",
                [id],
            )
            .unwrap();
        id
    }

    fn add_dictation(&self, text: &str) -> i64 {
        self.conn
            .execute(
                "INSERT INTO transcriptions(created_at,transcript,engine,grammar_llm_used,kind) VALUES('2026-11-17T12:00:00Z',?1,'granite',0,'dictation')",
                [text],
            )
            .unwrap();
        self.conn.last_insert_rowid()
    }

    fn meeting_id(&self, session: &str) -> i64 {
        self.conn
            .query_row("SELECT id FROM meetings WHERE session_id=?1", [session], |r| r.get(0))
            .unwrap()
    }

    fn set_title(&self, session: &str, title: &str) {
        self.conn
            .execute(
                "UPDATE meetings SET title=?2 WHERE session_id=?1",
                params![session, title],
            )
            .unwrap();
    }

    fn title(&self, session: &str) -> Option<String> {
        self.conn
            .query_row("SELECT title FROM meetings WHERE session_id=?1", [session], |r| {
                r.get(0)
            })
            .ok()
    }

    fn audio_path(&self, session: &str) -> Option<String> {
        self.conn
            .query_row("SELECT audio_path FROM meetings WHERE session_id=?1", [session], |r| {
                r.get(0)
            })
            .unwrap()
    }
}

fn sample_bundle(session_id: &str, title: &str, audio: Option<AudioRef>) -> Bundle {
    Bundle {
        schema_version: 1,
        session_id: session_id.to_string(),
        updated_at: "2026-11-17T10:00:00Z".to_string(),
        device: "remote-peer".to_string(),
        meeting: MeetingDoc {
            title: title.to_string(),
            platform: "Google Meet".to_string(),
            app_name: "Chrome".to_string(),
            url: "https://meet.example/abc".to_string(),
            created_at: "2026-11-17T10:00:00Z".to_string(),
            duration_ms: 60000,
            transcript_raw: "Hello there.".to_string(),
            summary: None,
            action_items: None,
            category: "work".to_string(),
            speaker_count: 1,
            reviewed: false,
            transcription_model: None,
            parts: 1,
            tags: vec![],
            turns: vec![TurnDoc {
                speaker_id: "you".to_string(),
                speaker_name: "You".to_string(),
                start_ms: 0,
                end_ms: 1500,
                channel: 0,
                text: "Hello there.".to_string(),
                words: None,
            }],
            bookmarks: vec![],
            audio,
            origin_device: Some("dev-remote".to_string()),
            archived: false,
        },
    }
}

// ── A-01 (P0) ────────────────────────────────────────────────────────────────
// take_audio overwrites synced_<id>.<ext> in place before DB transaction checks
// concurrent edits / commits, and before no-cursor safety.

#[test]
fn a01a_take_audio_must_not_overwrite_synced_audio_before_db_commit() {
    let root = CleanupDir(temp_root("a01a"));
    let shared = root.0.join("shared");
    let (a, b) = (Peer::new(&root.0, "a"), Peer::new(&root.0, "b"));

    let audio_a1 = b"recording-A1-original-bytes";
    let audio_a2 = b"recording-A2-updated-trimmed-bytes";
    a.add_meeting("m1", "Standup", Some(audio_a1));
    assert_eq!(a.sync(&shared).exported, 1);
    assert_eq!(b.sync(&shared).imported, 1);

    let b_audio_before = b.audio_path("m1").expect("B should have synced audio");
    assert_eq!(std::fs::read(&b_audio_before).unwrap(), audio_a1);

    // Peer A updates m1 with new .webm audio A2 and syncs.
    let a2_path = a.recordings.join("audio/m1_v2.webm");
    std::fs::write(&a2_path, audio_a2).unwrap();
    a.conn
        .execute(
            "UPDATE meetings SET title='Standup (trimmed)', audio_path=?1 WHERE session_id='m1'",
            [a2_path.to_string_lossy().as_ref()],
        )
        .unwrap();
    assert_eq!(a.sync(&shared).exported, 1);

    // Simulate a DB transaction failure on B after prepare() -> take_audio() has run.
    b.conn
        .execute_batch(
            "CREATE TRIGGER a01_abort_update BEFORE UPDATE ON meetings
             BEGIN SELECT RAISE(ABORT, 'simulated db error'); END;",
        )
        .unwrap();
    let report = b.sync(&shared);
    assert!(!report.problems.is_empty(), "aborted import should record a problem");
    assert_eq!(b.title("m1").as_deref(), Some("Standup"), "DB row must roll back");

    // CORRECT behavior: B's retained A1 recording must NOT have been overwritten in place with A2.
    assert_eq!(
        std::fs::read(&b_audio_before).unwrap(),
        audio_a1,
        "A-01: take_audio overwrote synced_m1.webm in place before DB commit, destroying A1"
    );
}

#[test]
fn a01b_no_cursor_collision_must_not_overwrite_existing_synced_audio() {
    let root = CleanupDir(temp_root("a01b"));
    let shared = root.0.join("shared");
    let (a, b) = (Peer::new(&root.0, "a"), Peer::new(&root.0, "b"));

    let audio_a1 = b"recording-A1-original-bytes";
    let audio_a2 = b"recording-A2-new-remote-bytes";
    a.add_meeting("m1", "Standup", Some(audio_a1));
    a.sync(&shared);
    b.sync(&shared);

    let b_audio_before = b.audio_path("m1").expect("B should have synced_m1.webm");
    assert_eq!(std::fs::read(&b_audio_before).unwrap(), audio_a1);

    // Simulate backup restore / folder switch (no sync cursor on B) + local divergence on B.
    clear_sync_cursors(&b.conn).unwrap();
    b.set_title("m1", "Standup (B local)");

    // Peer A replaces audio with A2 and syncs.
    let a2_path = a.recordings.join("audio/m1_v2.webm");
    std::fs::write(&a2_path, audio_a2).unwrap();
    a.conn
        .execute(
            "UPDATE meetings SET title='Standup (A updated)', audio_path=?1 WHERE session_id='m1'",
            [a2_path.to_string_lossy().as_ref()],
        )
        .unwrap();
    a.sync(&shared);

    let r = b.sync(&shared);
    assert_eq!((r.conflicts, r.updated), (1, 1), "{r:?}");

    // CORRECT behavior: without a cursor, B's previous recording A1 must remain intact on disk
    // while B's new audio_path points to a distinct staged file containing A2.
    let b_audio_after = b.audio_path("m1").expect("B should point to A2");
    assert_eq!(std::fs::read(&b_audio_after).unwrap(), audio_a2);
    assert_ne!(
        b_audio_after, b_audio_before,
        "A-01: staged filename collided with existing synced_m1.webm"
    );
    assert_eq!(
        std::fs::read(&b_audio_before).unwrap(),
        audio_a1,
        "A-01: no-cursor import overwrote B's original synced_m1.webm in place, destroying A1"
    );
}

// ── A-02 (P0) ────────────────────────────────────────────────────────────────
// Sync conflict resolution permanently destroys the losing peer's updated audio
// recording across all computers.

#[test]
fn a02_sync_conflict_must_preserve_losing_peers_updated_audio() {
    let root = CleanupDir(temp_root("a02"));
    let shared = root.0.join("shared");
    let (a, b) = (Peer::new(&root.0, "a"), Peer::new(&root.0, "b"));

    let audio_a1 = b"recording-A1-initial";
    let audio_a2 = b"recording-A2-continued-unique-bytes";
    a.add_meeting("m1", "Planning", Some(audio_a1));
    a.sync(&shared);
    b.sync(&shared);

    // A continues/trims the meeting producing new audio A2, and syncs.
    let a2_path = a.recordings.join("audio/m1_continued.webm");
    std::fs::write(&a2_path, audio_a2).unwrap();
    a.conn
        .execute(
            "UPDATE meetings SET duration_ms=120000, audio_path=?1 WHERE session_id='m1'",
            [a2_path.to_string_lossy().as_ref()],
        )
        .unwrap();
    assert_eq!(a.sync(&shared).exported, 1);

    // Before syncing, B edits only metadata (title) while still holding A1.
    b.set_title("m1", "Planning (B metadata edit)");
    let rb = b.sync(&shared);
    assert_eq!((rb.conflicts, rb.exported), (1, 1), "{rb:?}");

    // A syncs again, taking B's version (which carries A1) and retiring A2 locally.
    let ra = a.sync(&shared);
    assert_eq!(ra.updated, 1, "{ra:?}");

    // CORRECT behavior: A2's audio bytes MUST be preserved in shared/conflicts/.
    let conflicts_dir = shared.join("conflicts");
    let a2_preserved = std::fs::read_dir(&conflicts_dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| std::fs::read(entry.path()).is_ok_and(|bytes| bytes == audio_a2));
    assert!(
        a2_preserved,
        "A-02: losing peer's updated audio A2 was permanently destroyed (not preserved in conflicts/; local A2 exists={})",
        a2_path.exists()
    );
}

// ── A-03 (P1) ────────────────────────────────────────────────────────────────
// MeetingsSync::on_quiet absorbs concurrent local edits into local_hash without
// exporting them.

#[test]
fn a03_on_quiet_must_not_absorb_concurrent_local_edit_into_local_hash() {
    let root = CleanupDir(temp_root("a03"));
    let shared = root.0.join("shared");
    let (a, b) = (Peer::new(&root.0, "a"), Peer::new(&root.0, "b"));

    let full_audio = b"full-recording-bytes-for-m1";
    a.add_meeting("m0", "Carrier", None);
    a.add_meeting("m1", "Demo", Some(full_audio));
    a.sync(&shared);

    // Truncate m1's audio in the sync folder so B imports m1 without audio.
    let shared_audio = shared.join("meetings/m1/audio.webm");
    std::fs::write(&shared_audio, b"partial").unwrap();
    assert_eq!(b.sync(&shared).imported, 2);
    assert_eq!(b.audio_path("m1"), None);

    // Now full audio finishes arriving for m1, and m0 gets an update so m0's DB write
    // runs during the pass right after read_local() has already snapshotted m1.
    std::fs::write(&shared_audio, full_audio).unwrap();
    a.set_title("m0", "Carrier (updated on A)");
    a.sync(&shared);

    // Simulate a concurrent user edit to m1 on B occurring after read_local() but
    // before on_quiet() enters its transaction for m1.
    b.conn
        .execute_batch(
            "CREATE TRIGGER a03_concurrent_m1_edit
             AFTER UPDATE ON meetings
             WHEN NEW.session_id = 'm0'
             BEGIN
                 UPDATE meetings SET title = 'Demo (concurrent B edit)' WHERE session_id = 'm1';
             END;",
        )
        .unwrap();

    b.sync(&shared);
    b.conn.execute_batch("DROP TRIGGER a03_concurrent_m1_edit;").unwrap();

    assert_eq!(b.title("m1").as_deref(), Some("Demo (concurrent B edit)"));

    // On the next pass, B MUST recognize m1's local edit and export it to the sync folder.
    let next = b.sync(&shared);
    let bundle: Bundle =
        serde_json::from_slice(&std::fs::read(shared.join("meetings/m1/meeting.json")).unwrap()).unwrap();
    assert_eq!(
        (next.exported, bundle.meeting.title.as_str()),
        (1, "Demo (concurrent B edit)"),
        "A-03: on_quiet absorbed B's concurrent local edit into local_hash so it was never exported"
    );
}

// ── A-04 (P2) ────────────────────────────────────────────────────────────────
// remove_unchanged checks current_local_fp outside the delete transaction,
// allowing a concurrent local edit to be silently deleted.

static A04_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
static A04_SIGNAL: std::sync::Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>> =
    std::sync::Mutex::new(None);

fn a04_busy_handler(_tries: i32) -> bool {
    if let Some((tx, rx)) = A04_SIGNAL.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = tx.send(());
        let _ = rx.recv_timeout(Duration::from_secs(2));
        return true;
    }
    false
}

#[test]
fn a04_remove_unchanged_must_check_fingerprint_inside_delete_transaction() {
    let _serial = A04_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let root = CleanupDir(temp_root("a04"));
    let shared = root.0.join("shared");
    let a = Peer::new(&root.0, "a");

    // B uses a real WAL-mode SQLite file so a second connection can hold BEGIN IMMEDIATE.
    let b_db_path = root.0.join("b.db");
    let b_rec = root.0.join("rec-b");
    std::fs::create_dir_all(b_rec.join("audio")).unwrap();
    let mut b_conn = crate::library::db::open_app_db(&b_db_path).unwrap();

    a.add_meeting("m1", "Review", None);
    a.sync(&shared);
    assert_eq!(sync_pass(&b_conn, &shared, true, &b_rec).unwrap().imported, 1);

    // A deletes m1 and syncs its tombstone.
    crate::meetings::commands::meetings::delete_meeting_internal(&a.conn, a.meeting_id("m1")).unwrap();
    a.sync(&shared);
    assert!(shared.join("meetings/m1/deleted.json").is_file());

    // Make devices/<me>.json unreadable so sync_devices performs 0 SQL writes;
    // the first write lock in sync_pass is then remove_unchanged().
    let my_dev_file = shared.join("devices").join(format!("{}.json", this_device().id));
    std::fs::write(&my_dev_file, b"{}").unwrap();

    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let (commit_tx, commit_rx) = std::sync::mpsc::channel();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    *A04_SIGNAL.lock().unwrap_or_else(|e| e.into_inner()) = Some((commit_tx, done_rx));

    let db_path_writer = b_db_path.clone();
    let writer = std::thread::spawn(move || {
        let conn2 = crate::library::db::open_app_db(&db_path_writer).unwrap();
        conn2.execute_batch("BEGIN IMMEDIATE;").unwrap();
        conn2
            .execute(
                "UPDATE meetings SET title = 'Review (concurrent B edit)' WHERE session_id = 'm1'",
                [],
            )
            .unwrap();
        let _ = ready_tx.send(());
        let _ = commit_rx.recv_timeout(Duration::from_secs(2));
        conn2.execute_batch("COMMIT;").unwrap();
        let _ = done_tx.send(());
    });

    ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    b_conn.busy_handler(Some(a04_busy_handler)).unwrap();
    let report = sync_pass(&b_conn, &shared, true, &b_rec).unwrap();
    b_conn.busy_handler(None::<fn(i32) -> bool>).unwrap();

    // Ensure writer always finishes even if busy_handler wasn't triggered.
    if let Some((tx, _)) = A04_SIGNAL.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = tx.send(());
    }
    writer.join().unwrap();

    let surviving_title: Option<String> = b_conn
        .query_row("SELECT title FROM meetings WHERE session_id='m1'", [], |r| r.get(0))
        .ok();
    assert_eq!(
        (report.removed, surviving_title.as_deref()),
        (0, Some("Review (concurrent B edit)")),
        "A-04: remove_unchanged checked current_local_fp outside the delete transaction and deleted a concurrent local edit"
    );
}

// ── A-05 (P1) ────────────────────────────────────────────────────────────────
// Non-atomic two-file tombstones resurrect deleted meetings and dictations
// during folder-sync delivery.

#[test]
fn a05a_non_atomic_meeting_tombstone_must_not_resurrect_deleted_meetings() {
    let root = CleanupDir(temp_root("a05a"));
    let shared = root.0.join("shared");
    let (a, b) = (Peer::new(&root.0, "a"), Peer::new(&root.0, "b"));

    a.add_meeting("m1", "Deleted with tmp tombstone", None);
    a.add_meeting("m2", "Deleted with empty dir", None);
    a.sync(&shared);
    b.sync(&shared);

    // Simulate Syncthing removing meeting.json before deleted.json finishes transferring:
    // m1 has an in-flight .syncthing.deleted.json.tmp; m2's directory is briefly empty.
    std::fs::remove_file(shared.join("meetings/m1/meeting.json")).unwrap();
    std::fs::write(
        shared.join("meetings/m1/.syncthing.deleted.json.tmp"),
        b"{\"schema_version\":1",
    )
    .unwrap();
    std::fs::remove_file(shared.join("meetings/m2/meeting.json")).unwrap();

    let r = b.sync(&shared);
    assert_eq!(
        r.exported, 0,
        "A-05: Peer B re-exported deleted meetings while tombstone was still in flight: {r:?}"
    );
    assert!(
        !shared.join("meetings/m1/meeting.json").exists(),
        "A-05: meetings/m1/meeting.json was resurrected while .syncthing.deleted.json.tmp was present"
    );
    assert!(
        !shared.join("meetings/m2/meeting.json").exists(),
        "A-05: meetings/m2/meeting.json was resurrected while meetings/m2/ was empty"
    );
}

#[test]
fn a05b_non_atomic_dictation_tombstone_must_not_resurrect_deleted_dictation() {
    let root = CleanupDir(temp_root("a05b"));
    let shared = root.0.join("shared");
    let (a, b) = (Peer::new(&root.0, "a"), Peer::new(&root.0, "b"));

    a.add_dictation("Deleted dictation");
    a.sync(&shared);
    b.sync(&shared);
    let sync_id: String = b
        .conn
        .query_row(
            "SELECT sync_id FROM transcriptions WHERE transcript='Deleted dictation'",
            [],
            |r| r.get(0),
        )
        .unwrap();

    // Simulate Syncthing delivering deletion of <sync_id>.json while tombstone temp file is in flight.
    let live_path = shared.join(format!("dictations/{sync_id}.json"));
    let tmp_tombstone = shared.join(format!("dictations/.syncthing.{sync_id}.deleted.json.tmp"));
    std::fs::remove_file(&live_path).unwrap();
    std::fs::write(&tmp_tombstone, b"{\"schema_version\":1").unwrap();

    let r = b.sync(&shared);
    assert_eq!(
        r.dictations_sent, 0,
        "A-05: Peer B re-exported deleted dictation while .syncthing.<id>.deleted.json.tmp was in flight: {r:?}"
    );
    assert!(
        !live_path.exists(),
        "A-05: dictations/{sync_id}.json was resurrected while tombstone temp file was present"
    );
}

// ── A-06 (P1) ────────────────────────────────────────────────────────────────
// Unvalidated Syncthing Device IDs in LAN UDP beacons, add_peer, and
// sync_setup_ignore allow REST API path traversal and unbounded SEEN growth.

#[test]
fn a06a_sync_setup_ignore_must_reject_path_traversal_device_id() {
    let _guard = crate::app::test_profile::app_db_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let cfg_path = crate::library::storage::app_data_root()
        .unwrap()
        .join("syncthing/taurscribe.json");
    let _ = std::fs::remove_file(&cfg_path);

    let traversal_id = format!("../options?{}", "A".repeat(45));
    let res = tauri::async_runtime::block_on(crate::library::sync_setup::sync_setup_ignore(traversal_id));
    let _ = std::fs::remove_file(&cfg_path);

    assert!(
        res.is_err(),
        "A-06: sync_setup_ignore accepted a path-traversal Syncthing Device ID instead of rejecting it"
    );
}

#[test]
fn a06b_beacon_and_add_peer_must_validate_device_ids_and_cap_seen() {
    // beacon::parse, beacon::note, add_peer, and redial are private to sync_setup.rs,
    // so we verify their validation and SEEN-cap invariants structurally.
    let src = include_str!("../library/sync_setup.rs");

    let parse_fn = src
        .split("pub fn parse(bytes: &[u8])")
        .nth(1)
        .and_then(|s| s.split("static SEEN").next())
        .expect("beacon::parse not found");
    assert!(
        !parse_fn.contains("hello.st.len() >= 50 && hello.st.len() <= 70"),
        "A-06: beacon::parse only checks length 50..=70 without validating Syncthing Device ID characters (allows '../options?...')"
    );

    let note_fn = src
        .split("pub fn note(hello: Hello, my_id: &str)")
        .nth(1)
        .and_then(|s| s.split("pub(super) fn claim_start").next())
        .expect("beacon::note not found");
    assert!(
        note_fn.contains("retain") || note_fn.contains("len()"),
        "A-06: beacon::note inserts into SEEN with no expiration pruning or max entry cap (unbounded memory growth on UDP flood)"
    );

    let add_peer_fn = src
        .split("async fn add_peer(id: &str, name: &str)")
        .nth(1)
        .and_then(|s| s.split("async fn enable_with_folder").next())
        .expect("add_peer not found");
    assert!(
        !add_peer_fn.contains("if id == my_id || id.len() < 50"),
        "A-06: add_peer only checks id.len() < 50 before interpolating id into PUT /rest/config/devices/{{id}}"
    );
}

#[test]
fn a06c_behaviour_beacon_parse_and_seen_cap_enforce_device_id_rules() {
    use crate::library::sync_setup::{beacon, is_valid_device_id};

    // Reject path-traversal / query / fragment / lowercase / malformed IDs.
    for bad in [
        format!("../options?{}", "A".repeat(45)),
        format!("{}#frag", "A".repeat(52)),
        format!("{}/extra", "A".repeat(50)),
        "a".repeat(56),
        "A".repeat(55),
        "A".repeat(63), // 63 chars without hyphens
    ] {
        assert!(!is_valid_device_id(&bad), "must reject {bad}");
        let raw = format!(r#"{{"taurscribe":1,"st":"{bad}","name":"Peer","platform":"macos"}}"#);
        assert!(
            beacon::parse(raw.as_bytes()).is_none(),
            "beacon::parse must reject {bad}"
        );
    }

    // Accept valid 56-char and 63-char dashed IDs.
    let valid_plain = "A".repeat(56);
    let valid_dashed = "AAAAAAA-BBBBBBB-CCCCCCC-DDDDDDD-EEEEEEE-FFFFFFF-GGGGGGG-HHHHHHH";
    assert!(is_valid_device_id(&valid_plain));
    assert!(is_valid_device_id(valid_dashed));
    let ok_json = format!(r#"{{"taurscribe":1,"st":"{valid_dashed}","name":"Laptop","platform":"macos"}}"#);
    assert!(beacon::parse(ok_json.as_bytes()).is_some());

    // Cap SEEN under a 100-peer UDP flood of well-formed IDs (each one would
    // pass beacon::parse, so the cap itself is what's tested).
    let _serial = beacon::TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    beacon::reset();
    let me = "Z".repeat(56);
    for i in 0..100usize {
        let id: String = format!("{:056}", i)
            .chars()
            .map(|c| (b'A' + c.to_digit(10).unwrap() as u8) as char)
            .collect();
        assert!(is_valid_device_id(&id));
        beacon::note(
            beacon::Hello {
                taurscribe: 1,
                st: id,
                name: format!("Peer {i}"),
                platform: "linux".into(),
            },
            &me,
        );
    }
    assert!(beacon::nearby().len() <= 64, "SEEN must be capped at <= 64 entries");
    beacon::reset();
}

// ── A-07 (P1) ────────────────────────────────────────────────────────────────
// Syncthing REST API key exposed in process argv (--gui-apikey) and non-private
// config files, with no_proxy omitted on localhost client.

#[cfg(unix)]
#[test]
fn a07a_taurscribe_json_must_have_private_0600_permissions_on_unix() {
    use std::os::unix::fs::PermissionsExt;
    let _guard = crate::app::test_profile::app_db_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _helper = crate::library::sync_setup::HELPER_TEST_SERIAL
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let cfg_path = crate::library::storage::app_data_root()
        .unwrap()
        .join("syncthing/taurscribe.json");
    let _ = std::fs::remove_file(&cfg_path);

    tauri::async_runtime::block_on(crate::library::sync_setup::sync_setup_disable()).unwrap();
    let mode = std::fs::metadata(&cfg_path).unwrap().permissions().mode() & 0o777;
    let _ = std::fs::remove_file(&cfg_path);

    assert_eq!(
        mode & 0o077,
        0,
        "A-07: taurscribe.json (containing Syncthing REST API key) was written with world/group-accessible mode {mode:04o} instead of 0600"
    );
}

#[cfg(unix)]
#[test]
fn a07c_behaviour_private_atomic_write_is_owner_only_even_over_a_world_readable_file() {
    use std::os::unix::fs::PermissionsExt;
    let root = CleanupDir(temp_root("a07c"));
    let path = root.0.join("config.xml");
    std::fs::write(&path, b"<old/>").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    crate::library::storage::write_atomic_private(&path, b"<configuration apikey=\"k\"/>").unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode & 0o077, 0, "A-07: a rewritten key file kept mode {mode:04o}");
    assert_eq!(std::fs::read(&path).unwrap(), b"<configuration apikey=\"k\"/>");
}

#[test]
fn a07b_syncthing_helper_must_not_pass_apikey_in_argv_and_must_disable_proxy() {
    // start_locked, http_client, and write_network_settings are private to syncthing_helper.rs.
    let src = include_str!("../library/sync_setup/helper.rs");
    assert!(
        !src.contains("--gui-apikey="),
        "A-07: syncthing_helper passes --gui-apikey=<key> on the command line (exposed via ps/WMI) instead of STGUIAPIKEY env var"
    );

    let http_client_fn = src
        .split("fn http_client()")
        .nth(1)
        .and_then(|s| s.split("fn download_client").next())
        .expect("http_client not found");
    assert!(
        http_client_fn.contains("no_proxy"),
        "A-07: http_client() omits .no_proxy() for localhost Syncthing REST API requests"
    );
}

// ── A-08 (P1) ────────────────────────────────────────────────────────────────
// Symlink traversal in sync folder, unvalidated audio.file / extension, and
// unsanitized backup sync_id path traversal.

#[cfg(unix)]
#[test]
fn a08a_sync_folder_must_reject_symlinks_in_meetings_dictations_and_audio() {
    use std::os::unix::fs::symlink;
    let root = CleanupDir(temp_root("a08a"));
    let shared = root.0.join("shared");
    let outside = root.0.join("outside");
    std::fs::create_dir_all(shared.join("meetings")).unwrap();
    std::fs::create_dir_all(shared.join("dictations")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();

    // Outside meeting bundle + audio + dictation.
    let outside_audio = b"secret-outside-audio";
    std::fs::write(outside.join("audio.webm"), outside_audio).unwrap();
    let sym_bundle = sample_bundle(
        "sym_m1",
        "Outside secret meeting",
        Some(AudioRef {
            file: "audio.webm".into(),
            size: outside_audio.len() as u64,
            sha256: sha256_hex(outside_audio),
        }),
    );
    std::fs::write(
        outside.join("meeting.json"),
        serde_json::to_vec_pretty(&sym_bundle).unwrap(),
    )
    .unwrap();

    let dict_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let dict_json = serde_json::json!({
        "schema_version": 1,
        "sync_id": dict_id,
        "updated_at": "2026-11-17T12:00:00Z",
        "device": "evil",
        "dictation": {
            "created_at": "2026-11-17T12:00:00Z",
            "transcript": "Outside secret dictation",
            "engine": "granite",
            "duration_ms": null,
            "grammar_llm_used": false,
            "processing_time_ms": null,
            "model_id": null,
            "audio_source": null,
            "kind": "dictation",
            "import_method": null,
            "original_transcript": null,
            "cleaned_transcript": null,
            "profile_name": null,
            "display_name": null,
            "origin_device": "dev-evil",
            "archived": false
        }
    });
    std::fs::write(
        outside.join("secret_dict.json"),
        serde_json::to_vec_pretty(&dict_json).unwrap(),
    )
    .unwrap();

    // Symlinked meeting directory and dictation file.
    symlink(&outside, shared.join("meetings/sym_m1")).unwrap();
    symlink(
        outside.join("secret_dict.json"),
        shared.join(format!("dictations/{dict_id}.json")),
    )
    .unwrap();

    // Normal meeting directory with a symlinked audio.webm pointing outside.
    let real_dir = shared.join("meetings/real_m1");
    std::fs::create_dir_all(&real_dir).unwrap();
    let real_bundle = sample_bundle(
        "real_m1",
        "Real meeting with symlinked audio",
        Some(AudioRef {
            file: "audio.webm".into(),
            size: outside_audio.len() as u64,
            sha256: sha256_hex(outside_audio),
        }),
    );
    std::fs::write(
        real_dir.join("meeting.json"),
        serde_json::to_vec_pretty(&real_bundle).unwrap(),
    )
    .unwrap();
    symlink(outside.join("audio.webm"), real_dir.join("audio.webm")).unwrap();

    let b = Peer::new(&root.0, "b");
    let r = b.sync(&shared);

    assert_eq!(
        b.title("sym_m1"),
        None,
        "A-08: read_folder followed symlinked meeting directory outside sync folder"
    );
    assert_eq!(
        r.dictations_received, 0,
        "A-08: dictations::read_folder followed symlinked dictation JSON outside sync folder"
    );
    assert_eq!(
        b.audio_path("real_m1"),
        None,
        "A-08: bundle_audio/take_audio followed symlinked audio.webm outside sync folder"
    );
}

#[test]
fn a08b_bundle_audio_must_reject_unvalidated_filenames_and_extensions() {
    let root = CleanupDir(temp_root("a08b"));
    let shared = root.0.join("shared");
    let payload = b"not-real-audio-data";
    let sha = sha256_hex(payload);

    let mut cases: Vec<(&str, &str)> = vec![("evil_ext", "payload.exe")];
    #[cfg(unix)]
    {
        cases.push(("evil_ads", "audio.webm:ads"));
        cases.push(("evil_drive", "C:secret.wav"));
    }

    for (session, file) in &cases {
        let dir = shared.join("meetings").join(session);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(file), payload).unwrap();
        let bundle = sample_bundle(
            session,
            "Untrusted audio filename",
            Some(AudioRef {
                file: (*file).to_string(),
                size: payload.len() as u64,
                sha256: sha.clone(),
            }),
        );
        std::fs::write(dir.join("meeting.json"), serde_json::to_vec_pretty(&bundle).unwrap()).unwrap();
    }

    let b = Peer::new(&root.0, "b");
    b.sync(&shared);

    for (session, file) in &cases {
        assert_eq!(
            b.audio_path(session),
            None,
            "A-08: bundle_audio/take_audio accepted disallowed audio.file '{file}' and copied it into recordings"
        );
    }
}

#[test]
fn a08c_dictation_sync_must_reject_path_traversal_sync_id() {
    let root = CleanupDir(temp_root("a08c"));
    let shared = root.0.join("nested/shared");
    std::fs::create_dir_all(&shared).unwrap();
    let b = Peer::new(&root.0, "b");

    // Simulate a crafted sync_id copied verbatim by backup_merge::merge.
    b.conn
        .execute(
            "INSERT INTO transcriptions(created_at,transcript,engine,grammar_llm_used,kind,sync_id)
             VALUES('2026-11-17T12:00:00Z','Escaped payload','granite',0,'dictation','../../escaped_dictation')",
            [],
        )
        .unwrap();

    let report = b.sync(&shared);
    let escaped_file = root.0.join("nested/escaped_dictation.json");
    assert!(
        !escaped_file.exists(),
        "A-08: meeting_sync_dictations wrote {} outside the sync folder via traversal sync_id",
        escaped_file.display()
    );
    assert_eq!(report.dictations_sent, 0);
}

// ── A-09 (P1, backend half; frontend half is behavioral in track_a.test.tsx) ─
// syncthing_helper::running() never calls child.try_wait().

#[test]
fn a09_syncthing_helper_running_must_call_try_wait() {
    // HELPER and running() are private to sync_setup::helper, so we verify structurally.
    let src = include_str!("../library/sync_setup/helper.rs");
    let running_fn = src
        .split("pub(super) fn running()")
        .nth(1)
        .and_then(|s| s.split("fn is_starting_pid").next())
        .expect("running() not found");
    assert!(
        running_fn.contains("try_wait"),
        "A-09: syncthing_helper::running() never calls child.try_wait(), leaving exited helpers as zombies"
    );
}

#[cfg(unix)]
#[test]
fn a09b_behaviour_running_reaps_a_helper_that_exited_on_its_own() {
    use crate::library::sync_setup::test_helper;
    let _helper = crate::library::sync_setup::HELPER_TEST_SERIAL
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    crate::library::sync_setup::stop();
    // A stand-in helper that exits at once, as a crashed Syncthing would.
    let child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
    test_helper::set_running(child);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut seen = test_helper::running_port();
    while seen.is_some() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
        seen = test_helper::running_port();
    }
    let recorded = test_helper::is_recorded();
    crate::library::sync_setup::stop();
    assert_eq!(
        seen, None,
        "A-09: running() still reports a helper whose process has exited"
    );
    assert!(!recorded, "A-09: the exited helper is still recorded (never reaped)");
}

// ── A-10 (P1) ────────────────────────────────────────────────────────────────
// sync_setup_disable() and stop() race with in-flight startup before HELPER
// becomes Starting(child).

#[test]
fn a10_stop_must_bump_generation_checked_by_inflight_start_and_enable() {
    // start_locked, stop_with, and enable_with_folder are private to sync_setup / syncthing_helper.
    let helper_src = include_str!("../library/sync_setup/helper.rs");
    let stop_with_fn = helper_src
        .split("pub(super) fn stop_with(")
        .nth(1)
        .and_then(|s| s.split("pub fn stop()").next())
        .expect("stop_with not found");
    assert!(
        stop_with_fn.contains("fetch_add"),
        "A-10: stop()/stop_with() does not advance an atomic stop generation to cancel in-flight start_locked/enable_with_folder"
    );
}

#[cfg(unix)]
#[test]
fn a10b_behaviour_stop_during_start_leaves_syncing_off() {
    use crate::library::sync_setup::test_helper;
    let _helper = crate::library::sync_setup::HELPER_TEST_SERIAL
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    crate::library::sync_setup::stop();
    let root = CleanupDir(temp_root("a10b"));
    let marker = root.0.join("enabled");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let res = rt.block_on(test_helper::enable_with_folder(
        &root.0,
        async {
            // The helper comes up, then "Stop syncing" (or quit) lands while
            // the start is still under way.
            test_helper::set_running(std::process::Command::new("/bin/sleep").arg("30").spawn().unwrap());
            crate::library::sync_setup::stop();
            Ok(())
        },
        || std::fs::write(&marker, b"on").map_err(Into::into),
    ));
    let recorded = test_helper::is_recorded();
    crate::library::sync_setup::stop();
    assert!(res.is_err(), "A-10: enable finished as if nothing had stopped it");
    assert!(
        !marker.exists(),
        "A-10: enabled=true was saved after a stop during start"
    );
    assert!(!recorded, "A-10: a helper was left running after the stop");
}

// ── A-12 (P2, backend half; frontend half is behavioral in track_a.test.tsx) ─
// Switching sync folder via set_meeting_sync away from default_folder() leaves
// one-click Syncthing enabled in taurscribe.json.

#[test]
fn a12_set_meeting_sync_away_from_default_folder_must_disable_one_click_syncthing() {
    let _guard = crate::app::test_profile::app_db_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _helper = crate::library::sync_setup::HELPER_TEST_SERIAL
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let root = CleanupDir(temp_root("a12"));
    let custom_folder = root.0.join("dropbox-sync");
    std::fs::create_dir_all(&custom_folder).unwrap();

    let st_dir = crate::library::storage::app_data_root().unwrap().join("syncthing");
    std::fs::create_dir_all(&st_dir).unwrap();
    let cfg_path = st_dir.join("taurscribe.json");
    std::fs::write(
        &cfg_path,
        br#"{"enabled":true,"api_key":"testkey","paired":{},"ignored":[],"sync_port":0}"#,
    )
    .unwrap();

    let res = tauri::async_runtime::block_on(set_meeting_sync(
        Some(custom_folder.to_string_lossy().into_owned()),
        true,
    ));
    let raw = std::fs::read_to_string(&cfg_path).unwrap_or_default();
    let _ = tauri::async_runtime::block_on(set_meeting_sync(None, true));
    let _ = std::fs::remove_file(&cfg_path);

    res.unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        parsed["enabled"].as_bool(),
        Some(false),
        "A-12: set_meeting_sync switched to a non-default folder while leaving one-click Syncthing enabled=true in taurscribe.json"
    );
}

// ── A-13† (P2, Windows/Linux uptime < 5s) ────────────────────────────────────
// Instant::now() - BEACON_EVERY panics when monotonic clock uptime < 5s,
// permanently stranding beacon::RUNNING.

#[test]
fn a13_beacon_must_not_subtract_from_instant_now_and_must_clear_running_via_drop() {
    // Runtime underflow requires OS boot uptime < 5s on Windows/Linux and beacon is private.
    // Structurally verifiable on every platform.
    let src = include_str!("../library/sync_setup.rs");
    let start_on_fn = src
        .split("pub(super) fn start_on(")
        .nth(1)
        .and_then(|s| s.split("pub fn reset()").next())
        .expect("beacon::start_on not found");
    assert!(
        !start_on_fn.contains("Instant::now() - BEACON_EVERY"),
        "A-13: beacon::start_on subtracts BEACON_EVERY from Instant::now() (panics on Windows/Linux uptime < 5s and strands RUNNING)"
    );
}

// ── A-N1 (NEW, P1 Data Loss) ─────────────────────────────────────────────────
// MeetingsSync::same_content / adopt_matching ignores audio differences on
// no-cursor sync, silently overwriting and destroying the remote peer's audio
// recording with zero conflict copy.

#[test]
fn a_n1_adopt_matching_must_not_silently_overwrite_and_destroy_remote_audio() {
    let root = CleanupDir(temp_root("an1"));
    let shared = root.0.join("shared");
    let (a, b) = (Peer::new(&root.0, "a"), Peer::new(&root.0, "b"));

    let audio_a = b"peer-A-full-clear-recording-bytes";
    let audio_b = b"peer-B-different-local-recording-bytes";

    // Both A and B have m1 with identical transcript/metadata, but DIFFERENT recordings.
    a.add_meeting("m1", "Board Meeting", Some(audio_a));
    b.add_meeting("m1", "Board Meeting", Some(audio_b));
    let a_local_audio = PathBuf::from(a.audio_path("m1").unwrap());

    // A syncs first: shared/meetings/m1/audio.webm holds audio_a.
    assert_eq!(a.sync(&shared).exported, 1);
    assert_eq!(std::fs::read(shared.join("meetings/m1/audio.webm")).unwrap(), audio_a);

    // B syncs with NO cursor (e.g. restored backup / new folder):
    // same_content() strips audio via local_doc_for_hash() and returns true,
    // so adopt_matching() calls write_bundle() and overwrites shared audio_a with audio_b
    // with 0 conflicts!
    let rb = b.sync(&shared);
    // Then A syncs, imports audio_b, and retires (deletes) its own local audio_a!
    a.sync(&shared);

    let a_still_local = std::fs::read(&a_local_audio).is_ok_and(|bytes| bytes == audio_a);
    let a_in_shared = std::fs::read(shared.join("meetings/m1/audio.webm")).is_ok_and(|bytes| bytes == audio_a);
    let a_in_conflicts = std::fs::read_dir(shared.join("conflicts"))
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .any(|e| std::fs::read(e.path()).is_ok_and(|bytes| bytes == audio_a));

    assert!(
        a_still_local || a_in_shared || a_in_conflicts,
        "A-N1: adopt_matching silently overwrote A's audio with B's (conflicts={}) and A's next pass deleted A's local copy, permanently destroying audio_a everywhere",
        rb.conflicts
    );
}

// ── A-N2 (NEW, P2 Security / DB-Corruption Guard Bypass) ─────────────────────
// set_meeting_sync checks app_data_root containment lexically without
// canonicalizing paths, allowing symlinks or `..` segments to set the sync
// folder inside Taurscribe's own live app data folder.

#[test]
fn a_n2_set_meeting_sync_must_canonicalize_before_app_data_containment_check() {
    let _guard = crate::app::test_profile::app_db_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let root = CleanupDir(temp_root("an2"));
    let data_root = crate::library::storage::app_data_root().unwrap();
    let inside_data = data_root.join(format!("bughunt-an2-sub-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(&inside_data).unwrap();

    // Build a path to inside_data that does NOT lexically start with data_root:
    // on Unix use a symlink outside data_root; on all OSes also test a `..` traversal path.
    let via_sibling = root.0.join("sibling");
    std::fs::create_dir_all(&via_sibling).unwrap();

    #[cfg(unix)]
    let bypass_path = {
        let link = root.0.join("link-to-app-data-sub");
        std::os::unix::fs::symlink(&inside_data, &link).unwrap();
        link
    };
    #[cfg(not(unix))]
    let bypass_path = data_root
        .parent()
        .unwrap()
        .join(via_sibling.file_name().unwrap())
        .join("..")
        .join(data_root.file_name().unwrap())
        .join(inside_data.file_name().unwrap());

    let res = tauri::async_runtime::block_on(set_meeting_sync(Some(bypass_path.to_string_lossy().into_owned()), true));
    let _ = tauri::async_runtime::block_on(set_meeting_sync(None, true));
    let _ = std::fs::remove_dir_all(&inside_data);

    assert!(
        res.is_err(),
        "A-N2: set_meeting_sync accepted a path ({}) resolving inside app_data_root() because it did not canonicalize before starts_with()",
        bypass_path.display()
    );
}

// ── F-02 (P1, Rust half; the link rendering is in track_f1.test.tsx) ─────────
// Non-web meeting URLs from a synced bundle (or a new meeting) are stored as-is.

#[test]
fn f02_rust_sync_import_and_new_meetings_keep_only_web_links() {
    use crate::meetings::commands::meetings::web_link_or_empty;
    for bad in [
        "javascript:alert(1)",
        "JavaScript:alert(1)",
        "file:///etc/passwd",
        "ms-msdt:/id PCWDiagnostic",
        "smb://host/share",
        "https://ok.example/a b",
        "",
    ] {
        assert_eq!(web_link_or_empty(bad), "", "F-02: kept {bad:?} as a meeting link");
    }
    for good in [
        "https://meet.google.com/abc-defg-hij",
        "HTTP://zoom.us/j/1",
        " https://teams.example/x ",
    ] {
        assert_eq!(web_link_or_empty(good), good.trim());
    }

    let root = CleanupDir(temp_root("f02"));
    let shared = root.0.join("shared");
    let dir = shared.join("meetings/evil_url");
    std::fs::create_dir_all(&dir).unwrap();
    let mut bundle = sample_bundle("evil_url", "Crafted link", None);
    bundle.meeting.url = "javascript:alert(document.domain)".into();
    std::fs::write(dir.join("meeting.json"), serde_json::to_vec_pretty(&bundle).unwrap()).unwrap();

    let b = Peer::new(&root.0, "b");
    assert_eq!(b.sync(&shared).imported, 1);
    let url: String = b
        .conn
        .query_row("SELECT url FROM meetings WHERE session_id='evil_url'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        url, "",
        "F-02: a synced javascript: link was stored for the meeting page"
    );
    // Stable afterwards: the next pass neither re-imports nor exports it.
    let next = b.sync(&shared);
    assert_eq!(
        (next.imported, next.updated, next.exported, next.conflicts),
        (0, 0, 0, 0),
        "{next:?}"
    );
}
