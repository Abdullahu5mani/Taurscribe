use super::*;
fn fixture(titles: &[&str]) -> Connection {
    let conn = crate::app::test_support::meetings_db();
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
#[test]
fn archived_meetings_leave_the_list_and_come_back() {
    let conn = fixture(&["Standup", "Budget sync"]);
    let titles = |archived: Option<bool>| -> Vec<String> {
        let filter = MeetingFilter {
            search: None,
            category: None,
            platform: None,
            archived,
        };
        list_meetings_where(&conn, filter, None, None)
            .unwrap()
            .into_iter()
            .map(|m| m.title)
            .collect()
    };
    set_meeting_archived_in(&conn, 2, true).unwrap();
    assert_eq!(titles(Some(false)), ["Standup"]);
    assert_eq!(titles(Some(true)), ["Budget sync"]);
    assert_eq!(titles(None).len(), 2);
    let archived = list_meetings_where(
        &conn,
        MeetingFilter {
            search: Some("budget".into()),
            category: None,
            platform: None,
            archived: Some(true),
        },
        None,
        None,
    )
    .unwrap();
    assert!(archived[0].archived);
    set_meeting_archived_in(&conn, 2, false).unwrap();
    assert_eq!(titles(Some(false)).len(), 2);
    assert!(set_meeting_archived_in(&conn, 99, true).is_err());
}

fn spoken(speaker_id: &str, name: &str, start_ms: u64, text: &str) -> DiarizedTurn {
    DiarizedTurn {
        speaker_id: speaker_id.into(),
        speaker_name: name.into(),
        start_ms,
        end_ms: start_ms + 2000,
        channel: 1,
        text: text.into(),
        snippet_path: None,
        candidate_snippets: Vec::new(),
        current_snippet_idx: 0,
    }
}

fn action(id: &str, task: &str) -> ActionItem {
    ActionItem {
        id: id.into(),
        task: task.into(),
        assignee: "Ada".into(),
        status: "todo".into(),
        evidence: None,
    }
}

/// The list command passes `Some(archived.unwrap_or(false))`. Detail and tags
/// are fetched by id and stay on that meeting.
#[tokio::test]
// The guard only keeps other tests out of the shared database; this test
// runs on one thread, so holding it across awaits can't deadlock.
#[allow(clippy::await_holding_lock)]
async fn ipc_lock_archived_list_and_detail_returns_turns_tags_and_actions() {
    let older = chrono::Utc::now() - chrono::Duration::hours(3);
    let newer = chrono::Utc::now() - chrono::Duration::hours(1);
    // Other modules' tests clear the shared unit-test database.
    let _guard = crate::app::test_profile::app_db_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (visible_id, hidden_id) = {
        let conn = open_connection().unwrap();
        let visible = insert_meeting(
            &conn,
            &NewMeeting {
                title: "Visible draft",
                platform: "zoom",
                app_name: "Zoom",
                duration_ms: 4000,
                transcript_raw: "Bring the notes. I will send the deck.",
                turns: &[
                    spoken("speaker_remote_1", "Speaker 1", 0, "Bring the notes"),
                    spoken("speaker_remote_2", "Speaker 2", 2000, "I will send the deck"),
                ],
                started_at: Some(newer),
                ..Default::default()
            },
        )
        .unwrap();
        let hidden = insert_meeting(
            &conn,
            &NewMeeting {
                title: "Hidden draft",
                platform: "zoom",
                app_name: "Zoom",
                duration_ms: 2000,
                transcript_raw: "File the receipt",
                turns: &[spoken("speaker_remote_1", "Speaker 1", 0, "File the receipt")],
                started_at: Some(older),
                ..Default::default()
            },
        )
        .unwrap();
        save_meeting_review_internal(
            &conn,
            visible,
            "Visible client call",
            "Client Sync",
            &["Discussed the deck".into()],
            &[action("action_send", "Send the deck")],
            &[],
        )
        .unwrap();
        save_meeting_review_internal(
            &conn,
            hidden,
            "Hidden standup",
            "Standup",
            &["Receipts".into()],
            &[action("action_file", "File the receipt")],
            &[],
        )
        .unwrap();
        assert_eq!(
            save_tags_in(&conn, visible, vec!["Q4".into(), "Client".into()]).unwrap(),
            vec!["Q4", "Client"]
        );
        save_tags_in(&conn, hidden, vec!["ArchiveOnly".into()]).unwrap();
        set_meeting_archived_in(&conn, hidden, true).unwrap();
        (visible, hidden)
    };

    let titles = |archived: Option<bool>| {
        let ids = [visible_id, hidden_id];
        async move {
            list_meetings(None, None, None, None, None, archived)
                .await
                .unwrap()
                .into_iter()
                .filter(|meeting| ids.contains(&meeting.id))
                .map(|meeting| (meeting.id, meeting.title, meeting.action_item_count, meeting.archived))
                .collect::<Vec<_>>()
        }
    };
    // Unset and false are the main list: archived rows stay out.
    assert_eq!(
        titles(None).await,
        vec![(visible_id, "Visible client call".into(), 1, false)]
    );
    assert_eq!(
        titles(Some(false)).await,
        vec![(visible_id, "Visible client call".into(), 1, false)]
    );
    assert_eq!(
        titles(Some(true)).await,
        vec![(hidden_id, "Hidden standup".into(), 1, true)]
    );

    let visible = get_meeting_detail(visible_id).await.unwrap();
    assert_eq!(visible.id, visible_id);
    assert_eq!(
        visible
            .turns
            .iter()
            .map(|turn| (turn.speaker_id.as_str(), turn.speaker_name.as_str(), turn.text.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("speaker_remote_1", "Speaker 1", "Bring the notes"),
            ("speaker_remote_2", "Speaker 2", "I will send the deck"),
        ]
    );
    assert_eq!(visible.action_items, vec![action("action_send", "Send the deck")]);
    assert_eq!(
        get_meeting_tags(visible_id).await.unwrap(),
        vec!["Client".to_string(), "Q4".to_string()]
    );

    let hidden = get_meeting_detail(hidden_id).await.unwrap();
    assert_eq!(hidden.id, hidden_id);
    assert_eq!(hidden.turns.len(), 1);
    assert_eq!(hidden.turns[0].text, "File the receipt");
    assert_eq!(hidden.action_items[0].task, "File the receipt");
    assert_eq!(
        get_meeting_tags(hidden_id).await.unwrap(),
        vec!["ArchiveOnly".to_string()]
    );
    assert!(hidden.turns.iter().all(|turn| turn.text != "Bring the notes"));
    assert!(visible.turns.iter().all(|turn| turn.text != "File the receipt"));
}
#[test]
fn the_library_count_leaves_out_archived_meetings() {
    let conn = fixture(&["Standup", "Budget sync", "Retro"]);
    set_meeting_archived_in(&conn, 2, true).unwrap();
    let counts = query::platform_counts(&conn).unwrap();
    assert_eq!(counts.len(), 1);
    assert_eq!((counts[0].count, counts[0].archived, counts[0].total_ms), (2, 1, 2000));
}
