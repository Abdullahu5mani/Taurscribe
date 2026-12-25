use super::*;
use crate::meetings::diarization::DiarizedTurn;

fn turn(name: &str, start: u64, end: u64, text: &str) -> DiarizedTurn {
    DiarizedTurn {
        speaker_id: name.to_lowercase(),
        speaker_name: name.into(),
        start_ms: start,
        end_ms: end,
        channel: 1,
        text: text.into(),
        snippet_path: None,
        candidate_snippets: vec![],
        current_snippet_idx: 0,
    }
}

fn meeting(conn: &Connection, audio: Option<&Path>, duration: i64) {
    crate::library::commands::library::ensure_bookmark_schema(conn).unwrap();
    crate::meetings::commands::align::ensure_schema(conn).unwrap();
    conn.execute(
        "INSERT INTO meetings(id,session_id,title,platform,app_name,url,created_at,duration_ms,transcript_raw,category,audio_path)
         VALUES(1,'m','Standup','In person','','','',?1,'','Planning',?2)",
        params![duration, audio.map(|p| p.to_string_lossy().into_owned())],
    )
    .unwrap();
    crate::meetings::commands::meetings::insert_turns(
        conn,
        1,
        &[
            turn("Dana", 0, 4_000, "Before we start."),
            turn("Ravi", 5_000, 9_000, "The budget is fine."),
            turn("Dana", 9_500, 12_500, "Okay, that's it."),
            turn("Dana", 20_000, 50_000, "(room noise after everyone left)"),
        ],
    )
    .unwrap();
}

/// The video is the original file: after three seconds were cut from the
/// start, the meeting's first second is the video's fourth.
#[test]
fn an_imported_video_stays_in_step_after_a_trim() {
    let conn = crate::app::test_support::meetings_db();
    meeting(&conn, None, 60_000);
    let source = |offset_ms: i64| serde_json::json!({"path": "/a.mp4", "name": "a.mp4", "duration_ms": 20_000, "offset_ms": offset_ms, "recorded_start": "2026-12-01T10:00:00Z"});
    let stored = serde_json::json!([source(0), source(20_000)]).to_string();
    conn.execute("UPDATE meetings SET recording_sources=?1 WHERE id=1", [stored])
        .unwrap();
    let offsets = || {
        let json: String = conn
            .query_row("SELECT recording_sources FROM meetings WHERE id=1", [], |r| r.get(0))
            .unwrap();
        let sources: Vec<RecordingSource> = serde_json::from_str(&json).unwrap();
        assert_eq!(sources[0].recorded_start.as_deref(), Some("2026-12-01T10:00:00Z"));
        sources.iter().map(|s| s.offset_ms).collect::<Vec<_>>()
    };
    trim_rows(&conn, 1, 3_000, 40_000).unwrap();
    assert_eq!(offsets(), [-3_000, 17_000]);
    // Trimmed again, from its new start.
    trim_rows(&conn, 1, 1_000, 30_000).unwrap();
    assert_eq!(offsets(), [-4_000, 16_000]);
}

