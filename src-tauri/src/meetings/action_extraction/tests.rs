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
fn said(id: i64, speaker: &str, text: &str) -> SourceTurn {
    SourceTurn {
        id,
        speaker: speaker.into(),
        start_ms: id as u64 * 1000,
        text: text.into(),
    }
}
fn owners(out: &DraftResult) -> Vec<&str> {
    out.items.iter().map(|item| item.assignee.as_str()).collect()
}

#[test]
fn two_people_with_the_same_worded_task_both_keep_it() {
    let turns = [
        said(1, "Priya", "I will fill in the security survey by Friday."),
        said(2, "Marcus", "I will fill in the security survey too."),
    ];
    let task = "Fill in the security survey";
    let mut out = draft();
    let raw = wrap(&[
        action(
            task,
            "Priya",
            "committed",
            "T1",
            "I will fill in the security survey by Friday.",
        ),
        action(
            task,
            "Marcus",
            "committed",
            "T2",
            "I will fill in the security survey too.",
        ),
    ]);
    validate(&raw, &turns, 3, &mut out).unwrap();
    assert_eq!(owners(&out), ["Priya", "Marcus"]);
    assert_ne!(out.items[0].id, out.items[1].id);
}

#[test]
fn the_same_task_found_with_and_without_an_owner_is_listed_once() {
    let turns = [
        said(1, "Priya", "Somebody should send the deck."),
        said(2, "Marcus", "I will send the deck."),
    ];
    let unowned = action("Send the deck", "", "requested", "T1", "Somebody should send the deck.");
    let owned = action("Send the deck", "Marcus", "committed", "T2", "I will send the deck.");
    for raw in [[unowned.clone(), owned.clone()], [owned, unowned]] {
        let mut out = draft();
        validate(&wrap(&raw), &turns, 3, &mut out).unwrap();
        assert_eq!(owners(&out), ["Marcus"]);
        assert_eq!(out.items[0].evidence.as_ref().unwrap().turn_id, 2);
    }
}

#[test]
fn a_task_for_everyone_is_not_given_to_whoever_said_it() {
    for (quote, owner) in [
        ("Everyone needs to submit their timesheets today.", ""),
        ("We will all submit timesheets before five.", ""),
        ("we all need to submit timesheets", ""),
        ("All of us have timesheets to submit.", ""),
        ("Everybody submits their timesheets today.", "everyone"),
        ("Timesheets get submitted by the team.", "team"),
    ] {
        let turns = [said(1, "Sam", quote)];
        let mut out = draft();
        let raw = wrap(&[action("Submit timesheets", owner, "committed", "T1", quote)]);
        validate(&raw, &turns, 3, &mut out).unwrap();
        assert_eq!(owners(&out), ["Unassigned"], "{quote}");
    }
    // The model may quote only part of the sentence that says who.
    let turns = [said(1, "Sam", "Before five today, everyone submits a timesheet.")];
    let mut out = draft();
    let raw = wrap(&[action(
        "Submit timesheets",
        "",
        "committed",
        "T1",
        "submits a timesheet",
    )]);
    validate(&raw, &turns, 3, &mut out).unwrap();
    assert_eq!(owners(&out), ["Unassigned"]);
}

#[test]
fn a_promise_to_everyone_still_belongs_to_the_speaker() {
    for text in [
        "I will email everyone the notes.",
        "Thanks everyone. Will send the notes tonight.",
        "I'll send you all the notes.",
        "Thank you all, will send the notes.",
        "Let me send all of us the notes.",
        "We'll send the notes tonight.",
        "Will send over all the notes.",
    ] {
        let turns = [said(1, "Sam", text)];
        let quote = text.strip_prefix("Thanks everyone. ").unwrap_or(text);
        let mut out = draft();
        let raw = wrap(&[action("Send the notes", "", "committed", "T1", quote)]);
        validate(&raw, &turns, 3, &mut out).unwrap();
        assert_eq!(owners(&out), ["Sam"], "{text}");
    }
}

