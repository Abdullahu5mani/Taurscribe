use super::*;
fn fixture() -> Connection {
    let conn = crate::app::test_support::meetings_db();
    for meeting in [1, 2] {
        conn.execute("INSERT INTO meetings (id,session_id,title,platform,app_name,url,created_at,duration_ms,transcript_raw,category,speaker_count) VALUES (?1,'s'||?1,'Title','','','','',10000,'Original','General',1)", [meeting]).unwrap();
        for start in [0, 5000] {
            conn.execute("INSERT INTO meeting_turns (meeting_id,speaker_id,speaker_name,start_ms,end_ms,channel,text) VALUES (?1,'speaker_1','Speaker 1',?2,?3,1,'Original words')", params![meeting,start,start+4000]).unwrap();
        }
    }
    conn
}
#[test]
fn manual_passage_assignments_split_and_reuse_people_without_changing_other_meetings() {
    let conn = fixture();
    assign_meeting_turns_internal(&conn, 1, &[1], None, Some("Alice")).unwrap();
    let alice: String = conn
        .query_row("SELECT speaker_id FROM meeting_turns WHERE id=1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        conn.query_row("SELECT speaker_count FROM meetings WHERE id=1", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        2
    );
    assert_eq!(
        conn.query_row("SELECT speaker_name FROM meeting_turns WHERE id=2", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "Speaker 1"
    );
    assign_meeting_turns_internal(&conn, 1, &[2], Some(&alice), None).unwrap();
    assert_eq!(
        conn.query_row("SELECT speaker_count FROM meetings WHERE id=1", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        conn.query_row("SELECT speaker_name FROM meeting_turns WHERE id=3", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "Speaker 1"
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM speaker_vault", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
}
#[test]
fn stale_or_foreign_turns_roll_back_the_whole_assignment() {
    let conn = fixture();
    assert!(assign_meeting_turns_internal(&conn, 1, &[1, 3], None, Some("Alice")).is_err());
    assert_eq!(
        conn.query_row("SELECT speaker_name FROM meeting_turns WHERE id=1", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "Speaker 1"
    );
    assert!(assign_meeting_turns_internal(&conn, 1, &[1], Some("missing"), None).is_err());
    assert!(assign_meeting_turns_internal(&conn, 1, &[], None, Some("Alice")).is_err());
    assert!(assign_meeting_turns_internal(&conn, 1, &[1], None, Some(" ")).is_err());
}
#[test]
fn transcription_model_is_saved_without_guessing_for_old_meetings() {
    let conn = fixture();
    assert_eq!(
        conn.query_row("SELECT transcription_model FROM meetings WHERE id=1", [], |r| r
            .get::<_, Option<String>>(0))
            .unwrap(),
        None
    );
    save_transcription_model(&conn, 1, Some("granite-speech-5-nc")).unwrap();
    assert_eq!(
        conn.query_row("SELECT transcription_model FROM meetings WHERE id=1", [], |r| r
            .get::<_, String>(0))
            .unwrap(),
        "granite-speech-5-nc"
    );
}