fn turns(conn: &Connection) -> Vec<(String, i64, i64)> {
    let mut stmt = conn
        .prepare("SELECT text,start_ms,end_ms FROM meeting_turns WHERE meeting_id=1 ORDER BY start_ms")
        .unwrap();
    stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn the_kept_stretch_must_be_a_real_part_of_the_meeting() {
    assert_eq!(keep_range(2_000, 10_000, 60_000).unwrap(), (2_000, 10_000));
    assert_eq!(
        keep_range(-5, 90_000, 60_000).unwrap_err().to_string(),
        "Nothing to trim: that's the whole meeting"
    );
    assert_eq!(
        keep_range(0, 70_000, 60_000).unwrap_err().to_string(),
        "Nothing to trim: that's the whole meeting"
    );
    assert!(keep_range(5_000, 5_500, 60_000)
        .unwrap_err()
        .to_string()
        .contains("at least a second"));
    assert_eq!(keep_range(0, 13_000, 60_000).unwrap(), (0, 13_000));
}

#[test]
fn trimming_moves_turns_bookmarks_and_action_items_to_the_kept_stretch() {
    let conn = crate::app::test_support::meetings_db();
    meeting(&conn, None, 60_000);
    conn.execute(
        "INSERT INTO meeting_bookmarks(id,meeting_id,at_ms,label,created_at) VALUES('a',1,6000,'Budget',''),('b',1,40000,'Late','')",
        [],
    )
    .unwrap();
    let ravi: i64 = conn
        .query_row("SELECT id FROM meeting_turns WHERE text LIKE 'The budget%'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let noise: i64 = conn
        .query_row("SELECT id FROM meeting_turns WHERE text LIKE '(room%'", [], |r| {
            r.get(0)
        })
        .unwrap();
    let actions = serde_json::json!([
        {"id":"1","task":"Check the budget","assignee":"Ravi","status":"todo",
         "evidence":{"model":"m","turn_id":ravi,"start_ms":5000,"quote":"budget","deadline":null,"kind":"committed","needs_review":false}},
        {"id":"2","task":"Lock up","assignee":"Dana","status":"todo",
         "evidence":{"model":"m","turn_id":noise,"start_ms":20000,"quote":"room","deadline":null,"kind":"committed","needs_review":false}}
    ]);
    conn.execute("UPDATE meetings SET action_items=?1 WHERE id=1", [actions.to_string()])
        .unwrap();

    // Keep 0:03 to 0:13: the opening line is mostly cut, the room noise all of it.
    let removed = trim_rows(&conn, 1, 3_000, 13_000).unwrap();
    assert_eq!(removed, 2);
    assert_eq!(
        turns(&conn),
        vec![
            ("The budget is fine.".into(), 2_000, 6_000),
            ("Okay, that's it.".into(), 6_500, 9_500)
        ]
    );
    let (duration, raw, speakers): (i64, String, i64) = conn
        .query_row(
            "SELECT duration_ms,transcript_raw,speaker_count FROM meetings WHERE id=1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        (duration, raw.as_str(), speakers),
        (10_000, "The budget is fine. Okay, that's it.", 2)
    );
    let marks: Vec<(String, i64)> = {
        let mut stmt = conn
            .prepare("SELECT id,at_ms FROM meeting_bookmarks ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(marks, vec![("a".into(), 3_000)]);
    let items: Vec<ActionItem> = serde_json::from_str(
        &conn
            .query_row("SELECT action_items FROM meetings WHERE id=1", [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap(),
    )
    .unwrap();
    let e1 = items[0].evidence.as_ref().unwrap();
    let e2 = items[1].evidence.as_ref().unwrap();
    assert_eq!((e1.start_ms, e1.needs_review), (2_000, false));
    // Its passage was trimmed away: the task stays, flagged for review.
    assert!(e2.needs_review);
    assert_eq!(items.len(), 2);
}

#[test]
fn a_trimmed_recording_is_shorter_and_the_original_is_kept_aside() {
    let _lock = crate::meetings::meeting_audio::COMPRESS_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("taurscribe-trim-{:016x}", rand::random::<u64>()));
    let audio_dir = dir.join("audio");
    std::fs::create_dir_all(&audio_dir).unwrap();
    let original = audio_dir.join("meeting.wav");
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16_000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(&original, spec).unwrap();
    for i in 0..16_000 * 60 {
        w.write_sample(((i as f32 * 0.05).sin() * 8_000.0) as i16).unwrap();
    }
    w.finalize().unwrap();
    let conn = crate::app::test_support::meetings_db();
    meeting(&conn, Some(&original), 60_000);

    let report = trim_in(&conn, &audio_dir, 1, 0, 13_000).unwrap();
    assert_eq!(
        (report.duration_ms, report.removed_ms, report.removed_turns),
        (13_000, 47_000, 1)
    );
    let kept = report.original_kept.expect("original kept");
    assert!(Path::new(&kept).is_file() && !original.exists());
    let audio: String = conn
        .query_row("SELECT audio_path FROM meetings WHERE id=1", [], |r| r.get(0))
        .unwrap();
    let (samples, rate, channels) =
        crate::audio::audio_decode::decode_audio_interleaved_strict(Path::new(&audio)).unwrap();
    let seconds = samples.len() as f64 / channels as f64 / rate as f64;
    assert!((seconds - 13.0).abs() < 0.2, "trimmed recording is {seconds:.2} s");

    // Trimming the whole meeting is refused and changes nothing.
    assert!(trim_in(&conn, &audio_dir, 1, 0, 13_000).is_err());
    assert_eq!(
        conn.query_row("SELECT audio_path FROM meetings WHERE id=1", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        audio
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_meeting_without_its_recording_is_left_alone() {
    let conn = crate::app::test_support::meetings_db();
    meeting(&conn, Some(Path::new("/nonexistent/meeting.webm")), 60_000);
    let before = turns(&conn);
    let error = trim_in(&conn, Path::new("/nonexistent"), 1, 0, 13_000).unwrap_err();
    assert!(error.to_string().contains("missing"));
    assert_eq!(turns(&conn), before);
}

#[test]
fn a_long_meeting_is_trimmed_in_a_format_that_fits() {
    let samples = |hours: u64| hours * 3600 * 48_000 * 2;
    assert_eq!(trim_spec(2, 48_000, samples(1)).unwrap().bits_per_sample, 32);
    // 4 hours of stereo is more than a 32-bit WAV can count.
    let long = trim_spec(2, 48_000, samples(4)).unwrap();
    assert_eq!(
        (long.bits_per_sample, long.sample_format),
        (16, hound::SampleFormat::Int)
    );
    crate::audio::mic_stream::ensure_wav_fits(&long, samples(4), "").unwrap();
    assert!(trim_spec(2, 48_000, samples(8))
        .unwrap_err()
        .contains("part you're keeping"));
}

/// The speech level the user hears: the 95th percentile of the 20 ms RMS of the
/// channels' average over the first `seconds`, and the median (the background).
fn levels(path: &Path, seconds: usize) -> (f32, f32) {
    let (samples, rate, channels) = crate::audio::audio_decode::decode_audio_interleaved_strict(path).unwrap();
    let mono: Vec<f32> = samples
        .chunks(channels as usize)
        .take(rate as usize * seconds)
        .map(|f| f.iter().sum::<f32>() / f.len() as f32)
        .collect();
    let mut frames: Vec<f32> = mono
        .chunks(rate as usize / 50)
        .map(|w| (w.iter().map(|s| s * s).sum::<f32>() / w.len() as f32).sqrt())
        .collect();
    frames.sort_by(|a, b| a.total_cmp(b));
    (frames[(frames.len() - 1) * 95 / 100], frames[frames.len() / 2])
}

fn db(after: f32, before: f32) -> f32 {
    20.0 * (after / before).log10()
}

/// A two-track call capture, you on the left and the caller on the right.
fn call_capture(path: &Path, frames: usize, sample: impl FnMut(usize) -> (f32, f32)) {
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 48_000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(path, spec).unwrap();
    for (you, caller) in (0..frames).map(sample) {
        for v in [you, caller] {
            w.write_sample((v.clamp(-1.0, 1.0) * i16::MAX as f32) as i16).unwrap();
        }
    }
    w.finalize().unwrap();
}

/// Trims `audio` to its first `keep_ms` and returns the new recording.
fn trim_to(dir: &Path, audio: &Path, duration_ms: i64, keep_ms: i64) -> PathBuf {
    let conn = crate::app::test_support::meetings_db();
    meeting(&conn, Some(audio), duration_ms);
    trim_in(&conn, dir, 1, 0, keep_ms).unwrap();
    conn.query_row("SELECT audio_path FROM meetings WHERE id=1", [], |r| {
        r.get::<_, String>(0)
    })
    .unwrap()
    .into()
}

#[test]
fn trimming_a_meeting_does_not_change_how_loud_it_is() {
    let _lock = crate::meetings::meeting_audio::COMPRESS_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("taurscribe-trim-level-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    let jfk = Path::new(env!("CARGO_MANIFEST_DIR")).join("../taurscribe-runtime/samples/jfk.wav");
    let (jfk, rate) = crate::audio::audio_decode::decode_audio_mono_f32(&jfk).unwrap();
    let jfk = crate::audio::audio_preprocess::resample_mono_ratio(&jfk, rate, 48_000).unwrap();
    let wav = dir.join("meeting_call.wav");
    // You talk for the first half, the caller for the second.
    let half = jfk.len() / 2;
    call_capture(
        &wav,
        jfk.len(),
        |i| {
            if i < half {
                (jfk[i], 0.0)
            } else {
                (0.0, jfk[i])
            }
        },
    );
    // What the app does after processing a meeting.
    let playback = crate::meetings::meeting_audio::keep_playback_copy(&wav);
    assert_eq!(playback.extension().unwrap(), "webm");
    let before = levels(&playback, 9);
    let trimmed = trim_to(&dir, &playback, 11_000, 10_000);
    let once = levels(&trimmed, 9);
    assert!(db(once.0, before.0).abs() < 1.0, "{:+.1} dB", db(once.0, before.0));
    // And again: nothing builds up.
    let again = trim_to(&dir, &trimmed, 10_000, 9_000);
    let twice = levels(&again, 9);
    assert!(db(twice.0, before.0).abs() < 1.0, "{:+.1} dB", db(twice.0, before.0));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn trimming_a_meeting_does_not_raise_its_background_noise() {
    let _lock = crate::meetings::meeting_audio::COMPRESS_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("taurscribe-trim-noise-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    let wav = dir.join("meeting_noisy.wav");
    // A microphone with room noise at -60 dBFS and two seconds of a quiet
    // tone standing in for speech; nobody on the call side.
    let mut seed = 1u32;
    call_capture(&wav, 48_000 * 12, |i| {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        let noise = ((seed >> 16) as f32 / 32_768.0 - 1.0) * 0.001_73;
        let speech = if i < 48_000 * 2 {
            (std::f32::consts::TAU * 300.0 * i as f32 / 48_000.0).sin() * 0.014
        } else {
            0.0
        };
        (noise + speech, 0.0)
    });
    let playback = crate::meetings::meeting_audio::keep_playback_copy(&wav);
    let before = levels(&playback, 11).1;
    let trimmed = trim_to(&dir, &playback, 12_000, 11_000);
    let after = levels(&trimmed, 11).1;
    let _ = std::fs::remove_dir_all(&dir);
    let dbfs = |v: f32| 20.0 * v.log10();
    assert!(
        dbfs(after) <= dbfs(before) + 2.0 && dbfs(after) <= -49.0,
        "noise went from {:.1} to {:.1} dBFS",
        dbfs(before),
        dbfs(after)
    );
}

/// A meeting whose playback copy could not be made still has its two-track
/// capture: trimming it is the first time it is mixed, so it is levelled.
#[test]
fn trimming_an_unprocessed_capture_still_levels_it() {
    let _lock = crate::meetings::meeting_audio::COMPRESS_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("taurscribe-trim-raw-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    let wav = dir.join("meeting_raw.wav");
    // A quiet caller (-40 dBFS peaks) in half-second bursts.
    call_capture(&wav, 48_000 * 4, |i| {
        let tone = (std::f32::consts::TAU * 300.0 * i as f32 / 48_000.0).sin();
        (0.0, if (i / 24_000) % 2 == 0 { 0.01 * tone } else { 0.0 })
    });
    let trimmed = trim_to(&dir, &wav, 4_000, 3_000);
    assert_eq!(trimmed.extension().unwrap(), "webm");
    let speech = levels(&trimmed, 3).0;
    let _ = std::fs::remove_dir_all(&dir);
    assert!((0.05..0.12).contains(&speech), "{speech}");
}
