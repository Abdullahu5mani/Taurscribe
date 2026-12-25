use super::*;
struct TempDir(std::path::PathBuf);
impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("ts_voice_sample_{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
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
#[test]
fn generate_confirm_and_regenerate_use_real_audio_and_keep_distinct_samples() {
    let conn = crate::app::test_support::meetings_db();
    conn.execute(
        "INSERT INTO speaker_vault(id,name,created_at,last_seen,embedding_json) VALUES('p','Dana','','','[1.0,0.0]')",
        [],
    )
    .unwrap();
    ensure_voice_bank_schema(&conn).unwrap();
    let root = TempDir::new();
    let clip = root.path().join("preview.wav");
    let voice = crate::meetings::diarization::voice_sample_path(&clip.to_string_lossy());
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(&voice, spec).unwrap();
    for n in 0..16000 * 30 {
        let amp = if n < 16000 * 15 { 0.3 } else { 0.5 };
        writer.write_sample(amp * (n as f32 * 0.04).sin()).unwrap();
    }
    writer.finalize().unwrap();
    conn.execute("INSERT INTO meetings(id,session_id,title,platform,app_name,url,created_at,duration_ms,transcript_raw,category) VALUES(1,'m','Meeting','meet','','','',30000,'','General')",[]).unwrap();
    conn.execute("INSERT INTO meeting_turns(meeting_id,speaker_id,speaker_name,start_ms,end_ms,channel,text,snippet_path) VALUES(1,'p','Dana',0,30000,1,'Speech',?1)",params![clip.to_string_lossy()]).unwrap();
    let dir = root.path().join("bank");
    let first = generate_vault_sample_in(&conn, "p", &dir).unwrap();
    let count = |c: &Connection| {
        c.query_row(
            "SELECT COUNT(*) FROM speaker_voiceprints WHERE person_id='p'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
    };
    assert_eq!(count(&conn), 1, "preview does not enroll");
    add_vault_sample_in(&conn, "p", &first, &dir, &mut |_| Ok(vec![0.8, 0.2])).unwrap();
    assert_eq!(count(&conn), 2);
    add_vault_sample_in(&conn, "p", &first, &dir, &mut |_| Ok(vec![0.8, 0.2])).unwrap();
    assert_eq!(count(&conn), 2, "same clip never adds twice");
    let second = generate_vault_sample_in(&conn, "p", &dir).unwrap();
    assert_ne!(first, second);
    add_vault_sample_in(&conn, "p", &second, &dir, &mut |_| Ok(vec![0.9, 0.1])).unwrap();
    assert_eq!(count(&conn), 3);
    assert!(generate_vault_sample_in(&conn, "p", &dir)
        .unwrap_err()
        .contains("No new retained speech"));
    let stored: i64 = conn
        .query_row("SELECT sample_count FROM speaker_vault WHERE id='p'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(stored, 3);
    assert!(generate_vault_sample_in(&conn, "missing", &dir).is_err());
}
#[test]
fn silence_and_short_clips_do_not_add_a_voiceprint() {
    let conn = crate::app::test_support::meetings_db();
    conn.execute(
        "INSERT INTO speaker_vault(id,name,created_at,last_seen) VALUES('p','Dana','','')",
        [],
    )
    .unwrap();
    let root = TempDir::new();
    let path = root.path().join("silence.wav");
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut w = hound::WavWriter::create(&path, spec).unwrap();
    for _ in 0..16000 * 10 {
        w.write_sample(0.0f32).unwrap();
    }
    w.finalize().unwrap();
    let err = add_vault_sample_in(&conn, "p", &path.to_string_lossy(), root.path(), &mut |_| {
        panic!("silence must not reach embedding model")
    })
    .unwrap_err();
    assert!(err.contains("5 seconds"));
    assert_eq!(list_voiceprints_in(&conn, "p").unwrap().len(), 0);
}