#[test]
fn a_long_turn_reaches_the_summary_whole() {
    let mut update = "Quick update on the launch from my side. ".repeat(12);
    update.push_str("And the big decision: we are moving the launch to March the third.");
    let turns = [said(1, "Priya", &update), said(2, "Sam", "Sounds good to me.")];
    let doc = title_document(&turns, |doc| Ok(doc.len() < 6800 * 3)).unwrap();
    assert!(doc.contains("moving the launch to March the third"), "{doc}");
    assert_eq!(doc.matches("Quick update").count(), 12, "{doc}");
    assert!(doc
        .lines()
        .all(|line| line.starts_with("Priya: ") || line.starts_with("Sam: ")));
}

#[test]
fn a_long_meeting_fills_the_budget_and_keeps_its_start_and_end() {
    // About two hours of talk, in turns of a minute.
    let turns: Vec<_> = (0..120)
        .map(|i| {
            said(
                i,
                "Priya",
                &format!("Minute {i} begins. {}", "We talked it through. ".repeat(40)),
            )
        })
        .collect();
    let budget = 6800 * 4;
    let doc = title_document(&turns, |doc| Ok(doc.len() <= budget)).unwrap();
    assert!(
        doc.len() <= budget && doc.len() > budget * 9 / 10,
        "{} of {budget}",
        doc.len()
    );
    assert!(doc.starts_with("Priya: Minute 0 begins"));
    assert!(doc.ends_with("We talked it through."));
    assert!(
        (55..65).any(|i| doc.contains(&format!("Minute {i} "))),
        "the middle is gone"
    );
}

