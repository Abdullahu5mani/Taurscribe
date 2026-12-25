use super::*;
#[test]
fn duplicates_require_audio_or_substantial_matching_text_and_do_not_mutate_history() {
    let conn = crate::app::test_support::meetings_db();
    let dir = std::env::temp_dir().join(format!(
        "taurscribe-dupe-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let a = dir.join("a.wav");
    let b = dir.join("b.wav");
    std::fs::write(&a, b"identical fixture recording").unwrap();
    std::fs::write(&b, b"identical fixture recording").unwrap();
    let long = "substantial meeting text with specific agenda items and decisions rather than a common hello repeated";
    for (id, path, text, duration) in [
        (1, Some(a), "hello", 5000),
        (2, Some(b), "different text", 5000),
        (3, None, long, 20000),
        (4, None, long, 20100),
        (5, None, long, 40000),
        (6, None, "hello", 5000),
    ] {
        conn.execute("INSERT INTO meetings(id,session_id,title,platform,app_name,url,created_at,duration_ms,audio_path,transcript_raw,category) VALUES (?1,?2,'same title','test','test','','now',?3,?4,?5,'')",
            params![id,format!("fixture-{id}"),duration,path.map(|p|p.to_string_lossy().into_owned()),text]).unwrap();
    }
    let report = duplicate_meetings_in(&conn).unwrap();
    assert_eq!(report.checked_meetings, 6);
    assert_eq!(report.unavailable_audio, 4);
    assert_eq!(report.groups.len(), 2);
    assert!(report
        .groups
        .iter()
        .any(|g| g.kind == "identical_recording" && g.meeting_ids == vec![1, 2]));
    assert!(report
        .groups
        .iter()
        .any(|g| g.kind == "matching_transcript" && g.meeting_ids == vec![3, 4]));
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM meetings", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        6
    );
    std::fs::remove_dir_all(dir).unwrap();
}
