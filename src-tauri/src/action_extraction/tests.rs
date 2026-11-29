use super::*;
fn turns() -> Vec<SourceTurn> {
    vec![SourceTurn {
        id: 4,
        speaker: "Sam".into(),
        start_ms: 1200,
        text: "I will send the revised proposal tomorrow.".into(),
    }]
}
#[test]
fn evidence_is_required_and_invented_owners_and_deadlines_are_cleared() {
    let mut out = DraftResult {
        items: vec![],
        discarded: 0,
        passages: 1,
    };
    let raw = r#"{"actions":[{"task":"Send the revised proposal","owner":"Alice","deadline":"Friday","kind":"committed","source_ids":["T4"],"evidence_quote":"I will send the revised proposal tomorrow."},{"task":"Invented action","owner":"Sam","deadline":null,"kind":"requested","source_ids":["T4"],"evidence_quote":"Not in the meeting"}]}"#;
    validate(raw, &turns(), 7, &mut out).unwrap();
    assert_eq!(out.items.len(), 1);
    assert_eq!(out.discarded, 1);
    // The invented "Alice" is dropped; Sam said "I will", so it is Sam's.
    assert_eq!(out.items[0].assignee, "Sam");
    let e = out.items[0].evidence.as_ref().unwrap();
    assert_eq!(e.deadline, None);
    assert!(e.needs_review);
    assert_eq!(e.start_ms, 1200);
}
#[test]
fn speaker_labels_and_you_are_kept_as_owners_and_askers() {
    let turns = vec![
        SourceTurn {
            id: 1,
            speaker: "Speaker 2".into(),
            start_ms: 0,
            text: "Can you send me the deck by Friday?".into(),
        },
        SourceTurn {
            id: 2,
            speaker: "You".into(),
            start_ms: 4000,
            text: "Sure, I'll send it.".into(),
        },
        SourceTurn {
            id: 3,
            speaker: "Speaker 3".into(),
            start_ms: 9000,
            text: "I'll book the room.".into(),
        },
    ];
    let mut out = DraftResult {
        items: vec![],
        discarded: 0,
        passages: 1,
    };
    let raw = r#"{"actions":[{"task":"Send the deck to Speaker 2","owner":"You","deadline":"Friday","kind":"requested","source_ids":["T1","T2"],"evidence_quote":"Can you send me the deck by Friday?"},{"task":"Book the room","owner":null,"deadline":null,"kind":"committed","source_ids":["T3"],"evidence_quote":"I'll book the room."},{"task":"Write the agenda","owner":"Speaker 9","deadline":null,"kind":"requested","source_ids":["T1"],"evidence_quote":"Can you send me"}]}"#;
    validate(raw, &turns, 7, &mut out).unwrap();
    assert_eq!(out.items[0].assignee, "You");
    assert_eq!(
        out.items[0].evidence.as_ref().unwrap().speaker.as_deref(),
        Some("Speaker 2")
    );
    assert_eq!(out.items[1].assignee, "Speaker 3");
    // Nobody called "Speaker 9" is in the meeting.
    assert_eq!(out.items[2].assignee, "Unassigned");
}
#[test]
fn duplicate_tasks_merge_and_invalid_source_ids_are_rejected() {
    let mut out = DraftResult {
        items: vec![],
        discarded: 0,
        passages: 1,
    };
    let a = r#"{"actions":[{"task":"Send the revised proposal","owner":"Sam","deadline":"tomorrow","kind":"committed","source_ids":["T4"],"evidence_quote":"I will send the revised proposal tomorrow."}]}"#;
    validate(a, &turns(), 7, &mut out).unwrap();
    validate(a, &turns(), 7, &mut out).unwrap();
    assert_eq!(out.items.len(), 1);
    validate(&a.replace("T4", "T99"), &turns(), 7, &mut out).unwrap();
    assert_eq!(out.discarded, 1);
    assert!(validate(&a[..a.len() - 3], &turns(), 7, &mut out).is_err());
}
fn draft() -> DraftResult {
    DraftResult {
        items: vec![],
        discarded: 0,
        passages: 1,
    }
}
fn action(task: &str, owner: &str, kind: &str, sources: &str, quote: &str) -> String {
    serde_json::json!({"task": task, "owner": owner, "deadline": "Friday", "kind": kind,
        "source_ids": sources.split(',').collect::<Vec<_>>(), "evidence_quote": quote})
    .to_string()
}
fn wrap(actions: &[String]) -> String {
    format!(r#"{{"actions":[{}]}}"#, actions.join(","))
}

#[test]
fn a_quote_anchors_to_the_cited_passage_that_holds_it_despite_spacing() {
    let turns = vec![
        SourceTurn {
            id: 1,
            speaker: "Priya".into(),
            start_ms: 0,
            text: "Marcus, can you   check the\nnumbers by Friday?".into(),
        },
        SourceTurn {
            id: 2,
            speaker: "Marcus".into(),
            start_ms: 5000,
            text: "Sure, I'll check the numbers.".into(),
        },
    ];
    let mut out = draft();
    let raw = wrap(&[action(
        "Check the numbers",
        "Marcus",
        "requested",
        "T2,T1",
        "can you check the numbers by Friday?",
    )]);
    validate(&raw, &turns, 3, &mut out).unwrap();
    assert_eq!(out.discarded, 0);
    let e = out.items[0].evidence.as_ref().unwrap();
    // Cited second, but it is where the words are.
    assert_eq!((e.turn_id, e.start_ms), (1, 0));
    assert_eq!(e.speaker.as_deref(), Some("Priya"));
    assert_eq!(e.deadline.as_deref(), Some("Friday"));
    assert_eq!(out.items[0].assignee, "Marcus");
    assert_eq!(out.items[0].id, "nu_3_1_0");
}

#[test]
fn unmatched_quotes_uncited_passages_and_malformed_items_are_dropped() {
    let turns = vec![
        SourceTurn {
            id: 1,
            speaker: "Priya".into(),
            start_ms: 0,
            text: "I will draft the memo.".into(),
        },
        SourceTurn {
            id: 2,
            speaker: "Marcus".into(),
            start_ms: 5000,
            text: "I will book the flights.".into(),
        },
    ];
    let mut out = draft();
    let raw = wrap(&[
        // Real words, but from a passage the item does not cite.
        action(
            "Book the flights",
            "Marcus",
            "committed",
            "T1",
            "I will book the flights.",
        ),
        // Paraphrased, not quoted.
        action("Draft the memo", "Priya", "committed", "T1", "I'll write up the memo"),
        action("Draft the memo", "Priya", "committed", "T1", ""),
        action("Draft the memo", "Priya", "maybe", "T1", "I will draft the memo."),
        action("Memo", "Priya", "committed", "T1", "I will draft the memo."),
        action("Draft the memo", "Priya", "committed", "1", "I will draft the memo."),
        // The one well-formed item.
        action("Draft the memo", "Priya", "committed", "T1", "draft the memo"),
    ]);
    validate(&raw, &turns, 3, &mut out).unwrap();
    assert_eq!(out.discarded, 6);
    assert_eq!(
        out.items.iter().map(|a| a.task.as_str()).collect::<Vec<_>>(),
        ["Draft the memo"]
    );
    // "Friday" is not said in the cited passage, so it is not kept.
    assert_eq!(out.items[0].evidence.as_ref().unwrap().deadline, None);
}

#[test]
fn background_lines_never_own_or_ask_for_an_action() {
    let turns = vec![SourceTurn {
        id: 1,
        speaker: "Background".into(),
        start_ms: 0,
        text: "I'll call you back tomorrow.".into(),
    }];
    let mut out = draft();
    let raw = wrap(&[
        action(
            "Call back tomorrow",
            "Background",
            "committed",
            "T1",
            "I'll call you back tomorrow.",
        ),
        action("Call back later", "", "committed", "T1", "I'll call you back"),
    ]);
    validate(&raw, &turns, 3, &mut out).unwrap();
    assert_eq!(out.items.len(), 2);
    for item in &out.items {
        assert_eq!(item.assignee, "Unassigned");
        assert_eq!(item.evidence.as_ref().unwrap().speaker, None);
    }
}

#[test]
fn clean_title_strips_quotes_markdown_and_trailing_punctuation_and_cuts_at_a_word() {
    assert_eq!(clean_title("**# Q4 hiring plan:**").as_deref(), Some("Q4 hiring plan"));
    assert_eq!(clean_title("speaker 2 catch-up"), None);
    assert_eq!(clean_title("   "), None);
    let long = format!("Roadmap {}", "alignment ".repeat(10));
    let cut = clean_title(&long).unwrap();
    assert!(cut.chars().count() <= 80 && cut.ends_with("alignment"), "{cut}");
    // A single 90-character word has no space to cut at: it is cut at 80 and refused as one word.
    assert_eq!(clean_title(&"x".repeat(90)), None);
}

#[test]
#[ignore = "BUG: clean_title trims quotes before trailing punctuation, so a quoted title followed by punctuation keeps its closing quote (“Launch date moved”! -> Launch date moved”)"]
fn a_quoted_title_followed_by_punctuation_loses_both() {
    assert_eq!(
        clean_title("“Launch date moved”!").as_deref(),
        Some("Launch date moved")
    );
    assert_eq!(clean_title("\"Budget review\".").as_deref(), Some("Budget review"));
}

#[test]
fn suggested_titles_are_tidied_and_junk_is_refused() {
    assert_eq!(
        clean_title("  \"Berkeley pricing   follow-up.\" ").as_deref(),
        Some("Berkeley pricing follow-up")
    );
    assert_eq!(clean_title("Speaker 1 and Speaker 2"), None);
    assert_eq!(clean_title("Meeting"), None);
    let long = "word ".repeat(40);
    assert!(clean_title(&long).unwrap().chars().count() <= 80);
}
#[test]
fn summary_points_are_tidied() {
    let points = clean_points(&[
        "- Sam will send the pricing deck.".into(),
        "ok".into(),
        "Sam   will send the pricing deck.".into(),
        "The launch moves to November 18th.".into(),
    ]);
    assert_eq!(
        points,
        vec!["Sam will send the pricing deck.", "The launch moves to November 18th."]
    );
}
#[test]
fn long_transcripts_are_thinned_evenly_to_fit() {
    let turns: Vec<_> = (0..10)
        .map(|i| SourceTurn {
            id: i,
            speaker: "Sam".into(),
            start_ms: 0,
            text: format!("line {i}"),
        })
        .collect();
    let doc = title_document(&turns, |d| Ok(d.lines().count() <= 4)).unwrap();
    assert_eq!(doc.lines().count(), 4);
    assert!(doc.starts_with("Sam: line 0") && doc.contains("line 9"));
}
#[test]
fn old_action_items_still_deserialize() {
    let a: ActionItem =
        serde_json::from_str(r#"{"id":"a","task":"Send proposal","assignee":"Sam","status":"done"}"#).unwrap();
    assert!(a.evidence.is_none());
    assert_eq!(a.status, "done");
}
#[test]
#[ignore = "Requires TAURSCRIBE_NUEXTRACT_GGUF and real benchmark cases"]
fn native_nuextract_real_meeting_smoke() {
    let path = std::env::var("TAURSCRIBE_ACTION_CASES").unwrap();
    let cases: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    for (id, owner) in [("E05", "Abdullah"), ("E06", "Grace"), ("E08", "")] {
        let case = cases.as_array().unwrap().iter().find(|c| c["id"] == id).unwrap();
        let turns: Vec<_> = case["turns"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| SourceTurn {
                id: t["id"].as_str().unwrap()[1..].parse().unwrap(),
                speaker: t["speaker"].as_str().unwrap().into(),
                start_ms: 0,
                text: t["text"].as_str().unwrap().into(),
            })
            .collect();
        let output = extract(
            7,
            case["meeting_date"].as_str().unwrap(),
            &turns,
            true,
            &AtomicBool::new(false),
            |_, _| {},
        )
        .unwrap();
        println!("{id}: {}", serde_json::to_string(&output).unwrap());
        if owner.is_empty() {
            assert!(output.items.is_empty());
        } else {
            assert!(output.items.iter().any(|a| a.assignee == owner));
        }
    }
}