#[test]
fn old_action_items_still_deserialize() {
    let a: ActionItem =
        serde_json::from_str(r#"{"id":"a","task":"Send proposal","assignee":"Sam","status":"done"}"#).unwrap();
    assert!(a.evidence.is_none());
    assert_eq!(a.status, "done");
}
#[test]
#[ignore = "Requires the installed Taurscribe Actions model; tokenizes only."]
fn a_long_meeting_fits_the_summary_budget_in_real_tokens() {
    let models = std::env::var("TAURSCRIBE_TEST_MODELS").expect("--models");
    let path = std::path::Path::new(&models).join(MODEL_DIR).join(MODEL_FILE);
    let backend = crate::dictation::llm::shared_backend();
    let model = LlamaModel::load_from_file(&backend, path, &LlamaModelParams::default().with_n_gpu_layers(0)).unwrap();
    let count = |s: &str| model.str_to_token(s, AddBos::Never).unwrap().len();
    // Two and a half hours: real words, numbers and names, in long and short turns.
    let turns: Vec<_> = (0..300)
        .map(|i| {
            let update =
                "so the onboarding numbers were flat at 4,120 this week and Priya says support saw about the same ";
            said(
                i,
                ["Priya", "Marcus", "Speaker 3"][i as usize % 3],
                &update.repeat(1 + i as usize % 9),
            )
        })
        .collect();
    let whole: usize = turns.iter().map(|t| t.text.len()).sum();
    let doc = title_document(&turns, |doc| Ok(count(&summary_prompt(doc)) <= 6800)).unwrap();
    let tokens = count(&summary_prompt(&doc));
    println!("{whole} chars said, {} reach the model in {tokens} tokens", doc.len());
    assert!((6500..=6800).contains(&tokens), "{tokens}");
}

#[test]
#[ignore = "Requires TAURSCRIBE_ACTIONS_GGUF and real benchmark cases"]
fn native_real_meeting_smoke() {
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
            Include::default(),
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

#[test]
fn the_old_model_serves_until_the_new_one_is_whole() {
    let models = crate::app::test_support::TempDir::new();
    let install = |dir: &str, file: &str, bytes: u64| {
        std::fs::create_dir_all(models.path().join(dir)).unwrap();
        let file = std::fs::File::create(models.path().join(dir).join(file)).unwrap();
        file.set_len(bytes).unwrap();
    };
    let used = |downloading: &str| installed_in(models.path(), |id| id == downloading).map(|(_, id)| id);
    assert_eq!(used(""), None);
    install(OLD_MODEL_DIR, OLD_MODEL_FILE, OLD_MODEL_BYTES);
    assert_eq!(used(MODEL_ID), Some(OLD_MODEL_ID));
    install(MODEL_DIR, MODEL_FILE, 1_000);
    assert_eq!(used(""), Some(OLD_MODEL_ID));
    install(MODEL_DIR, MODEL_FILE, MODEL_BYTES);
    assert_eq!(used(""), Some(MODEL_ID));
}

const EVERY_CHOICE: [(bool, bool, bool); 8] = [
    (false, false, true),
    (false, true, true),
    (true, false, true),
    (true, true, true),
    (false, false, false),
    (false, true, false),
    (true, false, false),
    (true, true, false),
];
fn include((group_suggestions, own_events, maybes): (bool, bool, bool)) -> Include {
    Include {
        group_suggestions,
        own_events,
        maybes,
    }
}

#[test]
fn the_settings_line_is_the_trained_one_and_absent_by_default() {
    assert_eq!(Include::default().instructions(), INSTRUCTIONS);
    let text = prompt(
        &include((true, false, true)).instructions(),
        "2026-12-23",
        "[T1 0ms] You: Hi",
    );
    let line = r#"Return {"actions": [...]} or {"actions": []}. Settings for this user: include suggestions to the group that nobody takes on: yes. Include a person's own upcoming meetings, events and ongoing work: no. Include tentative maybe-plans: yes."#;
    assert_eq!(text.matches(&format!("{line}\n\n{{")).count(), 2);
}

#[test]
fn the_model_is_never_told_to_leave_maybes_out() {
    for (suggestions, own, maybes) in EVERY_CHOICE {
        let text = include((suggestions, own, maybes)).instructions();
        assert!(!text.contains("maybe-plans: no"));
        assert_eq!(text, include((suggestions, own, true)).instructions());
        assert_eq!(text.contains("maybe-plans: yes."), suggestions || own);
    }
}

#[test]
fn turning_maybes_off_keeps_the_commitment_a_maybe_became() {
    let turns = [
        said(1, "Priya", "I might send the deck."),
        said(2, "Priya", "OK, I will send the deck."),
    ];
    let raw = r#"{"actions":[
        {"task":"Send the deck","owner":"Priya","deadline":null,"kind":"tentative","source_ids":["T1"],"evidence_quote":"I might send the deck."},
        {"task":"Send the deck","owner":"Priya","deadline":null,"kind":"committed","source_ids":["T2"],"evidence_quote":"I will send the deck."}]}"#;
    let mut out = DraftResult {
        items: vec![],
        discarded: 0,
        passages: 1,
    };
    validate(&without_maybes(raw), &turns, 1, &mut out).unwrap();
    assert_eq!(out.items.len(), 1);
    assert_eq!(out.items[0].evidence.as_ref().unwrap().kind, "committed");
    assert_eq!(without_maybes("{cut off"), "{cut off");
}

/// Runs the choices that give the model different instructions over the cases in
/// TAURSCRIBE_ACTION_CASES (`[{"id","date","turns":[{id,speaker,start_ms,text}]}]`)
/// and prints the answers.
#[test]
#[ignore = "Requires TAURSCRIBE_ACTIONS_GGUF and TAURSCRIBE_ACTION_CASES"]
fn the_model_follows_each_setting() {
    let path = std::env::var("TAURSCRIBE_ACTION_CASES").unwrap();
    let cases: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    for case in &cases {
        let turns: Vec<SourceTurn> = serde_json::from_value(case["turns"].clone()).unwrap();
        for choice in &EVERY_CHOICE[..4] {
            let choice = *choice;
            let date = case["date"].as_str().unwrap();
            let out = extract(
                7,
                date,
                &turns,
                include(choice),
                true,
                &AtomicBool::new(false),
                |_, _| {},
            )
            .unwrap();
            println!(
                "RESULT {}",
                serde_json::json!({"id": case["id"], "choice": choice, "out": out})
            );
            let kept_maybe = |a: &ActionItem| a.evidence.as_ref().is_some_and(|e| e.kind == "tentative");
            assert!(choice.2 || !out.items.iter().any(kept_maybe));
        }
    }
}
