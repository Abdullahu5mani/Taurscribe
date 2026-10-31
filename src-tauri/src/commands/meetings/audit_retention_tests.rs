use super::*;
fn fixture() -> (Connection, PathBuf, String, String) {
    let root = std::env::temp_dir().join(format!("taurscribe-retention-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(&root).unwrap();
    let kept = root.join("speaker.wav").to_string_lossy().into_owned();
    let candidate = root.join("speaker_cand_1.wav").to_string_lossy().into_owned();
    for path in [
        PathBuf::from(&kept),
        PathBuf::from(&candidate),
        crate::diarization::voice_sample_path(&kept),
    ] {
        std::fs::write(path, b"retained audio").unwrap();
    }
    let conn = crate::test_support::meetings_db();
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
    assert!(crate::diarization::voice_sample_path(&kept).exists());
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
    assert!(crate::diarization::voice_sample_path(&kept).exists());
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
    assert!(crate::diarization::voice_sample_path(&kept).exists());
    assert!(!Path::new(&candidate).exists());
    std::fs::remove_dir_all(root).unwrap();
}
#[test]
fn manual_assignment_previews_use_corrected_audio_ranges() {
    let conn = crate::test_support::meetings_db();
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
        let (samples, rate) = crate::audio_decode::decode_audio_mono_f32(Path::new(&preview)).unwrap();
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
