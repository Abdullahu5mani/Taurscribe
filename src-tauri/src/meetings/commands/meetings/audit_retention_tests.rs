use super::*;
fn fixture() -> (Connection, PathBuf, String, String) {
    let root = std::env::temp_dir().join(format!("taurscribe-retention-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(&root).unwrap();
    let kept = root.join("speaker.wav").to_string_lossy().into_owned();
    let candidate = root.join("speaker_cand_1.wav").to_string_lossy().into_owned();
    for path in [
        PathBuf::from(&kept),
        PathBuf::from(&candidate),
        crate::meetings::diarization::voice_sample_path(&kept),
    ] {
        std::fs::write(path, b"retained audio").unwrap();
    }
    let conn = crate::app::test_support::meetings_db();
    conn.execute("INSERT INTO meetings(id,session_id,title,platform,app_name,url,created_at,duration_ms,transcript_raw,category) VALUES(1,'audit','Meeting','','','','',12000,'words','General')",[]).unwrap();
    conn.execute("INSERT INTO meeting_turns(meeting_id,speaker_id,speaker_name,start_ms,end_ms,channel,text,snippet_path,candidate_snippets) VALUES(1,'alice','Alice',0,6000,1,'words',?1,?2)",params![kept,serde_json::to_string(&vec![&kept,&candidate]).unwrap()]).unwrap();
    conn.execute(
        "INSERT INTO speaker_vault(id,name,created_at,last_seen) VALUES('alice','Alice','','')",
        [],
    )
    .unwrap();
    (conn, root, kept, candidate)
}
#[test]
fn meeting_deletion_keeps_secondary_enrolled_audio_and_shared_voice_companion() {
    let (conn, root, kept, candidate) = fixture();
    conn.execute(
        "INSERT INTO speaker_voiceprints(person_id,embedding_json,clip_path,created_at) VALUES('alice','[1]',?1,'')",
        [&kept],
    )
    .unwrap();
    delete_meeting_internal(&conn, 1).unwrap();
    assert!(Path::new(&kept).exists());
    assert!(crate::meetings::diarization::voice_sample_path(&kept).exists());
    assert!(!Path::new(&candidate).exists());
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM speaker_voiceprints", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    std::fs::remove_dir_all(root).unwrap();
}
#[test]
fn primary_vault_clip_keeps_its_voice_when_an_unenrolled_candidate_is_deleted() {
    let (conn, root, kept, candidate) = fixture();
    conn.execute("UPDATE speaker_vault SET snippet_path=?1", [&kept])
        .unwrap();
    delete_meeting_internal(&conn, 1).unwrap();
    assert!(crate::meetings::diarization::voice_sample_path(&kept).exists());
    assert!(!Path::new(&candidate).exists());
    std::fs::remove_dir_all(root).unwrap();
}
#[test]
fn continued_meeting_preserves_independently_enrolled_samples() {
    let (conn, root, kept, candidate) = fixture();
    conn.execute(
        "INSERT INTO speaker_voiceprints(person_id,embedding_json,clip_path,created_at) VALUES('alice','[1]',?1,'')",
        [&kept],
    )
    .unwrap();
    replace_meeting_content(&conn, 1, 16000, None, "new words", &[]).unwrap();
    assert!(Path::new(&kept).exists());
    assert!(crate::meetings::diarization::voice_sample_path(&kept).exists());
    assert!(!Path::new(&candidate).exists());
    std::fs::remove_dir_all(root).unwrap();
}
#[test]
fn manual_assignment_previews_use_corrected_audio_ranges() {
    let conn = crate::app::test_support::meetings_db();
    let root = std::env::temp_dir().join(format!("taurscribe-corrected-preview-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(&root).unwrap();
    let audio = root.join("recording.wav");
    let mut writer = hound::WavWriter::create(
        &audio,
        hound::WavSpec {
            channels: 1,
            sample_rate: 16000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )
    .unwrap();
    for i in 0..16000 * 12 {
        writer
            .write_sample(if i < 16000 * 6 { 0.2_f32 } else { -0.2_f32 })
            .unwrap();
    }
    writer.finalize().unwrap();
    conn.execute("INSERT INTO meetings(id,session_id,title,platform,app_name,url,created_at,duration_ms,audio_path,transcript_raw,category) VALUES(1,'preview','Meeting','','','','',12000,?1,'words','General')",[audio.to_string_lossy().as_ref()]).unwrap();
    for start in [0, 6000] {
        conn.execute("INSERT INTO meeting_turns(meeting_id,speaker_id,speaker_name,start_ms,end_ms,channel,text,snippet_path) VALUES(1,'guest','Guest',?1,?2,1,'words','/old/group.wav')",params![start,start+6000]).unwrap();
    }
    assign_meeting_turns_internal(&conn, 1, &[1], None, Some("Alice")).unwrap();
    let alice: String = conn
        .query_row("SELECT speaker_id FROM meeting_turns WHERE id=1", [], |r| r.get(0))
        .unwrap();
    for (speaker, expected) in [(&*alice, 0.2_f32), ("guest", -0.2_f32)] {
        let preview =
            super::super::voice_bank::generate_meeting_sample_in(&conn, 1, speaker, &root.join("voicebank"), &[])
                .unwrap();
        let (samples, rate) = crate::audio::audio_decode::decode_audio_mono_f32(Path::new(&preview)).unwrap();
        assert_eq!(rate, 16000);
        assert_eq!(samples.len(), 16000 * 6);
        assert!(
            samples.iter().all(|x| (*x - expected).abs() < 0.00001),
            "preview contains another speaker's interval"
        );
    }
    conn.execute("UPDATE meeting_turns SET end_ms=start_ms+2000 WHERE meeting_id=1", [])
        .unwrap();
    let short =
        super::super::voice_bank::generate_meeting_sample_in(&conn, 1, &alice, &root.join("voicebank"), &[]).unwrap();
    assert_eq!(
        hound::WavReader::open(short).unwrap().duration(),
        16000 * 2,
        "a short corrected passage is still playable"
    );
    std::fs::remove_dir_all(root).unwrap();
}

/// A recording path stored in the database (a restored backup can put any
/// path there) is only deleted when it is inside a folder Taurscribe owns.
#[test]
fn only_files_inside_the_recordings_folder_count_as_ours() {
    use super::persist::owned_by;
    let base = std::env::temp_dir().join(format!("owned-by-{}", std::process::id()));
    let ours = base.join("meetings");
    let theirs = base.join("documents");
    std::fs::create_dir_all(ours.join("audio")).unwrap();
    std::fs::create_dir_all(&theirs).unwrap();
    let recording = ours.join("audio").join("m.wav");
    let letter = theirs.join("letter.txt");
    std::fs::write(&recording, b"x").unwrap();
    std::fs::write(&letter, b"x").unwrap();
    let roots = [ours.clone()];
    assert!(owned_by(&recording, &roots));
    assert!(!owned_by(&letter, &roots));
    // Climbing out with .. doesn't count.
    assert!(!owned_by(
        &ours
            .join("audio")
            .join("..")
            .join("..")
            .join("documents")
            .join("letter.txt"),
        &roots
    ));
    // Nor does the folder itself, or a file that isn't there.
    assert!(!owned_by(&ours, &roots));
    assert!(!owned_by(&ours.join("gone.wav"), &roots));
    std::fs::remove_dir_all(base).unwrap();
}

/// Writes a 3 s clip and its whole-speech companion, as the diarizer does.
fn clip(dir: &Path, name: &str) -> String {
    let path = dir.join(format!("{name}.wav"));
    std::fs::write(&path, b"clip").unwrap();
    let path = path.to_string_lossy().into_owned();
    std::fs::write(
        crate::meetings::diarization::voice_sample_path(&path),
        b"all of their speech",
    )
    .unwrap();
    path
}

fn scratch() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("taurscribe-clips-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn left(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn spoke(speaker: u32, start_ms: u64, snippet: &str) -> crate::meetings::diarization::DiarizedTurn {
    crate::meetings::diarization::DiarizedTurn {
        speaker_id: format!("speaker_remote_{speaker}"),
        speaker_name: format!("Speaker {speaker}"),
        start_ms,
        end_ms: start_ms + 2000,
        channel: 1,
        text: "words".into(),
        snippet_path: Some(snippet.into()),
        candidate_snippets: vec![snippet.into()],
        current_snippet_idx: 0,
    }
}

fn saved(conn: &Connection, turns: &[crate::meetings::diarization::DiarizedTurn]) -> i64 {
    insert_meeting(
        conn,
        &NewMeeting {
            title: "Sync",
            platform: "meet",
            app_name: "Google Chrome",
            duration_ms: 20_000,
            transcript_raw: "text",
            turns,
            ..Default::default()
        },
    )
    .unwrap()
}

fn turn_ids(conn: &Connection, meeting: i64) -> Vec<i64> {
    conn.prepare("SELECT id FROM meeting_turns WHERE meeting_id=?1 ORDER BY start_ms")
        .unwrap()
        .query_map([meeting], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn deleting_a_meeting_after_a_merge_leaves_no_voice_recordings() {
    let conn = crate::app::test_support::meetings_db();
    let dir = scratch();
    let (one, two) = (clip(&dir, "one"), clip(&dir, "two"));
    let m = saved(&conn, &[spoke(1, 0, &one), spoke(2, 3000, &two)]);
    merge_speakers_internal(&conn, m, "speaker_remote_2", "speaker_remote_1").unwrap();
    assert_eq!(left(&dir).len(), 4, "the merge can still be undone");
    delete_meeting_internal(&conn, m).unwrap();
    assert_eq!(left(&dir), Vec::<String>::new());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_passage_fix_removes_the_previews_it_drops_and_deleting_leaves_nothing() {
    let conn = crate::app::test_support::meetings_db();
    let dir = scratch();
    let (one, two, three) = (clip(&dir, "one"), clip(&dir, "two"), clip(&dir, "three"));
    let m = saved(
        &conn,
        &[
            spoke(1, 0, &one),
            spoke(2, 3000, &two),
            spoke(2, 6000, &two),
            spoke(3, 9000, &three),
        ],
    );
    let ids = turn_ids(&conn, m);
    assign_meeting_turns_internal(&conn, m, &[ids[2]], Some("speaker_remote_1"), None).unwrap();
    assert_eq!(
        left(&dir),
        ["three.wav", "three_voice.wav"],
        "the untouched speaker's stay"
    );
    delete_meeting_internal(&conn, m).unwrap();
    assert_eq!(left(&dir), Vec::<String>::new());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn separating_speakers_again_removes_the_old_clips_but_not_enrolled_ones() {
    let conn = crate::app::test_support::meetings_db();
    let dir = scratch();
    let (old, enrolled) = (clip(&dir, "old"), clip(&dir, "enrolled"));
    let m = saved(&conn, &[spoke(1, 0, &old), spoke(2, 3000, &enrolled)]);
    conn.execute(
        "INSERT INTO speaker_voiceprints(person_id,embedding_json,clip_path,created_at) VALUES('p','[1]',?1,'')",
        [&enrolled],
    )
    .unwrap();
    let revision = turn_revision(&conn, m).unwrap();
    let new = clip(&dir, "new");
    replace_separated_turns(&conn, m, &[spoke(1, 0, &new)], &revision).unwrap();
    assert_eq!(
        left(&dir),
        ["enrolled.wav", "enrolled_voice.wav", "new.wav", "new_voice.wav"]
    );
    delete_meeting_internal(&conn, m).unwrap();
    assert_eq!(left(&dir), ["enrolled.wav", "enrolled_voice.wav"]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn deleting_a_meeting_removes_clips_an_earlier_passage_fix_left_behind() {
    let conn = crate::app::test_support::meetings_db();
    let dir = scratch();
    // Left by a version that dropped a clip's last mention without removing it.
    clip(&dir, "snippet_1760000000001_speaker_remote_2");
    let kept = clip(&dir, "snippet_1760000000001_speaker_remote_1");
    let other = clip(&dir, "snippet_1760000000002_speaker_remote_1");
    let m = saved(&conn, &[spoke(1, 0, &kept)]);
    saved(&conn, &[spoke(1, 0, &other)]);
    delete_meeting_internal(&conn, m).unwrap();
    assert_eq!(
        left(&dir),
        [
            "snippet_1760000000002_speaker_remote_1.wav",
            "snippet_1760000000002_speaker_remote_1_voice.wav"
        ]
    );
    std::fs::remove_dir_all(dir).unwrap();
}

fn recording(path: &Path) {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 8000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec).unwrap();
    for i in 0..80_000i32 {
        writer.write_sample((i % 100) as i16).unwrap();
    }
    writer.finalize().unwrap();
}

fn files_under(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        if entry.path().is_dir() {
            found.extend(files_under(&entry.path()));
        } else {
            found.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    found
}

#[test]
fn deleting_a_trimmed_meeting_removes_the_untrimmed_recordings() {
    let conn = crate::app::test_support::app_db();
    let audio_dir = scratch().join("audio");
    std::fs::create_dir_all(&audio_dir).unwrap();
    let audio = audio_dir.join("meeting_1.wav");
    recording(&audio);
    let other = audio_dir.join("meeting_2.wav");
    recording(&other);
    let m = saved(&conn, &[spoke(1, 4000, "/nowhere/clip.wav")]);
    let n = saved(&conn, &[spoke(1, 4000, "/nowhere/other.wav")]);
    for (id, path) in [(m, &audio), (n, &other)] {
        conn.execute(
            "UPDATE meetings SET audio_path=?1, duration_ms=10000 WHERE id=?2",
            params![path.to_string_lossy(), id],
        )
        .unwrap();
    }
    // Trimmed twice: two earlier recordings are set aside.
    crate::meetings::commands::meeting_trim::trim_in(&conn, &audio_dir, m, 1000, 9000).unwrap();
    crate::meetings::commands::meeting_trim::trim_in(&conn, &audio_dir, m, 1000, 7000).unwrap();
    let kept = crate::meetings::commands::meeting_trim::trim_in(&conn, &audio_dir, n, 3000, 9000)
        .unwrap()
        .original_kept
        .unwrap();
    assert_eq!(files_under(&audio_dir).len(), 5);
    delete_meeting_internal(&conn, m).unwrap();
    assert!(Path::new(&kept).is_file(), "another meeting's original stays");
    assert_eq!(files_under(&audio_dir).len(), 2, "{:?}", files_under(&audio_dir));
    std::fs::remove_dir_all(audio_dir.parent().unwrap()).unwrap();
}

/// A restored or synced database can name any file on this computer.
#[test]
fn deleting_a_meeting_leaves_files_outside_taurscribes_folders() {
    let conn = crate::app::test_support::meetings_db();
    let root = scratch();
    let ours = root.join("recordings");
    std::fs::create_dir_all(&ours).unwrap();
    let theirs = root.join("holiday.wav");
    std::fs::write(&theirs, b"their own file").unwrap();
    let snippet = clip(&root, "their_clip");
    let m = saved(&conn, &[spoke(1, 0, &snippet)]);
    conn.execute(
        "UPDATE meetings SET audio_path=?1 WHERE id=?2",
        params![theirs.to_string_lossy(), m],
    )
    .unwrap();
    super::persist::TEST_ROOT.with(|r| *r.borrow_mut() = Some(ours));
    delete_meeting_internal(&conn, m).unwrap();
    super::persist::TEST_ROOT.with(|r| *r.borrow_mut() = None);
    assert_eq!(
        left(&root),
        ["holiday.wav", "recordings", "their_clip.wav", "their_clip_voice.wav"]
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn trimming_removes_the_voice_samples_of_someone_only_heard_in_the_cut() {
    let conn = crate::app::test_support::app_db();
    let root = scratch();
    let (audio_dir, clips) = (root.join("audio"), root.join("clips"));
    std::fs::create_dir_all(&audio_dir).unwrap();
    std::fs::create_dir_all(&clips).unwrap();
    let audio = audio_dir.join("meeting_1.wav");
    recording(&audio);
    let (kept, cut) = (clip(&clips, "kept"), clip(&clips, "cut"));
    let m = saved(&conn, &[spoke(1, 1000, &kept), spoke(2, 8000, &cut)]);
    conn.execute(
        "UPDATE meetings SET audio_path=?1, duration_ms=10000 WHERE id=?2",
        params![audio.to_string_lossy(), m],
    )
    .unwrap();
    crate::meetings::commands::meeting_trim::trim_in(&conn, &audio_dir, m, 0, 6000).unwrap();
    assert_eq!(left(&clips), ["kept.wav", "kept_voice.wav"]);
    std::fs::remove_dir_all(root).unwrap();
}
