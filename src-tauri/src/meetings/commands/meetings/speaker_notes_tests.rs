//! The summary and action items follow who the meeting's speakers are.
use super::*;

fn turn(speaker_id: &str, name: &str, start_ms: u64, text: &str) -> DiarizedTurn {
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

fn saved(conn: &Connection, turns: &[DiarizedTurn], actions: &str) -> i64 {
    let id = insert_meeting(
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
    .unwrap();
    conn.execute("UPDATE meetings SET action_items=?1 WHERE id=?2", params![actions, id])
        .unwrap();
    id
}

fn notes(conn: &Connection, id: i64) -> (Vec<String>, serde_json::Value) {
    let (summary, actions): (String, String) = conn
        .query_row("SELECT summary, action_items FROM meetings WHERE id=?1", [id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    (
        serde_json::from_str(&summary).unwrap(),
        serde_json::from_str(&actions).unwrap(),
    )
}

fn set_summary(conn: &Connection, id: i64, summary: &[&str]) {
    conn.execute(
        "UPDATE meetings SET summary=?1 WHERE id=?2",
        params![serde_json::to_string(summary).unwrap(), id],
    )
    .unwrap();
}

const ACTIONS: &str = r#"[{"id":"a","task":"Send the deck to Speaker 1","assignee":"Speaker 1","status":"todo","evidence":{"model":"m","turn_id":1,"start_ms":0,"quote":"q","deadline":null,"kind":"committed","needs_review":false,"speaker":"Speaker 1"}},{"id":"b","task":"Book the room","assignee":"Speaker 10","status":"done"}]"#;

fn two_callers() -> [DiarizedTurn; 2] {
    [
        turn(
            "speaker_remote_1",
            "Speaker 1",
            0,
            "I will send the deck to the client on Friday.",
        ),
        turn(
            "speaker_remote_10",
            "Speaker 10",
            3000,
            "I can book the big room for that.",
        ),
    ]
}

#[test]
fn naming_a_speaker_renames_them_in_the_summary_and_action_items() {
    let conn = crate::app::test_support::meetings_db();
    let m = saved(&conn, &two_callers(), ACTIONS);
    rename_speaker_internal(&conn, m, "speaker_remote_1", "Priya", true).unwrap();
    let (summary, actions) = notes(&conn, m);
    assert_eq!(
        summary,
        [
            "Priya: I will send the deck to the client on Friday.",
            "Speaker 10: I can book the big room for that."
        ]
    );
    assert_eq!(actions[0]["assignee"], "Priya");
    assert_eq!(actions[0]["evidence"]["speaker"], "Priya");
    assert_eq!(actions[0]["task"], "Send the deck to Priya");
    assert_eq!(actions[1]["assignee"], "Speaker 10", "another speaker's number");
}

#[test]
fn naming_a_speaker_keeps_a_written_summary_and_changes_only_the_name() {
    let conn = crate::app::test_support::meetings_db();
    let m = saved(&conn, &two_callers(), "[]");
    set_summary(
        &conn,
        m,
        &[
            "Speaker 1 will send the deck; Speaker 10 books the room.",
            "Speaker 1: owns the client.",
        ],
    );
    rename_speaker_internal(&conn, m, "speaker_remote_1", "Priya", false).unwrap();
    assert_eq!(
        notes(&conn, m).0,
        [
            "Priya will send the deck; Speaker 10 books the room.",
            "Priya: owns the client."
        ]
    );
}

#[test]
fn renaming_a_person_in_the_vault_renames_them_in_every_meetings_notes() {
    let conn = crate::app::test_support::meetings_db();
    let turns = two_callers();
    let m = saved(&conn, &turns, ACTIONS);
    rename_speaker_internal(&conn, m, "speaker_remote_1", "Priya", true).unwrap();
    let person: String = conn
        .query_row("SELECT id FROM speaker_vault WHERE name='Priya'", [], |r| r.get(0))
        .unwrap();
    rename_vault_speaker_internal(&conn, &person, "Priya Shah").unwrap();
    let (summary, actions) = notes(&conn, m);
    assert!(summary[0].starts_with("Priya Shah: "), "{summary:?}");
    assert_eq!(actions[0]["assignee"], "Priya Shah");
}

#[test]
fn undoing_a_merge_puts_the_names_in_the_notes_back() {
    let conn = crate::app::test_support::meetings_db();
    let m = saved(&conn, &two_callers(), ACTIONS);
    let (summary_before, actions_before) = notes(&conn, m);
    let merge = merge_speakers_internal(&conn, m, "speaker_remote_1", "speaker_remote_10").unwrap();
    let (summary, actions) = notes(&conn, m);
    assert!(summary.iter().all(|line| !line.contains("Speaker 1:")), "{summary:?}");
    assert_eq!(actions[0]["assignee"], "Speaker 10");
    undo_merge_internal(&conn, m, merge.id).unwrap();
    assert_eq!(notes(&conn, m), (summary_before, actions_before));
}

#[test]
fn undoing_a_merge_restores_a_written_summary_and_keeps_later_ticks() {
    let conn = crate::app::test_support::meetings_db();
    let m = saved(&conn, &two_callers(), ACTIONS);
    set_summary(&conn, m, &["Speaker 1 sends the deck."]);
    let merge = merge_speakers_internal(&conn, m, "speaker_remote_1", "speaker_remote_10").unwrap();
    assert_eq!(notes(&conn, m).0, ["Speaker 10 sends the deck."]);
    conn.execute(
        "UPDATE meetings SET action_items=replace(action_items, '\"status\":\"todo\"', '\"status\":\"done\"') WHERE id=?1",
        [m],
    )
    .unwrap();
    undo_merge_internal(&conn, m, merge.id).unwrap();
    let (summary, actions) = notes(&conn, m);
    assert_eq!(summary, ["Speaker 1 sends the deck."]);
    assert_eq!(actions[0]["assignee"], "Speaker 1");
    assert_eq!(actions[0]["status"], "done");
    assert_eq!(
        actions[1]["assignee"], "Speaker 10",
        "Speaker 10's own task stays theirs"
    );
}

#[test]
fn moving_one_passage_leaves_the_notes_naming_both_speakers() {
    let conn = crate::app::test_support::meetings_db();
    let turns = [
        turn(
            "speaker_remote_1",
            "Speaker 1",
            0,
            "I will send the deck to the client on Friday.",
        ),
        turn(
            "speaker_remote_10",
            "Speaker 10",
            3000,
            "I can book the big room for that.",
        ),
        turn(
            "speaker_remote_1",
            "Speaker 1",
            6000,
            "And I will write the agenda too.",
        ),
    ];
    let m = saved(&conn, &turns, ACTIONS);
    let ids: Vec<i64> = conn
        .prepare("SELECT id FROM meeting_turns WHERE meeting_id=?1 ORDER BY start_ms")
        .unwrap()
        .query_map([m], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assign_meeting_turns_internal(&conn, m, &ids[2..], None, Some("Priya")).unwrap();
    assert_eq!(notes(&conn, m).1[0]["assignee"], "Speaker 1");
}

#[test]
fn separating_speakers_again_remakes_the_apps_summary() {
    let conn = crate::app::test_support::meetings_db();
    let m = saved(&conn, &two_callers(), "[]");
    let revision = turn_revision(&conn, m).unwrap();
    let again = [turn(
        "speaker_remote_1",
        "Speaker 1",
        0,
        "I will send the deck and book the big room.",
    )];
    replace_separated_turns(&conn, m, &again, &revision).unwrap();
    assert_eq!(
        notes(&conn, m).0,
        ["Speaker 1: I will send the deck and book the big room."]
    );
}
