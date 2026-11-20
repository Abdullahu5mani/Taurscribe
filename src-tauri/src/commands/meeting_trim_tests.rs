use super::*;
use crate::diarization::DiarizedTurn;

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
    crate::commands::library::ensure_bookmark_schema(conn).unwrap();
    crate::commands::align::ensure_schema(conn).unwrap();
    conn.execute(
        "INSERT INTO meetings(id,session_id,title,platform,app_name,url,created_at,duration_ms,transcript_raw,category,audio_path)
         VALUES(1,'m','Standup','In person','','','',?1,'','Planning',?2)",
        params![duration, audio.map(|p| p.to_string_lossy().into_owned())],
    )
    .unwrap();
    crate::commands::meetings::insert_turns(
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
    let conn = crate::test_support::meetings_db();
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
    let _lock = crate::meeting_audio::COMPRESS_TEST_LOCK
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
    let conn = crate::test_support::meetings_db();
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
    let (samples, rate, channels) = crate::audio_decode::decode_audio_interleaved_strict(Path::new(&audio)).unwrap();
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
    let conn = crate::test_support::meetings_db();
    meeting(&conn, Some(Path::new("/nonexistent/meeting.webm")), 60_000);
    let before = turns(&conn);
    let error = trim_in(&conn, Path::new("/nonexistent"), 1, 0, 13_000).unwrap_err();
    assert!(error.to_string().contains("missing"));
    assert_eq!(turns(&conn), before);
}
