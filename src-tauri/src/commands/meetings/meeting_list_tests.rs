use super::*;
fn fixture(titles: &[&str]) -> Connection {
    let conn = crate::test_support::meetings_db();
    for (id, title) in titles.iter().enumerate() {
        conn.execute("INSERT INTO meetings (id,session_id,title,platform,app_name,url,created_at,duration_ms,transcript_raw,category,speaker_count) VALUES (?1,'s'||?1,?2,'zoom','','','2026-10-01T10:00:00+00:00',1000,'','General',1)", params![id as i64 + 1, title]).unwrap();
    }
    conn
}
fn found(conn: &Connection, search: &str) -> Vec<String> {
    list_meetings_in(conn, Some(search.into()), None, None, None, None)
        .unwrap()
        .into_iter()
        .map(|m| m.title)
        .collect()
}
#[test]
fn search_text_is_matched_literally() {
    let conn = fixture(&["Hit 100% of target", "1000 signups", "file_list review", "Budget sync"]);
    assert_eq!(found(&conn, "100%"), ["Hit 100% of target"]);
    assert_eq!(found(&conn, "_"), ["file_list review"]);
    assert_eq!(found(&conn, "budget"), ["Budget sync"]);
    save_tags_in(&conn, 4, vec!["Q4_plan".into()]).unwrap();
    assert_eq!(found(&conn, "q4_"), ["Budget sync"]);
}
