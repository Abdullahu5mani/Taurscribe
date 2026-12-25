//! Two "computers" (two databases with their own recordings folders) sharing
//! one sync folder, the way a sync tool would leave it.
use super::*;

struct Device {
    conn: Connection,
    recordings: PathBuf,
    name: &'static str,
    include_audio: bool,
}

impl Device {
    fn new(root: &Path, name: &'static str) -> Self {
        let recordings = root.join(format!("rec-{name}"));
        std::fs::create_dir_all(recordings.join("audio")).unwrap();
        Self {
            conn: crate::app::test_support::app_db(),
            recordings,
            name,
            include_audio: true,
        }
    }
    fn sync(&self, folder: &Path) -> PassReport {
        let me = DeviceInfo {
            id: format!("dev-{}", self.name),
            name: self.name.to_string(),
            platform: "macos".into(),
            updated_at: String::new(),
            color: None,
        };
        sync_pass_as(&self.conn, folder, self.include_audio, &self.recordings, &me).unwrap()
    }
    fn titles(&self) -> Vec<String> {
        let mut stmt = self
            .conn
            .prepare("SELECT title FROM meetings ORDER BY session_id")
            .unwrap();
        stmt.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    }
    fn id(&self, session: &str) -> i64 {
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
    fn audio(&self, session: &str) -> Option<String> {
        self.conn
            .query_row("SELECT audio_path FROM meetings WHERE session_id=?1", [session], |r| {
                r.get(0)
            })
            .unwrap()
    }
    /// A meeting with two turns, a tag and a bookmark (and a recording, if given).
    fn add(&self, session: &str, title: &str, audio: Option<&[u8]>) -> i64 {
        let path = audio.map(|bytes| {
            let p = self.recordings.join("audio").join(format!("{session}.webm"));
            std::fs::write(&p, bytes).unwrap();
            p.to_string_lossy().into_owned()
        });
        self.conn.execute(
            "INSERT INTO meetings(session_id,title,platform,app_name,url,created_at,duration_ms,audio_path,transcript_raw,category,speaker_count)
             VALUES(?1,?2,'Google Meet','Chrome','https://meet.example/abc','2026-11-17T10:00:00Z',60000,?3,'Hello there. Ship Friday.','work',2)",
            params![session, title, path],
        ).unwrap();
        let id = self.conn.last_insert_rowid();
        for (speaker, name, start, text) in [("you", "You", 0, "Hello there."), ("sam", "Sam", 2000, "Ship Friday.")] {
            self.conn.execute(
                "INSERT INTO meeting_turns(meeting_id,speaker_id,speaker_name,start_ms,end_ms,channel,text) VALUES(?1,?2,?3,?4,?5,0,?6)",
                params![id, speaker, name, start, start + 1500, text],
            ).unwrap();
        }
        self.conn
            .execute("INSERT INTO meeting_tags(meeting_id,tag) VALUES(?1,'launch')", [id])
            .unwrap();
        self.conn.execute(
            "INSERT INTO meeting_bookmarks(id,meeting_id,at_ms,label,created_at) VALUES(?1,?2,2500,'Decision','2026-11-17T10:01:00Z')",
            params![format!("bm-{session}"), id],
        ).unwrap();
        id
    }
}

fn folder(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("taurscribe-sync-{tag}-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(dir.join("shared")).unwrap();
    dir
}

fn quiet(r: &PassReport) -> bool {
    r.exported + r.imported + r.updated + r.removed + r.conflicts == 0
        && r.changed_ids.is_empty()
        && r.dictations_sent + r.dictations_received + r.dictations_removed == 0
}

#[test]
fn a_meeting_reaches_the_other_computer_whole_and_then_nothing_more_is_written() {
    let root = folder("roundtrip");
    let shared = root.join("shared");
    let (a, b) = (Device::new(&root, "a"), Device::new(&root, "b"));
    let id = a.add("meeting_1", "Launch sync", Some(b"OggS fake recording"));
    // Align's word timings for the first turn, keyed to A's recording.
    let key = crate::meetings::commands::align::audio_key(&a.audio("meeting_1").unwrap()).unwrap();
    let turn: i64 = a
        .conn
        .query_row(
            "SELECT id FROM meeting_turns WHERE meeting_id=?1 AND speaker_id='you'",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    a.conn.execute(
        "INSERT INTO meeting_word_timings(turn_id,text,start_ms,end_ms,audio_key,language,words) VALUES(?1,'Hello there.',0,1500,?2,'en','[{\"w\":1}]')",
        params![turn, key],
    ).unwrap();

    assert_eq!(a.sync(&shared).exported, 1);
    let bundle: Bundle =
        serde_json::from_slice(&std::fs::read(shared.join("meetings/meeting_1/meeting.json")).unwrap()).unwrap();
    assert_eq!(bundle.device, "a");
    assert_eq!(bundle.meeting.turns.len(), 2);
    assert!(bundle.meeting.turns[0].words.is_some());
    assert_eq!(
        std::fs::read(shared.join("meetings/meeting_1/audio.webm")).unwrap(),
        b"OggS fake recording"
    );

    let r = b.sync(&shared);
    assert_eq!((r.imported, r.exported), (1, 0));
    let local = read_local(&b.conn, None, "dev-b").unwrap();
    let got = &local["meeting_1"];
    assert_eq!(local_doc_for_hash(&got.doc), local_doc_for_hash(&bundle.meeting));
    // B has its own copy of the recording, and the word timings point at it.
    let audio = b.audio("meeting_1").unwrap();
    assert!(audio.starts_with(b.recordings.to_str().unwrap()));
    assert_eq!(std::fs::read(&audio).unwrap(), b"OggS fake recording");

    // Nothing changed: neither computer writes anything again.
    assert!(quiet(&a.sync(&shared)));
    assert!(quiet(&b.sync(&shared)));
    assert!(quiet(&a.sync(&shared)));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn edits_flow_both_ways_and_deletions_stay_deleted() {
    let root = folder("edits");
    let shared = root.join("shared");
    let (a, b) = (Device::new(&root, "a"), Device::new(&root, "b"));
    a.add("m1", "Standup", None);
    a.add("m2", "Retro", None);
    a.sync(&shared);
    b.sync(&shared);
    b.set_title("m1", "Standup (renamed on B)");
    assert_eq!(b.sync(&shared).exported, 1);
    let r = a.sync(&shared);
    assert_eq!(r.updated, 1);
    assert_eq!(r.changed_ids, vec![a.id("m1")]);
    assert_eq!(a.titles(), ["Standup (renamed on B)", "Retro"]);

    // Deleted on A: B removes it too, and it doesn't come back.
    crate::meetings::commands::meetings::delete_meeting_internal(&a.conn, a.id("m2")).unwrap();
    a.sync(&shared);
    assert!(shared.join("meetings/m2/deleted.json").is_file());
    assert!(!shared.join("meetings/m2/meeting.json").exists());
    let gone = b.id("m2");
    let r = b.sync(&shared);
    assert_eq!((r.removed, r.removed_ids.clone()), (1, vec![gone]));
    assert_eq!(b.titles(), ["Standup (renamed on B)"]);
    assert!(quiet(&a.sync(&shared)));
    assert!(quiet(&b.sync(&shared)));
    assert_eq!(a.titles(), b.titles());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn when_both_computers_edit_the_last_one_to_sync_wins_and_the_other_is_kept() {
    let root = folder("conflict");
    let shared = root.join("shared");
    let (a, b) = (Device::new(&root, "a"), Device::new(&root, "b"));
    a.add("m1", "Planning", None);
    a.sync(&shared);
    b.sync(&shared);
    a.set_title("m1", "Planning (A)");
    b.set_title("m1", "Planning (B)");
    a.sync(&shared);
    let r = b.sync(&shared);
    assert_eq!((r.conflicts, r.exported), (1, 1));
    a.sync(&shared);
    assert_eq!(a.titles(), ["Planning (B)"]);
    assert_eq!(b.titles(), ["Planning (B)"]);
    // A's edit is kept in the folder, not lost.
    let kept: Vec<_> = std::fs::read_dir(shared.join("conflicts")).unwrap().flatten().collect();
    assert_eq!(kept.len(), 1);
    let saved: Bundle = serde_json::from_slice(&std::fs::read(kept[0].path()).unwrap()).unwrap();
    assert_eq!(saved.meeting.title, "Planning (A)");
    assert!(quiet(&a.sync(&shared)) && quiet(&b.sync(&shared)));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_edit_after_a_deletion_elsewhere_brings_the_meeting_back() {
    let root = folder("resurrect");
    let shared = root.join("shared");
    let (a, b) = (Device::new(&root, "a"), Device::new(&root, "b"));
    a.add("m1", "Interview", None);
    a.sync(&shared);
    b.sync(&shared);
    crate::meetings::commands::meetings::delete_meeting_internal(&a.conn, a.id("m1")).unwrap();
    a.sync(&shared);
    b.set_title("m1", "Interview (notes added)");
    assert_eq!(b.sync(&shared).exported, 1);
    assert!(!shared.join("meetings/m1/deleted.json").exists());
    assert_eq!(a.sync(&shared).imported, 1);
    assert_eq!(a.titles(), ["Interview (notes added)"]);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn unreadable_half_synced_and_conflict_copy_files_are_skipped_without_failing() {
    let root = folder("junk");
    let shared = root.join("shared");
    let (a, b) = (Device::new(&root, "a"), Device::new(&root, "b"));
    a.add("m1", "Weekly", Some(b"kept audio"));
    a.sync(&shared);
    let meetings = shared.join("meetings");
    std::fs::create_dir_all(meetings.join("broken")).unwrap();
    std::fs::write(meetings.join("broken/meeting.json"), b"{\"schema_version\": 1, \"sess").unwrap();
    std::fs::write(meetings.join("m1/meeting.sync-conflict-20261117-1200-ABCD.json"), b"{}").unwrap();
    std::fs::write(meetings.join("m1/meeting (conflicted copy 2026-11-17).json"), b"{}").unwrap();
    std::fs::create_dir_all(meetings.join(".stfolder")).unwrap();
    std::fs::create_dir_all(meetings.join("future")).unwrap();
    let future = Bundle {
        schema_version: 99,
        session_id: "future".into(),
        updated_at: String::new(),
        device: "c".into(),
        meeting: read_local(&a.conn, None, "dev-a").unwrap()["m1"].doc.clone(),
    };
    std::fs::write(
        meetings.join("future/meeting.json"),
        serde_json::to_vec(&future).unwrap(),
    )
    .unwrap();
    let r = b.sync(&shared);
    assert_eq!(r.imported, 1);
    assert_eq!(b.titles(), ["Weekly"]);
    assert_eq!(r.problems.len(), 2, "{:?}", r.problems);
    assert!(r.problems.iter().any(|p| p.starts_with("broken:")));
    assert!(r.problems.iter().any(|p| p.contains("newer Taurscribe")));

    // Already-synced meetings and dictations whose remote files are unreadable
    // or from a newer schema must be left untouched (neither overwritten nor tombstoned).
    a.add("m2", "Future synced", Some(b"future audio"));
    add_dictation(&a, "Dict broken");
    add_dictation(&a, "Dict future");
    a.sync(&shared);
    b.sync(&shared);
    let d1_id = sync_id_of(&b, "Dict broken");
    let d2_id = sync_id_of(&b, "Dict future");

    let broken_bytes = b"{\"schema_version\": 1, \"sess";
    std::fs::write(meetings.join("m1/meeting.json"), broken_bytes).unwrap();
    let mut m2_bundle: Bundle =
        serde_json::from_slice(&std::fs::read(meetings.join("m2/meeting.json")).unwrap()).unwrap();
    m2_bundle.schema_version = 99;
    let m2_bytes = serde_json::to_vec(&m2_bundle).unwrap();
    std::fs::write(meetings.join("m2/meeting.json"), &m2_bytes).unwrap();

    let dict_dir = shared.join("dictations");
    let d1_path = dict_dir.join(format!("{d1_id}.json"));
    let d2_path = dict_dir.join(format!("{d2_id}.json"));
    std::fs::write(&d1_path, broken_bytes).unwrap();
    let mut d2_bundle: dictations::DictationBundle = serde_json::from_slice(&std::fs::read(&d2_path).unwrap()).unwrap();
    d2_bundle.schema_version = 99;
    let d2_bytes = serde_json::to_vec(&d2_bundle).unwrap();
    std::fs::write(&d2_path, &d2_bytes).unwrap();

    b.set_title("m1", "Local edit");
    set_dictation(&b, "Dict broken", "Dict broken (local)");
    crate::meetings::commands::meetings::delete_meeting_internal(&b.conn, b.id("m2")).unwrap();
    b.conn
        .execute(
            "DELETE FROM transcriptions WHERE id=?1",
            [dictation_id(&b, "Dict future")],
        )
        .unwrap();

    let r = b.sync(&shared);
    assert_eq!(r.exported, 0);
    assert_eq!(r.dictations_sent, 0);
    assert!(r.problems.iter().any(|p| p.starts_with("m1:")), "{:?}", r.problems);
    assert!(r.problems.iter().any(|p| p.starts_with("m2:")), "{:?}", r.problems);
    assert!(r.problems.iter().any(|p| p.contains(&d1_id)), "{:?}", r.problems);
    assert!(r.problems.iter().any(|p| p.contains(&d2_id)), "{:?}", r.problems);
    assert_eq!(std::fs::read(meetings.join("m1/meeting.json")).unwrap(), broken_bytes);
    assert_eq!(std::fs::read(meetings.join("m1/audio.webm")).unwrap(), b"kept audio");
    assert_eq!(std::fs::read(meetings.join("m2/meeting.json")).unwrap(), m2_bytes);
    assert_eq!(std::fs::read(meetings.join("m2/audio.webm")).unwrap(), b"future audio");
    assert!(!meetings.join("m2/deleted.json").exists());
    assert_eq!(std::fs::read(&d1_path).unwrap(), broken_bytes);
    assert_eq!(std::fs::read(&d2_path).unwrap(), d2_bytes);
    assert!(!dict_dir.join(format!("{d2_id}.deleted.json")).exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_recording_still_syncing_arrives_later_and_transcripts_only_skips_recordings() {
    let root = folder("audio");
    let shared = root.join("shared");
    let a = Device::new(&root, "a");
    let mut b = Device::new(&root, "b");
    a.add("m1", "Demo", Some(b"full recording bytes"));
    a.sync(&shared);
    // The sync tool has copied only part of the recording so far.
    let audio = shared.join("meetings/m1/audio.webm");
    std::fs::write(&audio, b"full rec").unwrap();
    assert_eq!(b.sync(&shared).imported, 1);
    assert_eq!(b.audio("m1"), None);
    std::fs::write(&audio, b"full recording bytes").unwrap();
    let r = b.sync(&shared);
    assert_eq!(r.changed_ids, vec![b.id("m1")]);
    assert_eq!(std::fs::read(b.audio("m1").unwrap()).unwrap(), b"full recording bytes");
    assert!(quiet(&b.sync(&shared)));

    // A third computer that syncs transcripts only.
    let mut c = Device::new(&root, "c");
    c.include_audio = false;
    assert_eq!(c.sync(&shared).imported, 1);
    assert_eq!(c.audio("m1"), None);
    c.set_title("m1", "Demo (from C)");
    c.sync(&shared);
    // C's edit keeps A's recording in the folder.
    assert_eq!(std::fs::read(&audio).unwrap(), b"full recording bytes");
    b.include_audio = true;
    b.sync(&shared);
    assert_eq!(b.titles(), ["Demo (from C)"]);
    assert_eq!(std::fs::read(b.audio("m1").unwrap()).unwrap(), b"full recording bytes");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_new_meetings_raw_wav_waits_for_its_small_copy() {
    let root = folder("wav");
    let shared = root.join("shared");
    let (a, b) = (Device::new(&root, "a"), Device::new(&root, "b"));
    a.add("m1", "Fresh call", None);
    let wav = a.recordings.join("audio/m1.wav");
    std::fs::write(&wav, b"RIFF raw").unwrap();
    a.conn
        .execute("UPDATE meetings SET audio_path=?1", [wav.to_str().unwrap()])
        .unwrap();
    a.sync(&shared);
    assert!(!shared.join("meetings/m1/audio.wav").exists());
    assert!(quiet(&a.sync(&shared)));
    // The app swaps the WAV for its WebM copy: that goes to the folder.
    let webm = a.recordings.join("audio/m1.webm");
    std::fs::write(&webm, b"OggS small").unwrap();
    a.conn
        .execute("UPDATE meetings SET audio_path=?1", [webm.to_str().unwrap()])
        .unwrap();
    a.sync(&shared);
    assert_eq!(
        std::fs::read(shared.join("meetings/m1/audio.webm")).unwrap(),
        b"OggS small"
    );
    b.sync(&shared);
    assert_eq!(std::fs::read(b.audio("m1").unwrap()).unwrap(), b"OggS small");
    assert!(quiet(&a.sync(&shared)) && quiet(&b.sync(&shared)));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn bundle_folder_names_are_safe() {
    assert_eq!(
        bundle_dir_name("meeting_1794929345531_27eac9"),
        "meeting_1794929345531_27eac9"
    );
    for bad in ["../etc", "a/b", "", ".hidden", "C:\\x", "名前"] {
        let name = bundle_dir_name(bad);
        assert!(name.starts_with("m-") && name.len() == 34, "{bad} -> {name}");
    }
}

/// Real data check: `TAURSCRIBE_SYNC_REAL_DB=<copy of a transcript_history.db>`.
/// Syncs that copy into a fresh database through a temporary folder.
#[test]
#[ignore]
fn a_real_database_copy_syncs_into_an_empty_one() {
    let Ok(path) = std::env::var("TAURSCRIBE_SYNC_REAL_DB") else {
        return;
    };
    let root = folder("real");
    let shared = root.join("shared");
    let work = root.join("source.db");
    std::fs::copy(path, &work).unwrap();
    let a = Device {
        conn: crate::library::db::open_app_db(&work).unwrap(),
        recordings: root.join("rec-a"),
        name: "a",
        include_audio: true,
    };
    let b = Device::new(&root, "b");
    let started = std::time::Instant::now();
    let ra = a.sync(&shared);
    let first = started.elapsed();
    let rb = b.sync(&shared);
    let count = |c: &Connection, sql: &str| c.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    for sql in [
        "SELECT count(*) FROM meetings",
        "SELECT count(*) FROM meeting_turns",
        "SELECT count(*) FROM meeting_tags",
        "SELECT count(*) FROM meeting_bookmarks",
    ] {
        assert_eq!(count(&a.conn, sql), count(&b.conn, sql), "{sql}");
    }
    let la = read_local(&a.conn, None, "dev-a").unwrap();
    let lb = read_local(&b.conn, None, "dev-b").unwrap();
    for (sid, m) in &la {
        let mut want = local_doc_for_hash(&m.doc);
        // No recordings here, so no word timings travel.
        want.turns.iter_mut().for_each(|t| t.words = None);
        assert_eq!(want, local_doc_for_hash(&lb[sid].doc), "{sid}");
    }
    let again = std::time::Instant::now();
    assert!(quiet(&a.sync(&shared)), "second pass on A wrote something");
    assert!(quiet(&b.sync(&shared)), "second pass on B wrote something");
    eprintln!(
        "A: {ra:?} in {first:?}\nB imported {} with {} problems\nquiet passes took {:?}",
        rb.imported,
        rb.problems.len(),
        again.elapsed() / 2
    );
    std::fs::remove_dir_all(root).unwrap();
}

fn me(d: &Device) -> DeviceInfo {
    DeviceInfo {
        id: format!("dev-{}", d.name),
        name: d.name.to_string(),
        platform: "macos".into(),
        updated_at: String::new(),
        color: None,
    }
}

fn add_dictation(d: &Device, text: &str) -> i64 {
    d.conn
        .execute(
            "INSERT INTO transcriptions(created_at,transcript,engine,grammar_llm_used,kind) VALUES('2026-11-17T12:00:00Z',?1,'granite',0,'dictation')",
            [text],
        )
        .unwrap();
    d.conn.last_insert_rowid()
}

fn dictations(d: &Device) -> Vec<(String, Option<String>)> {
    let mut stmt = d
        .conn
        .prepare("SELECT transcript, origin_device FROM transcriptions ORDER BY transcript")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn dictations_travel_with_the_computer_that_made_them_and_deletions_follow() {
    let root = folder("dictations");
    let shared = root.join("shared");
    let (a, b) = (Device::new(&root, "a"), Device::new(&root, "b"));
    let gone = add_dictation(&a, "Grocery list");
    add_dictation(&a, "Ship it Friday");
    assert_eq!(a.sync(&shared).dictations_sent, 2);
    let r = b.sync(&shared);
    assert_eq!(r.dictations_received, 2);
    assert!(r.changed_dictations);
    // B knows they came from A; A's own stay unmarked (made here).
    assert_eq!(
        dictations(&b),
        [
            ("Grocery list".into(), Some("dev-a".into())),
            ("Ship it Friday".into(), Some("dev-a".into()))
        ]
    );
    assert!(dictations(&a).iter().all(|(_, o)| o.is_none()));
    // B's own dictation reaches A, labelled as B's.
    add_dictation(&b, "Call the bank");
    b.sync(&shared);
    a.sync(&shared);
    assert!(dictations(&a).contains(&("Call the bank".into(), Some("dev-b".into()))));
    // An edit on B, then a deletion on A.
    b.conn
        .execute(
            "UPDATE transcriptions SET transcript='Grocery list: oat milk' WHERE transcript='Grocery list'",
            [],
        )
        .unwrap();
    b.sync(&shared);
    assert_eq!(a.sync(&shared).dictations_received, 1);
    assert!(dictations(&a).iter().any(|(t, _)| t == "Grocery list: oat milk"));
    a.conn
        .execute("DELETE FROM transcriptions WHERE id=?1", [gone])
        .unwrap();
    a.sync(&shared);
    assert_eq!(b.sync(&shared).dictations_removed, 1);
    assert_eq!(dictations(&a).len(), 2);
    assert_eq!(dictations(&b).len(), 2);
    assert!(quiet(&a.sync(&shared)) && quiet(&b.sync(&shared)));
    let r = a.sync(&shared);
    assert_eq!(r.dictations_sent + r.dictations_received + r.dictations_removed, 0);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn meetings_say_which_computer_recorded_them() {
    let root = folder("origin");
    let shared = root.join("shared");
    let (a, b) = (Device::new(&root, "a"), Device::new(&root, "b"));
    a.add("m1", "Standup", None);
    a.sync(&shared);
    b.sync(&shared);
    let origin = |d: &Device| -> Option<String> {
        d.conn
            .query_row("SELECT origin_device FROM meetings WHERE session_id='m1'", [], |r| {
                r.get(0)
            })
            .unwrap()
    };
    assert_eq!(origin(&a), None);
    assert_eq!(origin(&b).as_deref(), Some("dev-a"));
    // B renaming it doesn't change who recorded it.
    b.set_title("m1", "Standup (B)");
    b.sync(&shared);
    a.sync(&shared);
    assert_eq!(origin(&a).as_deref(), Some("dev-a"));
    let listed = crate::meetings::commands::meetings::list_meetings_in(&b.conn, None, None, None, None, None).unwrap();
    assert_eq!(listed[0].origin_device.as_deref(), Some("dev-a"));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn computers_list_each_other_and_a_rename_reaches_every_one() {
    let root = folder("devices");
    let shared = root.join("shared");
    let (a, b) = (Device::new(&root, "a"), Device::new(&root, "b"));
    a.sync(&shared);
    b.sync(&shared);
    a.sync(&shared);
    let names = |d: &Device| -> Vec<String> {
        devices::known_devices(&d.conn, &me(d))
            .unwrap()
            .into_iter()
            .map(|x| x.name)
            .collect()
    };
    // Each computer lists itself first.
    assert_eq!(names(&a), ["a", "b"]);
    assert_eq!(names(&b), ["b", "a"]);
    // A renames B; B picks it up and keeps it.
    devices::rename_device(&a.conn, &shared, "dev-b", "Windows laptop", &me(&a)).unwrap();
    assert_eq!(names(&a), ["a", "Windows laptop"]);
    b.sync(&shared);
    assert_eq!(names(&b), ["Windows laptop", "a"]);
    b.sync(&shared);
    assert_eq!(names(&b), ["Windows laptop", "a"]);
    assert!(devices::rename_device(&a.conn, &shared, "dev-b", "  ", &me(&a)).is_err());
    assert!(devices::rename_device(&a.conn, &shared, "dev-nobody", "Ghost", &me(&a)).is_err());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_computers_color_reaches_every_one_and_survives_a_rename() {
    let root = folder("device-colors");
    let shared = root.join("shared");
    let (a, b) = (Device::new(&root, "a"), Device::new(&root, "b"));
    a.sync(&shared);
    b.sync(&shared);
    let color_of = |d: &Device, id: &str| {
        devices::known_devices(&d.conn, &me(d))
            .unwrap()
            .into_iter()
            .find(|x| x.id == id)
            .and_then(|x| x.color)
    };
    assert_eq!(color_of(&a, "dev-b"), None);
    devices::color_device(&a.conn, &shared, "dev-b", Some("teal"), &me(&a)).unwrap();
    assert_eq!(color_of(&a, "dev-b").as_deref(), Some("teal"));
    b.sync(&shared);
    assert_eq!(color_of(&b, "dev-b").as_deref(), Some("teal"));
    // Renaming keeps the color; clearing it goes back to automatic.
    devices::rename_device(
        &b.conn,
        &shared,
        "dev-b",
        "A computer with a very long name indeed",
        &me(&b),
    )
    .unwrap();
    a.sync(&shared);
    assert_eq!(color_of(&a, "dev-b").as_deref(), Some("teal"));
    devices::color_device(&a.conn, &shared, "dev-b", None, &me(&a)).unwrap();
    b.sync(&shared);
    assert_eq!(color_of(&b, "dev-b"), None);
    assert!(devices::color_device(&a.conn, &shared, "dev-b", Some("#ff0000"), &me(&a)).is_err());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_unknown_color_from_a_newer_app_falls_back_to_automatic() {
    let root = folder("device-colors-newer");
    let shared = root.join("shared");
    let a = Device::new(&root, "a");
    a.sync(&shared);
    std::fs::write(
        shared.join("devices").join("dev-z.json"),
        r#"{"id":"dev-z","name":"z","platform":"linux","color":"chartreuse"}"#,
    )
    .unwrap();
    a.sync(&shared);
    let z = devices::known_devices(&a.conn, &me(&a))
        .unwrap()
        .into_iter()
        .find(|x| x.id == "dev-z")
        .unwrap();
    assert_eq!(z.color, None);
    std::fs::remove_dir_all(root).unwrap();
}

fn set_dictation(d: &Device, from: &str, to: &str) {
    d.conn
        .execute(
            "UPDATE transcriptions SET transcript=?2 WHERE transcript=?1",
            params![from, to],
        )
        .unwrap();
}

#[test]
fn a_dictation_edited_on_both_computers_keeps_this_computers_and_saves_the_other() {
    let root = folder("dictation-conflict");
    let shared = root.join("shared");
    let (a, b) = (Device::new(&root, "a"), Device::new(&root, "b"));
    add_dictation(&a, "Draft");
    a.sync(&shared);
    b.sync(&shared);
    set_dictation(&a, "Draft", "Draft (A)");
    set_dictation(&b, "Draft", "Draft (B)");
    a.sync(&shared);
    // B syncs second, sees A's edit in the folder and its own: B's wins here.
    let r = b.sync(&shared);
    assert_eq!((r.conflicts, r.dictations_sent), (1, 1));
    assert_eq!(dictations(&b)[0].0, "Draft (B)");
    a.sync(&shared);
    assert_eq!(dictations(&a)[0].0, "Draft (B)");
    // A's version is kept under conflicts/, not lost.
    let kept: Vec<_> = std::fs::read_dir(shared.join("conflicts")).unwrap().flatten().collect();
    assert_eq!(kept.len(), 1);
    assert!(kept[0].file_name().to_string_lossy().starts_with("dictation-"));
    let saved: dictations::DictationBundle = serde_json::from_slice(&std::fs::read(kept[0].path()).unwrap()).unwrap();
    assert_eq!(saved.dictation.transcript, "Draft (A)");
    assert!(quiet(&a.sync(&shared)) && quiet(&b.sync(&shared)));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_deleted_dictation_leaves_a_tombstone_and_an_edit_elsewhere_brings_it_back() {
    let root = folder("dictation-tombstone");
    let shared = root.join("shared");
    let (a, b) = (Device::new(&root, "a"), Device::new(&root, "b"));
    let id = add_dictation(&a, "Reminder");
    a.sync(&shared);
    b.sync(&shared);
    let files = |suffix: &str| -> usize {
        std::fs::read_dir(shared.join("dictations"))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(suffix))
            .count()
    };
    assert_eq!((files(".deleted.json"), files(".json")), (0, 1));
    a.conn.execute("DELETE FROM transcriptions WHERE id=?1", [id]).unwrap();
    a.sync(&shared);
    // The file is replaced by a tombstone, so other computers delete it too.
    assert_eq!((files(".deleted.json"), files(".json")), (1, 1));
    // B edited it before hearing of the deletion: the edit wins and it returns.
    set_dictation(&b, "Reminder", "Reminder: call at 3");
    let r = b.sync(&shared);
    assert_eq!((r.dictations_sent, r.dictations_removed), (1, 0));
    assert_eq!(files(".deleted.json"), 0);
    assert_eq!(a.sync(&shared).dictations_received, 1);
    let back: Vec<_> = dictations(&a).into_iter().map(|(t, _)| t).collect();
    assert_eq!(back, ["Reminder: call at 3"]);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn archiving_reaches_the_other_computer_and_unarchiving_follows() {
    let root = folder("archive");
    let shared = root.join("shared");
    let (a, b) = (Device::new(&root, "a"), Device::new(&root, "b"));
    let meeting = a.add("meeting_1", "Weekly sync", None);
    let dictation = add_dictation(&a, "Grocery list");
    a.sync(&shared);
    b.sync(&shared);
    let archived = |d: &Device| -> (i64, i64) {
        (
            d.conn
                .query_row("SELECT archived FROM meetings", [], |r| r.get(0))
                .unwrap(),
            d.conn
                .query_row("SELECT archived FROM transcriptions", [], |r| r.get(0))
                .unwrap(),
        )
    };
    assert_eq!(archived(&b), (0, 0));
    // Never-archived entries are written without the field, as before.
    let file = std::fs::read_to_string(shared.join("meetings").join("meeting_1").join("meeting.json")).unwrap();
    assert!(!file.contains("archived"));

    crate::meetings::commands::meetings::set_meeting_archived_in(&a.conn, meeting, true).unwrap();
    crate::library::commands::history::set_transcript_archived_in(&a.conn, dictation, true).unwrap();
    a.sync(&shared);
    b.sync(&shared);
    assert_eq!(archived(&b), (1, 1));
    assert!(quiet(&a.sync(&shared)) && quiet(&b.sync(&shared)));

    let b_meeting = b.id("meeting_1");
    crate::meetings::commands::meetings::set_meeting_archived_in(&b.conn, b_meeting, false).unwrap();
    b.sync(&shared);
    a.sync(&shared);
    assert_eq!(archived(&a), (0, 1));
    assert!(quiet(&a.sync(&shared)) && quiet(&b.sync(&shared)));
    std::fs::remove_dir_all(root).unwrap();
}

/// The five finished-pass outcomes, each on its own meeting, after every write
/// has committed. A later pass then writes nothing.
#[test]
fn a_finished_pass_exports_imports_keeps_the_local_edit_tombstones_and_restores() {
    let root = folder("outcomes");
    let shared = root.join("shared");
    let (a, b) = (Device::new(&root, "a"), Device::new(&root, "b"));
    a.add("both", "Both", None);
    a.add("doomed", "Doomed", None);
    a.add("back", "Back", None);
    a.sync(&shared);
    b.sync(&shared);

    a.add("only-local", "Only local", None);
    b.add("only-remote", "Only remote", None);
    a.set_title("both", "Both (A)");
    b.set_title("both", "Both (B)");
    crate::meetings::commands::meetings::delete_meeting_internal(&a.conn, a.id("doomed")).unwrap();
    crate::meetings::commands::meetings::delete_meeting_internal(&a.conn, a.id("back")).unwrap();
    b.set_title("back", "Back (edited)");

    let wrote = a.sync(&shared);
    assert_eq!(wrote.exported, 2, "only-local and A's edit of both");
    assert!(shared.join("meetings/only-local/meeting.json").is_file());
    assert!(shared.join("meetings/doomed/deleted.json").is_file());
    assert!(!shared.join("meetings/doomed/meeting.json").exists());
    assert!(shared.join("meetings/back/deleted.json").is_file());

    // B syncs second: its edit of `both` is the one kept, and A's is the loser.
    let pass = b.sync(&shared);
    assert_eq!(
        (pass.exported, pass.imported, pass.removed, pass.conflicts, pass.updated),
        (3, 1, 1, 1, 0),
        "{pass:?}"
    );
    assert!(pass.problems.is_empty(), "{:?}", pass.problems);
    assert_eq!(b.titles(), ["Back (edited)", "Both (B)", "Only local", "Only remote"]);
    assert!(!shared.join("meetings/back/deleted.json").exists());
    assert!(shared.join("meetings/back/meeting.json").is_file());
    assert!(shared.join("meetings/doomed/deleted.json").is_file());
    let kept: Vec<_> = std::fs::read_dir(shared.join("conflicts")).unwrap().flatten().collect();
    assert_eq!(kept.len(), 1);
    let saved: Bundle = serde_json::from_slice(&std::fs::read(kept[0].path()).unwrap()).unwrap();
    assert_eq!(saved.meeting.title, "Both (A)");
    assert_eq!(saved.session_id, "both");

    // The deletion does not return; the later edit does, on the computer that deleted it.
    let back = a.sync(&shared);
    assert_eq!(
        (back.imported, back.updated, back.exported, back.conflicts),
        (2, 1, 0, 0)
    );
    assert_eq!(a.titles(), b.titles());
    assert_eq!(
        serde_json::from_slice::<Bundle>(&std::fs::read(shared.join("meetings/both/meeting.json")).unwrap())
            .unwrap()
            .meeting
            .title,
        "Both (B)"
    );
    assert!(quiet(&a.sync(&shared)) && quiet(&b.sync(&shared)));
    std::fs::remove_dir_all(root).unwrap();
}

fn sync_id_of(d: &Device, text: &str) -> String {
    d.conn
        .query_row("SELECT sync_id FROM transcriptions WHERE transcript=?1", [text], |r| {
            r.get(0)
        })
        .unwrap()
}

fn dictation_id(d: &Device, text: &str) -> i64 {
    d.conn
        .query_row("SELECT id FROM transcriptions WHERE transcript=?1", [text], |r| {
            r.get(0)
        })
        .unwrap()
}

/// Same five outcomes for dictations, on one finished pass.
#[test]
fn a_finished_dictation_pass_exports_imports_keeps_the_local_edit_tombstones_and_restores() {
    let root = folder("dictation-outcomes");
    let shared = root.join("shared");
    let (a, b) = (Device::new(&root, "a"), Device::new(&root, "b"));
    add_dictation(&a, "Both");
    add_dictation(&a, "Doomed");
    add_dictation(&a, "Back");
    a.sync(&shared);
    b.sync(&shared);
    let doomed_sync = sync_id_of(&a, "Doomed");
    let back_sync = sync_id_of(&a, "Back");

    add_dictation(&a, "Only local");
    add_dictation(&b, "Only remote");
    set_dictation(&a, "Both", "Both (A)");
    set_dictation(&b, "Both", "Both (B)");
    a.conn
        .execute("DELETE FROM transcriptions WHERE id=?1", [dictation_id(&a, "Doomed")])
        .unwrap();
    a.conn
        .execute("DELETE FROM transcriptions WHERE id=?1", [dictation_id(&a, "Back")])
        .unwrap();
    set_dictation(&b, "Back", "Back (edited)");

    let wrote = a.sync(&shared);
    assert_eq!(wrote.dictations_sent, 2);
    assert!(shared.join(format!("dictations/{doomed_sync}.deleted.json")).is_file());
    assert!(!shared.join(format!("dictations/{doomed_sync}.json")).exists());
    assert!(shared.join(format!("dictations/{back_sync}.deleted.json")).is_file());

    let pass = b.sync(&shared);
    assert_eq!(
        (
            pass.dictations_sent,
            pass.dictations_received,
            pass.dictations_removed,
            pass.conflicts
        ),
        (3, 1, 1, 1),
        "{pass:?}"
    );
    assert!(pass.problems.is_empty(), "{:?}", pass.problems);
    let texts = |d: &Device| -> Vec<String> { dictations(d).into_iter().map(|(t, _)| t).collect() };
    assert_eq!(texts(&b), ["Back (edited)", "Both (B)", "Only local", "Only remote"]);
    assert!(shared.join(format!("dictations/{back_sync}.json")).is_file());
    assert!(!shared.join(format!("dictations/{back_sync}.deleted.json")).exists());
    assert!(shared.join(format!("dictations/{doomed_sync}.deleted.json")).is_file());
    let kept: Vec<_> = std::fs::read_dir(shared.join("conflicts")).unwrap().flatten().collect();
    assert_eq!(kept.len(), 1);
    assert!(kept[0].file_name().to_string_lossy().starts_with("dictation-"));
    let saved: dictations::DictationBundle = serde_json::from_slice(&std::fs::read(kept[0].path()).unwrap()).unwrap();
    assert_eq!(saved.dictation.transcript, "Both (A)");

    let back = a.sync(&shared);
    assert_eq!(back.dictations_received, 3);
    assert_eq!(texts(&a), texts(&b));
    assert!(quiet(&a.sync(&shared)) && quiet(&b.sync(&shared)));
    std::fs::remove_dir_all(root).unwrap();
}

/// Tests that open the unit-test app database share it with other modules'
/// tests (backup, history, meeting list), so they share one lock too.
fn app_db_lock() -> std::sync::MutexGuard<'static, ()> {
    crate::app::test_profile::app_db_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn reset_app_rows(conn: &Connection) {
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

fn add_app_meeting(conn: &Connection, session: &str, title: &str) {
    conn.execute(
        "INSERT INTO meetings(session_id,title,platform,app_name,url,created_at,duration_ms,transcript_raw,category)
         VALUES(?1,?2,'Google Meet','Chrome','https://meet.example/abc','2026-11-17T10:00:00Z',60000,'Hello','work')",
        params![session, title],
    )
    .unwrap();
}

fn sync_hashes(conn: &Connection) -> Vec<(String, String, String)> {
    let mut stmt = conn
        .prepare("SELECT session_id, local_hash, remote_hash FROM meeting_sync_state ORDER BY session_id")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn app_title(conn: &Connection, session: &str) -> String {
    conn.query_row("SELECT title FROM meetings WHERE session_id=?1", [session], |r| {
        r.get(0)
    })
    .unwrap()
}

/// A switch that returns has dropped the previous folder's hashes. The pass
/// after that exports what only this computer has, imports what only the new
/// folder has, and conflict-copies a meeting both sides already had.
fn completed_switch(switch_to: impl FnOnce(&Path)) {
    let _guard = app_db_lock();
    let conn = crate::meetings::commands::meetings::open_connection().unwrap();
    reset_app_rows(&conn);
    let scratch = std::env::temp_dir().join(format!("taurscribe-switch-{:016x}", rand::random::<u64>()));
    let recordings = scratch.join("rec");
    let old = scratch.join("old");
    let new = scratch.join("new");
    std::fs::create_dir_all(recordings.join("audio")).unwrap();
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&new).unwrap();
    save_config(&SyncConfig {
        folder: Some(old.to_string_lossy().into_owned()),
        include_audio: true,
    })
    .unwrap();
    add_app_meeting(&conn, "only-local", "Only local");
    add_app_meeting(&conn, "shared", "Shared here");
    let first = sync_pass(&conn, &old, true, &recordings).unwrap();
    assert_eq!(first.exported, 2);
    let previous = sync_hashes(&conn);
    assert_eq!(previous.len(), 2);

    let peer_root = scratch.join("peer");
    let peer = Device::new(&peer_root, "peer");
    peer.add("shared", "Shared in the folder", None);
    peer.add("only-remote", "Only remote", None);
    peer.sync(&new);

    switch_to(&new);
    assert!(
        sync_hashes(&conn).is_empty(),
        "a completed switch does not keep the previous folder's hashes"
    );
    assert_eq!(load_config().folder.as_deref(), Some(new.to_str().unwrap()));

    let report = sync_pass(&conn, &new, true, &recordings).unwrap();
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    assert_eq!(
        (
            report.exported,
            report.imported,
            report.updated,
            report.conflicts,
            report.removed
        ),
        (1, 1, 1, 1, 0),
        "{report:?}"
    );
    assert_eq!(
        report.dictations_sent + report.dictations_received + report.dictations_removed,
        0
    );
    let exported: Bundle =
        serde_json::from_slice(&std::fs::read(new.join("meetings/only-local/meeting.json")).unwrap()).unwrap();
    assert_eq!(exported.meeting.title, "Only local");
    assert_eq!(app_title(&conn, "shared"), "Shared in the folder");
    assert_eq!(app_title(&conn, "only-remote"), "Only remote");
    let kept: Vec<_> = std::fs::read_dir(new.join("conflicts")).unwrap().flatten().collect();
    assert_eq!(kept.len(), 1);
    let saved: Bundle = serde_json::from_slice(&std::fs::read(kept[0].path()).unwrap()).unwrap();
    assert_eq!(saved.meeting.title, "Shared here");
    let shared_now = sync_hashes(&conn)
        .into_iter()
        .find(|row| row.0 == "shared")
        .expect("shared is synced to the new folder");
    let shared_then = previous.iter().find(|row| row.0 == "shared").unwrap();
    assert_ne!(shared_now.1, shared_then.1);
    assert_ne!(shared_now.2, shared_then.2);
    assert!(quiet(&sync_pass(&conn, &new, true, &recordings).unwrap()));
    drop(conn);
    let _ = std::fs::remove_dir_all(scratch);
}

#[test]
fn set_meeting_sync_exports_into_the_new_folder_without_reusing_hashes() {
    completed_switch(|folder| {
        let status =
            tauri::async_runtime::block_on(set_meeting_sync(Some(folder.to_string_lossy().into_owned()), true))
                .unwrap();
        assert_eq!(status.folder.as_deref(), Some(folder.to_str().unwrap()));
    });
}

#[test]
fn use_folder_exports_into_the_new_folder_without_reusing_hashes() {
    completed_switch(|folder| use_folder(folder).unwrap());
}

#[test]
fn set_meeting_sync_rejects_a_missing_or_unwritable_folder_before_clearing_state() {
    let _guard = app_db_lock();
    let conn = crate::meetings::commands::meetings::open_connection().unwrap();
    reset_app_rows(&conn);
    let scratch = std::env::temp_dir().join(format!("taurscribe-switch-bad-{:016x}", rand::random::<u64>()));
    let recordings = scratch.join("rec");
    let current = scratch.join("current");
    std::fs::create_dir_all(recordings.join("audio")).unwrap();
    std::fs::create_dir_all(&current).unwrap();
    save_config(&SyncConfig {
        folder: Some(current.to_string_lossy().into_owned()),
        include_audio: true,
    })
    .unwrap();
    add_app_meeting(&conn, "kept", "Kept");
    assert_eq!(sync_pass(&conn, &current, true, &recordings).unwrap().exported, 1);
    let hashes = sync_hashes(&conn);
    let config = load_config();
    assert_eq!(hashes.len(), 1);

    let missing = scratch.join("missing");
    let missing_err =
        tauri::async_runtime::block_on(set_meeting_sync(Some(missing.to_string_lossy().into_owned()), true))
            .unwrap_err();
    assert_eq!(missing_err, "Choose an existing folder to sync with.");
    assert_eq!(sync_hashes(&conn), hashes);
    assert_eq!(load_config(), config);

    let locked = scratch.join("locked");
    std::fs::create_dir_all(&locked).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        let denied = std::fs::write(locked.join("expect-write"), b"ok").unwrap_err();
        let err = tauri::async_runtime::block_on(set_meeting_sync(Some(locked.to_string_lossy().into_owned()), true))
            .unwrap_err();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(err, format!("Taurscribe can't write to that folder: {denied}"));
        assert_eq!(sync_hashes(&conn), hashes);
        assert_eq!(load_config(), config);
    }
    drop(conn);
    let _ = std::fs::remove_dir_all(scratch);
}

#[test]
fn untracked_dictation_collision_saves_local_conflict_copy_before_importing() {
    let root = folder("dictation-untracked-conflict");
    let shared = root.join("shared");
    let (a, b) = (Device::new(&root, "a"), Device::new(&root, "b"));
    add_dictation(&a, "Original");
    a.sync(&shared);
    b.sync(&shared);

    clear_sync_cursors(&b.conn).unwrap();
    set_dictation(&a, "Original", "Remote edit");
    a.sync(&shared);
    set_dictation(&b, "Original", "Local edit");

    let r = b.sync(&shared);
    assert_eq!(r.conflicts, 1);
    assert_eq!(r.dictations_received, 1);
    assert!(r.changed_dictations);
    assert_eq!(dictations(&b), [("Remote edit".into(), Some("dev-a".into()))]);
    let kept: Vec<_> = std::fs::read_dir(shared.join("conflicts")).unwrap().flatten().collect();
    assert_eq!(kept.len(), 1);
    assert!(kept[0].file_name().to_string_lossy().starts_with("dictation-"));
    let saved: dictations::DictationBundle = serde_json::from_slice(&std::fs::read(kept[0].path()).unwrap()).unwrap();
    assert_eq!(saved.dictation.transcript, "Local edit");
    assert!(quiet(&b.sync(&shared)));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn late_arriving_audio_preserves_speaker_merges_and_turns() {
    let root = folder("late-audio-merges");
    let shared = root.join("shared");
    let (a, b) = (Device::new(&root, "a"), Device::new(&root, "b"));
    a.add("m1", "Demo", Some(b"full recording bytes"));
    a.sync(&shared);

    let audio = shared.join("meetings/m1/audio.webm");
    std::fs::write(&audio, b"partial").unwrap();
    assert_eq!(b.sync(&shared).imported, 1);
    assert_eq!(b.audio("m1"), None);

    let meeting_id = b.id("m1");
    b.conn
        .execute(
            "INSERT INTO meeting_speaker_merges(meeting_id,from_speaker_id,from_speaker_name,into_speaker_id,into_speaker_name,turns_json,created_at)
             VALUES(?1,'spk_2','Speaker 2','sam','Sam','[]','2026-11-17T10:05:00Z')",
            [meeting_id],
        )
        .unwrap();
    let turn_ids = |conn: &Connection| -> Vec<i64> {
        let mut stmt = conn
            .prepare("SELECT id FROM meeting_turns WHERE meeting_id=?1 ORDER BY start_ms,id")
            .unwrap();
        stmt.query_map([meeting_id], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    let before_turns = turn_ids(&b.conn);

    std::fs::write(&audio, b"full recording bytes").unwrap();
    let r = b.sync(&shared);
    assert_eq!(r.changed_ids, vec![meeting_id]);
    assert_eq!(std::fs::read(b.audio("m1").unwrap()).unwrap(), b"full recording bytes");
    let merges: i64 = b
        .conn
        .query_row(
            "SELECT count(*) FROM meeting_speaker_merges WHERE meeting_id=?1",
            [meeting_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        merges, 1,
        "attaching late audio must preserve speaker merge undo history"
    );
    assert_eq!(
        turn_ids(&b.conn),
        before_turns,
        "attaching late audio must not rewrite turns"
    );
    assert!(quiet(&b.sync(&shared)));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn folder_switch_clears_dictation_sync_cursors_too() {
    let _guard = app_db_lock();
    let conn = crate::meetings::commands::meetings::open_connection().unwrap();
    reset_app_rows(&conn);
    let scratch = std::env::temp_dir().join(format!("taurscribe-dict-switch-{:016x}", rand::random::<u64>()));
    let recordings = scratch.join("rec");
    let old = scratch.join("old");
    let new = scratch.join("new");
    std::fs::create_dir_all(recordings.join("audio")).unwrap();
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&new).unwrap();
    save_config(&SyncConfig {
        folder: Some(old.to_string_lossy().into_owned()),
        include_audio: true,
    })
    .unwrap();
    conn.execute(
        "INSERT INTO transcriptions(created_at,transcript,engine,grammar_llm_used,kind) VALUES('2026-11-17T12:00:00Z','Carry over','granite',0,'dictation')",
        [],
    )
    .unwrap();
    assert_eq!(sync_pass(&conn, &old, true, &recordings).unwrap().dictations_sent, 1);
    let before: i64 = conn
        .query_row("SELECT count(*) FROM dictation_sync_state", [], |r| r.get(0))
        .unwrap();
    assert_eq!(before, 1);

    use_folder(&new).unwrap();
    let after: i64 = conn
        .query_row("SELECT count(*) FROM dictation_sync_state", [], |r| r.get(0))
        .unwrap();
    assert_eq!(after, 0, "switching folders must clear dictation sync cursors");
    assert_eq!(sync_pass(&conn, &new, true, &recordings).unwrap().dictations_sent, 1);

    let _ = tauri::async_runtime::block_on(set_meeting_sync(None, true));
    drop(conn);
    let _ = std::fs::remove_dir_all(scratch);
}

#[test]
fn set_meeting_sync_returns_devices_and_use_folder_clears_stale_status() {
    let _guard = app_db_lock();
    let conn = crate::meetings::commands::meetings::open_connection().unwrap();
    reset_app_rows(&conn);
    let scratch = std::env::temp_dir().join(format!("taurscribe-status-{:016x}", rand::random::<u64>()));
    let old = scratch.join("old");
    let new = scratch.join("new");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&new).unwrap();

    let status =
        tauri::async_runtime::block_on(set_meeting_sync(Some(old.to_string_lossy().into_owned()), true)).unwrap();
    assert!(!status.devices.is_empty(), "set_meeting_sync must populate devices");
    assert_eq!(status.devices[0].id, this_device().id);

    let synced = runtime::run_pass(None);
    assert!(synced.last_sync.is_some());
    assert!(synced.last_report.is_some());

    use_folder(&new).unwrap();
    let switched = tauri::async_runtime::block_on(get_meeting_sync());
    assert_eq!(switched.folder.as_deref(), Some(new.to_str().unwrap()));
    assert!(switched.last_sync.is_none());
    assert!(switched.last_error.is_none());
    assert!(switched.last_report.is_none());
    assert!(!switched.devices.is_empty());

    let _ = tauri::async_runtime::block_on(set_meeting_sync(None, true));
    drop(conn);
    let _ = std::fs::remove_dir_all(scratch);
}

#[test]
fn concurrent_device_rename_and_color_preserve_both_edits() {
    let _guard = app_db_lock();
    let conn = crate::meetings::commands::meetings::open_connection().unwrap();
    reset_app_rows(&conn);
    let scratch = std::env::temp_dir().join(format!("taurscribe-dev-race-{:016x}", rand::random::<u64>()));
    let shared = scratch.join("shared");
    std::fs::create_dir_all(&shared).unwrap();

    let me = this_device();
    tauri::async_runtime::block_on(set_meeting_sync(Some(shared.to_string_lossy().into_owned()), true)).unwrap();
    runtime::run_pass(None);

    for i in 0..8 {
        let name = format!("Studio Mac {i}");
        let color = devices::COLORS[i % devices::COLORS.len()].to_string();
        let id_a = me.id.clone();
        let id_b = me.id.clone();
        let name_clone = name.clone();
        let color_clone = color.clone();
        std::thread::scope(|s| {
            let t1 = s.spawn(move || tauri::async_runtime::block_on(rename_sync_device(id_a, name_clone)));
            let t2 = s.spawn(move || tauri::async_runtime::block_on(set_sync_device_color(id_b, Some(color_clone))));
            t1.join().unwrap().unwrap();
            t2.join().unwrap().unwrap();
        });
        let file_path = shared.join("devices").join(format!("{}.json", bundle_dir_name(&me.id)));
        let on_disk: DeviceInfo = serde_json::from_slice(&std::fs::read(&file_path).unwrap()).unwrap();
        assert_eq!(on_disk.name, name);
        assert_eq!(on_disk.color.as_deref(), Some(color.as_str()));
        let in_db = devices::known_devices(&conn, &me)
            .unwrap()
            .into_iter()
            .find(|d| d.id == me.id)
            .unwrap();
        assert_eq!(in_db.name, name);
        assert_eq!(in_db.color.as_deref(), Some(color.as_str()));
    }

    let _ = conn.execute("DELETE FROM sync_devices WHERE id=?1", [&me.id]);
    let _ = tauri::async_runtime::block_on(set_meeting_sync(None, true));
    drop(conn);
    let _ = std::fs::remove_dir_all(scratch);
}

#[test]
fn run_pass_finishes_pending_folder_switch_and_stale_marker_keeps_cursors() {
    let _guard = app_db_lock();
    let conn = crate::meetings::commands::meetings::open_connection().unwrap();
    reset_app_rows(&conn);
    let scratch = std::env::temp_dir().join(format!("taurscribe-pending-{:016x}", rand::random::<u64>()));
    let old = scratch.join("old");
    let new = scratch.join("new");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::create_dir_all(&new).unwrap();

    save_config(&SyncConfig {
        folder: Some(old.to_string_lossy().into_owned()),
        include_audio: true,
    })
    .unwrap();
    add_app_meeting(&conn, "m1", "Local title");
    runtime::run_pass(None);
    assert_eq!(sync_hashes(&conn).len(), 1);

    // Simulate an interrupted switch: cursors were cleared and pending points to `new`,
    // while sync.json still names `old` (which also has a divergent remote edit).
    let mut old_bundle: Bundle =
        serde_json::from_slice(&std::fs::read(old.join("meetings/m1/meeting.json")).unwrap()).unwrap();
    old_bundle.meeting.title = "Old folder edit".into();
    std::fs::write(
        old.join("meetings/m1/meeting.json"),
        serde_json::to_vec(&old_bundle).unwrap(),
    )
    .unwrap();
    clear_sync_cursors(&conn).unwrap();
    let pending_path = pending_sync_folder_path().unwrap();
    write_atomic(
        &pending_path,
        &serde_json::to_vec(&PendingSyncFolder {
            folder: Some(new.to_string_lossy().into_owned()),
            include_audio: true,
        })
        .unwrap(),
    )
    .unwrap();

    let status = runtime::run_pass(None);
    assert!(!has_pending_sync_folder());
    assert_eq!(load_config().folder.as_deref(), Some(new.to_str().unwrap()));
    assert_eq!(status.folder.as_deref(), Some(new.to_str().unwrap()));
    assert!(new.join("meetings/m1/meeting.json").is_file());
    assert!(
        !old.join("conflicts").exists(),
        "run_pass must not sync against old folder"
    );
    assert_eq!(app_title(&conn, "m1"), "Local title");
    let hashes = sync_hashes(&conn);
    assert_eq!(hashes.len(), 1);

    // A stale pending marker for the same folder with a different include_audio must not
    // wipe cursors or revert include_audio.
    save_config(&SyncConfig {
        folder: Some(new.to_string_lossy().into_owned()),
        include_audio: false,
    })
    .unwrap();
    write_atomic(
        &pending_path,
        &serde_json::to_vec(&PendingSyncFolder {
            folder: Some(new.to_string_lossy().into_owned()),
            include_audio: true,
        })
        .unwrap(),
    )
    .unwrap();
    finish_pending_sync_folder(&conn).unwrap();
    assert!(!has_pending_sync_folder());
    assert!(!load_config().include_audio);
    assert_eq!(sync_hashes(&conn), hashes);

    let _ = tauri::async_runtime::block_on(set_meeting_sync(None, true));
    drop(conn);
    let _ = std::fs::remove_dir_all(scratch);
}

#[test]
fn turning_sync_off_and_on_again_keeps_what_was_synced() {
    let _guard = app_db_lock();
    let conn = crate::meetings::commands::meetings::open_connection().unwrap();
    reset_app_rows(&conn);
    let scratch = std::env::temp_dir().join(format!("taurscribe-off-on-{:016x}", rand::random::<u64>()));
    let recordings = scratch.join("rec");
    let shared = scratch.join("shared");
    let other = scratch.join("other");
    std::fs::create_dir_all(recordings.join("audio")).unwrap();
    std::fs::create_dir_all(&shared).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let folder = shared.to_string_lossy().into_owned();
    tauri::async_runtime::block_on(set_meeting_sync(Some(folder.clone()), true)).unwrap();
    add_app_meeting(&conn, "kept", "Kept");
    add_app_meeting(&conn, "deleted", "Deleted while off");
    assert_eq!(sync_pass(&conn, &shared, true, &recordings).unwrap().exported, 2);
    let hashes = sync_hashes(&conn);

    tauri::async_runtime::block_on(set_meeting_sync(None, true)).unwrap();
    assert_eq!(sync_hashes(&conn), hashes, "turning sync off keeps the cursors");
    // While off: an edit, and a deletion.
    conn.execute(
        "UPDATE meetings SET title='Edited while off' WHERE session_id='kept'",
        [],
    )
    .unwrap();
    let gone: i64 = conn
        .query_row("SELECT id FROM meetings WHERE session_id='deleted'", [], |r| r.get(0))
        .unwrap();
    crate::meetings::commands::meetings::delete_meeting_internal(&conn, gone).unwrap();

    tauri::async_runtime::block_on(set_meeting_sync(Some(folder.clone()), true)).unwrap();
    assert_eq!(sync_hashes(&conn), hashes, "the same folder again keeps the cursors");
    let r = sync_pass(&conn, &shared, true, &recordings).unwrap();
    assert_eq!((r.exported, r.imported, r.updated, r.conflicts), (1, 0, 0, 0), "{r:?}");
    assert_eq!(app_title(&conn, "kept"), "Edited while off");
    let bundle: Bundle =
        serde_json::from_slice(&std::fs::read(shared.join("meetings/kept/meeting.json")).unwrap()).unwrap();
    assert_eq!(bundle.meeting.title, "Edited while off");
    // The deletion reaches the folder instead of the meeting coming back.
    assert!(shared.join("meetings/deleted/deleted.json").is_file());
    let back: i64 = conn
        .query_row("SELECT count(*) FROM meetings WHERE session_id='deleted'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(back, 0);
    assert!(!shared.join("conflicts").exists());

    // A different folder still starts fresh, and so does coming back from it.
    tauri::async_runtime::block_on(set_meeting_sync(Some(other.to_string_lossy().into_owned()), true)).unwrap();
    assert!(sync_hashes(&conn).is_empty());
    sync_pass(&conn, &other, true, &recordings).unwrap();
    tauri::async_runtime::block_on(set_meeting_sync(Some(folder), true)).unwrap();
    assert!(sync_hashes(&conn).is_empty());

    let _ = tauri::async_runtime::block_on(set_meeting_sync(None, true));
    drop(conn);
    let _ = std::fs::remove_dir_all(scratch);
}

#[test]
fn a_backup_snapshot_forgets_which_folder_its_cursors_were_for() {
    let conn = crate::app::test_support::app_db();
    set_cursor_folder(&conn, "/shared").unwrap();
    assert_eq!(cursor_folder(&conn).unwrap().as_deref(), Some("/shared"));
    clear_sync_cursors(&conn).unwrap();
    assert_eq!(cursor_folder(&conn).unwrap(), None);
}

#[test]
fn taking_the_folders_version_without_a_cursor_keeps_this_computers_recording() {
    let root = folder("no-cursor-audio");
    let shared = root.join("shared");
    let (a, b) = (Device::new(&root, "a"), Device::new(&root, "b"));
    a.add("m1", "From A", Some(b"recording made on A"));
    b.add("m1", "From B", Some(b"recording made on B"));
    let mine = b.audio("m1").unwrap();
    a.sync(&shared);
    let r = b.sync(&shared);
    assert_eq!((r.conflicts, r.updated), (1, 1), "{r:?}");
    assert_eq!(b.titles(), ["From A"]);
    assert_eq!(std::fs::read(b.audio("m1").unwrap()).unwrap(), b"recording made on A");
    assert_eq!(
        std::fs::read(&mine).unwrap(),
        b"recording made on B",
        "B's own recording stays"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_conflict_copy_is_written_once_however_often_a_pass_retries() {
    let root = folder("conflict-once");
    let doc = serde_json::json!({ "title": "Kept version" });
    keep_conflict_file(&root, "m1", "aaaaaaaaaaaaaaaaaaaa", &doc).unwrap();
    keep_conflict_file(&root, "m1", "aaaaaaaaaaaaaaaaaaaa", &doc).unwrap();
    let count = || std::fs::read_dir(root.join("conflicts")).unwrap().count();
    assert_eq!(count(), 1);
    // Another version of the same meeting, or another meeting, is kept too.
    keep_conflict_file(&root, "m1", "bbbbbbbbbbbbbbbbbbbb", &doc).unwrap();
    keep_conflict_file(&root, "m1-x", "aaaaaaaaaaaaaaaaaaaa", &doc).unwrap();
    assert_eq!(count(), 3);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_edit_made_during_a_pass_is_not_replaced_or_deleted() {
    let root = folder("edit-during-pass");
    let shared = root.join("shared");
    let (a, b) = (Device::new(&root, "a"), Device::new(&root, "b"));
    a.add("m1", "Planning", None);
    a.add("m2", "Review", None);
    a.sync(&shared);
    b.sync(&shared);
    a.set_title("m1", "Planning (A)");
    crate::meetings::commands::meetings::delete_meeting_internal(&a.conn, a.id("m2")).unwrap();
    a.sync(&shared);

    // B's pass read its meetings, then the user edited both before it got to them.
    let before = read_local(&b.conn, None, "dev-b").unwrap();
    b.set_title("m1", "Planning (B, during the pass)");
    b.set_title("m2", "Review (B, during the pass)");
    let mut report = PassReport::default();
    sync_meetings_from(&b.conn, &shared, true, &b.recordings, &me(&b), &mut report, before).unwrap();
    assert_eq!((report.updated, report.removed), (0, 0), "{report:?}");
    assert_eq!(
        b.titles(),
        ["Planning (B, during the pass)", "Review (B, during the pass)"]
    );

    // The next pass sees the edits: they win, and A's version is kept.
    let r = b.sync(&shared);
    assert_eq!((r.exported, r.conflicts, r.removed), (2, 1, 0), "{r:?}");
    a.sync(&shared);
    assert_eq!(a.titles(), b.titles());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_dictation_deleted_elsewhere_takes_its_review_recording_with_it() {
    let root = folder("dictation-review-audio");
    let shared = root.join("shared");
    let (a, b) = (Device::new(&root, "a"), Device::new(&root, "b"));
    add_dictation(&a, "Note to self");
    a.sync(&shared);
    b.sync(&shared);
    let wav = b
        .recordings
        .join("audio")
        .join(format!("dictation_{:032x}.wav", rand::random::<u128>()));
    std::fs::write(&wav, b"RIFF review copy").unwrap();
    b.conn
        .execute(
            "UPDATE transcriptions SET review_audio_path=?1 WHERE transcript='Note to self'",
            [wav.to_string_lossy()],
        )
        .unwrap();
    a.conn.execute("DELETE FROM transcriptions", []).unwrap();
    a.sync(&shared);
    let r = b.sync(&shared);
    assert_eq!(r.dictations_removed, 1, "{r:?}");
    assert!(dictations(&b).is_empty());
    assert!(!wav.exists(), "the review recording goes with the dictation");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_dictation_saved_without_a_sync_id_mid_pass_does_not_stop_the_pass() {
    let root = folder("dictation-null-sync-id");
    let shared = root.join("shared");
    let a = Device::new(&root, "a");
    add_dictation(&a, "Has an id");
    a.sync(&shared);
    // As if saved after the pass gave every row an id.
    a.conn
        .execute(
            "INSERT INTO transcriptions(created_at,transcript,engine,grammar_llm_used,kind,sync_id) VALUES('2026-11-17T12:00:00Z','No id yet','granite',0,'dictation',NULL)",
            [],
        )
        .unwrap();
    let local = dictations::read_local(&a.conn, None, "dev-a").unwrap();
    assert_eq!(local.len(), 1);
    std::fs::remove_dir_all(root).unwrap();
}

/// A meeting on both computers whose recording A then replaced; B's folder has
/// A's meeting.json but still the old recording. Returns the bundle folder.
fn replaced_recording_still_arriving(root: &Path, a: &Device, b: &Device) -> PathBuf {
    let shared = root.join("shared");
    a.add("m1", "Planning", Some(b"OLD bytes"));
    a.sync(&shared);
    b.sync(&shared);
    let trimmed = a.recordings.join("audio").join("m1-trimmed.webm");
    std::fs::write(&trimmed, b"NEW trimmed bytes").unwrap();
    a.conn
        .execute(
            "UPDATE meetings SET audio_path=?1, title='Planning (A)' WHERE session_id='m1'",
            [trimmed.to_string_lossy()],
        )
        .unwrap();
    a.sync(&shared);
    let bundle = std::fs::read_dir(shared.join("meetings"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    std::fs::write(bundle.join("audio.webm"), b"OLD bytes").unwrap();
    bundle
}

fn recording(d: &Device) -> Vec<u8> {
    std::fs::read(d.audio("m1").unwrap()).unwrap()
}

#[test]
fn a_conflict_waits_for_the_other_recording_instead_of_losing_it() {
    let root = folder("conflict-audio-arriving");
    let shared = root.join("shared");
    let (a, b) = (Device::new(&root, "a"), Device::new(&root, "b"));
    let bundle = replaced_recording_still_arriving(&root, &a, &b);
    b.set_title("m1", "Planning (B)");
    for _ in 0..2 {
        let r = b.sync(&shared);
        assert_eq!((r.exported, r.conflicts), (0, 0), "{r:?}");
    }
    assert_eq!(b.titles(), ["Planning (B)"]);

    // It arrives: B's version goes out and A's recording is under conflicts/.
    std::fs::write(bundle.join("audio.webm"), b"NEW trimmed bytes").unwrap();
    let r = b.sync(&shared);
    assert_eq!((r.exported, r.conflicts), (1, 1), "{r:?}");
    let kept = std::fs::read_dir(shared.join("conflicts"))
        .unwrap()
        .flatten()
        .any(|e| std::fs::read(e.path()).unwrap() == b"NEW trimmed bytes");
    assert!(kept);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_edit_made_before_the_new_recording_arrives_does_not_put_the_old_one_back() {
    let root = folder("edit-audio-arriving");
    let shared = root.join("shared");
    let (a, b) = (Device::new(&root, "a"), Device::new(&root, "b"));
    let bundle = replaced_recording_still_arriving(&root, &a, &b);
    b.sync(&shared); // A's title comes in; its recording isn't here yet.
    assert_eq!(b.titles(), ["Planning (A)"]);
    b.set_title("m1", "Planning (B)");
    let r = b.sync(&shared);
    assert_eq!((r.exported, r.conflicts), (1, 0), "{r:?}");
    std::fs::write(bundle.join("audio.webm"), b"NEW trimmed bytes").unwrap();
    a.sync(&shared);
    b.sync(&shared);
    assert_eq!(
        (recording(&a), recording(&b)),
        (b"NEW trimmed bytes".to_vec(), b"NEW trimmed bytes".to_vec())
    );
    assert_eq!(
        (a.titles(), b.titles()),
        (vec!["Planning (B)".to_string()], vec!["Planning (B)".to_string()])
    );
    assert!(quiet(&a.sync(&shared)) && quiet(&b.sync(&shared)));
    std::fs::remove_dir_all(root).unwrap();
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap().flatten() {
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn kept_conflicts(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder.join("conflicts")) else {
        return Vec::new();
    };
    entries.flatten().map(|e| e.path()).collect()
}

#[test]
fn an_edit_a_sync_tool_set_aside_as_a_conflict_copy_is_kept_and_counted() {
    for copy_name in [
        "meeting.sync-conflict-20261120-101500-ABCDEFG.json",
        "meeting (conflicted copy 2026-11-20 101500).json",
        "meeting-DESKTOP-7Q2.json",
    ] {
        let root = folder("tool-conflict");
        let (fa, fb) = (root.join("shared"), root.join("shared-b"));
        let (a, b) = (Device::new(&root, "a"), Device::new(&root, "b"));
        a.add("m1", "Meeting", Some(b"OggS recording"));
        a.sync(&fa);
        copy_tree(&fa, &fb);
        b.sync(&fb);
        a.set_title("m1", "Budget review (named on A)");
        a.sync(&fa);
        b.conn
            .execute("UPDATE meetings SET summary='Written on B'", [])
            .unwrap();
        b.sync(&fb);

        // The sync tool on A: B's file wins, A's is set aside beside it, and so
        // is a recording it made the same way.
        let bundle = fa.join("meetings/m1");
        std::fs::rename(bundle.join("meeting.json"), bundle.join(copy_name)).unwrap();
        std::fs::copy(fb.join("meetings/m1/meeting.json"), bundle.join("meeting.json")).unwrap();
        let other = bundle.join("audio.sync-conflict-20261120-101500-ABCDEFG.webm");
        std::fs::write(&other, b"OggS another take").unwrap();

        let r = a.sync(&fa);
        assert_eq!((r.conflicts, &r.problems), (1, &Vec::new()), "{copy_name}");
        assert!(!bundle.join(copy_name).exists() && !other.exists());
        let kept = kept_conflicts(&fa);
        assert!(
            kept.iter().any(|p| std::fs::read_to_string(p)
                .unwrap_or_default()
                .contains("Budget review (named on A)")),
            "{kept:?}"
        );
        assert!(
            kept.iter().any(|p| std::fs::read(p).unwrap() == b"OggS another take"),
            "{kept:?}"
        );
        assert_eq!(a.titles(), ["Meeting"]);
        // Counted once; nothing more happens on later passes.
        assert_eq!(a.sync(&fa).conflicts, 0);
        assert_eq!(kept_conflicts(&fa).len(), 2);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[test]
fn a_conflict_copy_waits_for_its_meeting_and_one_of_a_deleted_meeting_is_kept() {
    let root = folder("tool-conflict-deleted");
    let shared = root.join("shared");
    let a = Device::new(&root, "a");
    a.add("m1", "Meeting", None);
    a.sync(&shared);
    let bundle = shared.join("meetings/m1");
    let copy = bundle.join("meeting.sync-conflict-20261120-101500-ABCDEFG.json");
    // Mid-sync: the meeting file is gone for a moment. Nothing is touched.
    std::fs::rename(bundle.join("meeting.json"), &copy).unwrap();
    let r = a.sync(&shared);
    assert!(quiet(&r) && copy.is_file(), "{r:?}");
    // Deleted elsewhere: the other computer's edit is still kept.
    let tombstone = Tombstone {
        schema_version: SCHEMA_VERSION,
        session_id: "m1".into(),
        deleted_at: "2026-11-20T10:15:00Z".into(),
        device: "b".into(),
    };
    std::fs::write(bundle.join("deleted.json"), serde_json::to_vec(&tombstone).unwrap()).unwrap();
    let r = a.sync(&shared);
    assert_eq!((r.conflicts, r.removed), (1, 1));
    assert_eq!(kept_conflicts(&shared).len(), 1);
    assert!(!copy.exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_dictation_edit_set_aside_as_a_conflict_copy_is_kept_and_counted() {
    let root = folder("tool-conflict-dictation");
    let (fa, fb) = (root.join("shared"), root.join("shared-b"));
    let (a, b) = (Device::new(&root, "a"), Device::new(&root, "b"));
    add_dictation(&a, "Draft");
    a.sync(&fa);
    copy_tree(&fa, &fb);
    b.sync(&fb);
    set_dictation(&a, "Draft", "Draft (A)");
    a.sync(&fa);
    set_dictation(&b, "Draft", "Draft (B)");
    b.sync(&fb);

    let id = sync_id_of(&a, "Draft (A)");
    let file = |folder: &Path, mark: &str| folder.join("dictations").join(format!("{id}{mark}.json"));
    let copy = file(&fa, " (Sam's conflicted copy 2026-11-20)");
    std::fs::rename(file(&fa, ""), &copy).unwrap();
    std::fs::copy(file(&fb, ""), file(&fa, "")).unwrap();

    let r = a.sync(&fa);
    assert_eq!((r.conflicts, r.dictations_received), (1, 1));
    assert!(!copy.exists());
    let kept = kept_conflicts(&fa);
    assert_eq!(kept.len(), 1);
    assert!(std::fs::read_to_string(&kept[0]).unwrap().contains("Draft (A)"));
    assert!(quiet(&a.sync(&fa)));
    std::fs::remove_dir_all(root).unwrap();
}

fn dictation_file(folder: &Path, suffix: &str) -> Option<PathBuf> {
    std::fs::read_dir(folder.join("dictations"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            name.ends_with(suffix) && (suffix != ".json" || !name.ends_with(".deleted.json"))
        })
}

#[test]
fn a_deleted_dictation_stays_deleted_when_its_file_goes_before_the_marker_arrives() {
    let root = folder("dictation-order");
    let (fa, fb) = (root.join("shared"), root.join("shared-b"));
    let (a, b) = (Device::new(&root, "a"), Device::new(&root, "b"));
    let id = add_dictation(&a, "Private note");
    a.sync(&fa);
    copy_tree(&fa, &fb);
    b.sync(&fb);
    a.conn.execute("DELETE FROM transcriptions WHERE id=?1", [id]).unwrap();
    a.sync(&fa);
    let marker = dictation_file(&fa, ".deleted.json").unwrap();

    // On B the removal has arrived, the marker hasn't yet.
    std::fs::remove_file(dictation_file(&fb, ".json").unwrap()).unwrap();
    assert!(quiet(&b.sync(&fb)));
    assert!(
        dictation_file(&fb, ".json").is_none(),
        "the removed entry was written back"
    );
    std::fs::copy(&marker, fb.join("dictations").join(marker.file_name().unwrap())).unwrap();
    assert_eq!(b.sync(&fb).dictations_removed, 1);
    assert!(dictations(&b).is_empty());
    assert!(dictation_file(&fb, ".json").is_none());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_dictation_file_lost_without_a_marker_is_written_back_after_a_wait() {
    let root = folder("dictation-lost");
    let shared = root.join("shared");
    let a = Device::new(&root, "a");
    add_dictation(&a, "Keep me");
    a.sync(&shared);
    std::fs::remove_file(dictation_file(&shared, ".json").unwrap()).unwrap();
    assert!(quiet(&a.sync(&shared)));
    assert!(quiet(&a.sync(&shared)));
    a.conn
        .execute(
            "UPDATE dictation_sync_state SET missing_since = missing_since - 3600",
            [],
        )
        .unwrap();
    assert_eq!(a.sync(&shared).dictations_sent, 1);
    assert!(dictation_file(&shared, ".json").is_some());

    // An edit made here meanwhile doesn't wait.
    std::fs::remove_file(dictation_file(&shared, ".json").unwrap()).unwrap();
    set_dictation(&a, "Keep me", "Keep me, edited");
    assert_eq!(a.sync(&shared).dictations_sent, 1);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn renaming_on_a_transcripts_only_computer_keeps_the_other_computers_word_timing() {
    let root = folder("words-kept");
    let shared = root.join("shared");
    let a = Device::new(&root, "a");
    let mut b = Device::new(&root, "b");
    b.include_audio = false;
    let id = a.add("m1", "Planning", Some(b"OggS recording"));
    let key = crate::meetings::commands::align::audio_key(&a.audio("m1").unwrap()).unwrap();
    a.conn
        .execute(
            "INSERT INTO meeting_word_timings(turn_id,text,start_ms,end_ms,audio_key,language,words)
             SELECT id,text,start_ms,end_ms,?2,'en','[{\"w\":1}]' FROM meeting_turns WHERE meeting_id=?1 AND start_ms=0",
            params![id, key],
        )
        .unwrap();
    a.sync(&shared);
    b.sync(&shared);
    b.set_title("m1", "Planning (renamed on B)");
    b.sync(&shared);
    assert_eq!(a.sync(&shared).updated, 1);
    assert_eq!(a.titles(), ["Planning (renamed on B)"]);
    let timed = |d: &Device| -> i64 {
        d.conn
            .query_row(
                "SELECT count(*) FROM meeting_word_timings w JOIN meeting_turns t ON t.id=w.turn_id
                 WHERE t.text='Hello there.' AND w.words='[{\"w\":1}]'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert_eq!(timed(&a), 1);
    assert!(quiet(&a.sync(&shared)) && quiet(&b.sync(&shared)));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_trim_made_on_another_computer_keeps_an_imported_video_in_step() {
    let root = folder("trim-video");
    let shared = root.join("shared");
    let (a, b) = (Device::new(&root, "a"), Device::new(&root, "b"));
    let id = a.add("m1", "Demo", None);
    // Ten seconds of real audio, old enough to be copied as it is.
    let wav = a.recordings.join("audio").join("m1.wav");
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16_000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(&wav, spec).unwrap();
    (0..160_000).for_each(|i| writer.write_sample(((i % 80) * 200) as i16).unwrap());
    writer.finalize().unwrap();
    let old = |path: &Path| {
        let at = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(at)
            .unwrap();
    };
    old(&wav);
    let video = r#"[{"path":"/videos/demo.mp4","name":"demo.mp4","duration_ms":10000,"offset_ms":0}]"#;
    a.conn
        .execute(
            "UPDATE meetings SET audio_path=?2, duration_ms=10000, recording_sources=?3 WHERE id=?1",
            params![id, wav.to_string_lossy(), video],
        )
        .unwrap();
    a.conn
        .execute(
            "UPDATE meeting_turns SET start_ms=5000, end_ms=6500 WHERE text='Ship Friday.'",
            [],
        )
        .unwrap();
    a.conn.execute("DELETE FROM meeting_bookmarks", []).unwrap();
    a.sync(&shared);
    b.sync(&shared);

    crate::meetings::commands::meeting_trim::trim_in(&b.conn, &b.recordings.join("audio"), b.id("m1"), 3000, 9000)
        .unwrap();
    old(Path::new(&b.audio("m1").unwrap()));
    b.sync(&shared);
    assert_eq!(a.sync(&shared).updated, 1);
    let (start, sources): (i64, String) = a
        .conn
        .query_row(
            "SELECT t.start_ms, m.recording_sources FROM meetings m JOIN meeting_turns t ON t.meeting_id=m.id
             WHERE t.text='Ship Friday.'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let sources: Vec<crate::meetings::recording_import::RecordingSource> = serde_json::from_str(&sources).unwrap();
    assert_eq!((start, sources[0].offset_ms), (2000, -3000));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn how_far_a_meetings_start_moved_is_read_from_the_lines_left_whole() {
    let turn = |text: &str, start_ms: i64, end_ms: i64| TurnDoc {
        speaker_id: "you".into(),
        speaker_name: "You".into(),
        start_ms,
        end_ms,
        channel: 0,
        text: text.into(),
        words: None,
    };
    let root = folder("shift");
    let a = Device::new(&root, "a");
    a.add("m1", "Demo", None);
    let mut before = read_local(&a.conn, None, "dev-a").unwrap()["m1"].doc.clone();
    before.bookmarks.clear();
    before.duration_ms = 10_000;
    before.turns = vec![
        turn("Yes.", 2_000, 5_000),
        turn("Yes.", 6_000, 7_000),
        turn("Done.", 8_000, 8_500),
    ];
    // Start cut by 3 s and end by 1 s: the first line lost its beginning.
    let mut after = before.clone();
    after.duration_ms = 6_000;
    after.turns = vec![
        turn("Yes.", 0, 2_000),
        turn("Yes.", 3_000, 4_000),
        turn("Done.", 5_000, 5_500),
    ];
    let start_shift = super::meetings::start_shift;
    assert_eq!(start_shift(&before, &after), Some(3_000));
    // The other way round, the trimmed start comes back.
    assert_eq!(start_shift(&after, &before), Some(-3_000));
    // A bookmark says so even when the transcript was redone as well.
    let mark = |at_ms| BookmarkDoc {
        id: "mark-1".into(),
        at_ms,
        label: String::new(),
        created_at: "2026-11-17T10:00:00Z".into(),
    };
    let (mut marked, mut redone) = (before.clone(), after.clone());
    marked.bookmarks = vec![mark(9_000)];
    redone.bookmarks = vec![mark(6_000)];
    redone.turns = vec![turn("Something else.", 0, 100)];
    assert_eq!(start_shift(&marked, &redone), Some(3_000));
    // Only the end cut.
    let mut shorter = before.clone();
    shorter.duration_ms = 9_000;
    assert_eq!(start_shift(&before, &shorter), Some(0));
    // A new transcript of the same length, or nothing in common, moves nothing.
    assert_eq!(start_shift(&before, &before), None);
    shorter.turns = vec![turn("Something else.", 0, 100)];
    assert_eq!(start_shift(&before, &shorter), None);
    std::fs::remove_dir_all(root).unwrap();
}
