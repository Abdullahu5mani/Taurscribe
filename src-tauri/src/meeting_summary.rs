//! Meeting Summarization, Categorization & Action Item Extraction
//!
//! Generates structured executive intelligence from diarized meeting turns:
//! - Descriptive title
//! - Meeting category ("Engineering", "Standup", "Planning", "1-on-1", "Client Sync", "General")
//! - Bulleted executive summary
//! - Action items with identified assignees and status
//!
//! Saved summaries currently use heuristics. NuExtract3 action-item drafts are
//! generated separately by action_extraction and reviewed before acceptance.

use crate::diarization::DiarizedTurn;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ActionItem {
    pub id: String,
    pub task: String,
    pub assignee: String,
    pub status: String, // "todo" | "done"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<ActionEvidence>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ActionEvidence {
    pub model: String,
    pub turn_id: i64,
    pub start_ms: u64,
    pub quote: String,
    pub deadline: Option<String>,
    pub kind: String,
    pub needs_review: bool,
    /// Who said the quoted words. Older saved items have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MeetingSummaryOutput {
    pub title: String,
    pub category: String,
    pub summary: Vec<String>,
    pub action_items: Vec<ActionItem>,
}

/// The name to save a detected call under. Window and tab titles carry the
/// browser's suffixes ("… - Microphone recording - Google Chrome"), and a call
/// without a calendar event has only a room code ("Meet – zgk-mqcg-eba") or the
/// app's own name ("Zoom Meeting"). Those get a name from the people who spoke,
/// or else from the platform and the time the call started.
pub fn saved_meeting_title(
    detected: &str,
    platform: &str,
    app_name: &str,
    turns: &[DiarizedTurn],
    started: chrono::DateTime<chrono::Local>,
) -> String {
    let title = strip_window_noise(detected);
    if !is_placeholder_title(&title, app_name) {
        return title;
    }
    let label = match platform {
        "meet" => "Google Meet",
        "zoom" => "Zoom",
        "teams" => "Teams",
        "slack" => "Slack",
        "webex" => "Webex",
        "discord" => "Discord",
        "facetime" => "FaceTime",
        _ if !app_name.trim().is_empty() && app_name != "Taurscribe" => app_name.trim(),
        _ => "Meeting",
    };
    let mut people: Vec<&str> = Vec::new();
    for t in turns {
        let name = t.speaker_name.trim();
        let unnamed = name.is_empty()
            || name == "You"
            || name == "Remote Participant"
            || name
                .strip_prefix("Speaker ")
                .is_some_and(|n| n.chars().all(|c| c.is_ascii_digit()));
        if !unnamed && !people.contains(&name) {
            people.push(name);
        }
    }
    let label = if label == "Meeting" {
        label.to_string()
    } else {
        format!("{label} call")
    };
    match people.len() {
        0 => format!("{label} on {}", started.format("%b %-d, %-I:%M %p")),
        1 | 2 => format!("{label} with {}", people.join(" & ")),
        n => format!("{label} with {}, {} & {} more", people[0], people[1], n - 2),
    }
}

/// Drops browser and recording-indicator segments from the end of a window
/// title, and the "Meet – " prefix Google Meet puts on its tabs.
fn strip_window_noise(title: &str) -> String {
    const NOISE: &[&str] = &[
        "google chrome",
        "chrome",
        "chromium",
        "microsoft edge",
        "brave",
        "arc",
        "safari",
        "firefox",
        "mozilla firefox",
        "opera",
        "vivaldi",
        "zen",
        "microphone recording",
        "camera recording",
        "camera and microphone recording",
        "audio playing",
        "playing audio",
        "google meet",
        "meet",
    ];
    let mut t = title.trim().to_string();
    loop {
        let cut = [" - ", " – ", " — "]
            .iter()
            .filter_map(|sep| t.rfind(sep).map(|i| (i, sep.len())))
            .max();
        match cut {
            Some((i, len)) if NOISE.contains(&t[i + len..].trim().to_lowercase().as_str()) => t.truncate(i),
            _ => break,
        }
        t = t.trim().to_string();
    }
    for prefix in ["Meet - ", "Meet – ", "Meet — "] {
        if let Some(rest) = t.strip_prefix(prefix) {
            t = rest.trim().to_string();
        }
    }
    t
}

/// A title that names the app or the room rather than the meeting.
fn is_placeholder_title(title: &str, app_name: &str) -> bool {
    let lower = title.trim().to_lowercase();
    // Google Meet room codes: abc-defg-hij
    let parts: Vec<&str> = lower.split('-').collect();
    let room_code = parts.len() == 3
        && [3, 4, 3]
            .iter()
            .zip(&parts)
            .all(|(n, p)| p.len() == *n && p.chars().all(|c| c.is_ascii_lowercase()));
    room_code
        || lower.is_empty()
        || lower == app_name.trim().to_lowercase()
        || matches!(
            lower.as_str(),
            "meet"
                | "google meet"
                | "meeting"
                | "call"
                | "zoom"
                | "zoom meeting"
                | "zoom workplace"
                | "microsoft teams"
                | "teams"
                | "slack"
                | "huddle"
                | "webex"
                | "discord"
                | "facetime"
                | "untitled"
                | "new tab"
        )
}

/// Metadata remains immediate; action items are generated with NuExtract3 and reviewed.
pub fn extract_summary_metadata(turns: &[DiarizedTurn], title: &str) -> MeetingSummaryOutput {
    let mut output = extract_summary_heuristics(turns, title);
    output.action_items.clear();
    output
}

/// Fallback heuristic extractor that parses diarized turns when local LLM is offline
pub fn extract_summary_heuristics(turns: &[DiarizedTurn], default_title: &str) -> MeetingSummaryOutput {
    if turns.is_empty() {
        return MeetingSummaryOutput {
            title: default_title.to_string(),
            category: "General".to_string(),
            summary: vec!["No audio transcript recorded for this session.".to_string()],
            action_items: Vec::new(),
        };
    }

    let mut full_text = String::new();
    // In order of first appearance: a HashSet's order changes from run to run,
    // which made "Discussion with A & B" flip each time notes were regenerated.
    let mut speaker_names: Vec<&str> = Vec::new();

    for t in turns {
        full_text.push_str(&t.text);
        full_text.push(' ');
        if !t.speaker_name.is_empty() && !speaker_names.contains(&t.speaker_name.as_str()) {
            speaker_names.push(t.speaker_name.as_str());
        }
    }

    let lower = full_text.to_lowercase();

    // 1. Categorization, by whole words and their plural/verb forms: "trust"
    // is not "rust", "rapid capital" is not "api", "democracy" is not "demo".
    let words: std::collections::HashSet<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let mentions = |keywords: &[&str]| {
        words.iter().any(|w| {
            keywords.iter().any(|k| {
                w.strip_prefix(k)
                    .is_some_and(|rest| ["", "s", "es", "ed", "ing", "ment", "ments"].contains(&rest))
            })
        })
    };
    let category = if mentions(&[
        "bug",
        "debug",
        "debugging",
        "architecture",
        "database",
        "backend",
        "frontend",
        "deploy",
        "rust",
        "api",
    ]) {
        "Engineering".to_string()
    } else if mentions(&["standup", "yesterday", "blocker"]) {
        "Standup".to_string()
    } else if mentions(&["roadmap", "sprint", "q3", "q4", "planning", "milestone"]) {
        "Planning".to_string()
    } else if mentions(&["client", "contract", "demo", "customer"]) {
        "Client Sync".to_string()
    } else if speaker_names.len() == 2 {
        "1-on-1".to_string()
    } else {
        "General".to_string()
    };

    // 2. Title generation
    let title = if !default_title.is_empty() && default_title != "Meeting" && default_title != "Call" {
        default_title.to_string()
    } else if category == "Engineering" {
        "Engineering & Architecture Review".to_string()
    } else if category == "Standup" {
        "Team Daily Standup".to_string()
    } else if category == "Planning" {
        "Sprint & Product Roadmap Planning".to_string()
    } else if category == "Client Sync" {
        "Client Project Sync".to_string()
    } else if speaker_names.len() >= 2 {
        format!("Discussion with {}", speaker_names.join(" & "))
    } else {
        "Recorded Discussion".to_string()
    };

    // 3. Action item detection
    let mut action_items = Vec::new();
    let action_triggers = [
        ("i will ", 0),
        ("i'll ", 0),
        ("let's ", 1),
        ("we need to ", 1),
        ("please ", 2),
        ("can you ", 2),
        ("make sure to ", 2),
        ("follow up on ", 1),
        ("action item: ", 1),
        ("todo: ", 1),
    ];

    let mut action_idx = 1;
    for turn in turns {
        let _turn_lower = turn.text.to_lowercase();
        let sentences: Vec<&str> = turn.text.split(['.', '?', '!', '\n']).collect();

        for sent in sentences {
            let sent_trim = sent.trim();
            if sent_trim.len() < 10 {
                continue;
            }
            // The triggers are ASCII. Full lowercasing changes the byte length of
            // some letters ("İ", the Kelvin sign), and `pos` must index `sent_trim`.
            let sent_lower = sent_trim.to_ascii_lowercase();

            for (trigger, target_type) in &action_triggers {
                // At a word start only: "i will" is not in "Hawaii will", nor
                // "please" in "displease".
                let at_word_start = sent_lower.match_indices(trigger).map(|(pos, _)| pos).find(|&pos| {
                    !sent_lower[..pos]
                        .chars()
                        .next_back()
                        .is_some_and(|c| c.is_alphanumeric() || c == '\'')
                });
                if let Some(pos) = at_word_start {
                    let task_text = sent_trim[pos..].trim();
                    let assignee = match *target_type {
                        0 => turn.speaker_name.clone(), // Speaker committed to it
                        1 => "Team".to_string(),
                        2 => {
                            if turn.speaker_name == "You" {
                                "Remote".to_string()
                            } else {
                                "You".to_string()
                            }
                        }
                        _ => "Unassigned".to_string(),
                    };

                    action_items.push(ActionItem {
                        id: format!("action_{}", action_idx),
                        task: clean_action_task(task_text),
                        assignee,
                        status: "todo".to_string(),
                        evidence: None,
                    });
                    action_idx += 1;
                    break;
                }
            }
        }
    }

    // No placeholder item when nothing was found: the review modal lists these
    // as "Action items detected", and a stock task nobody said was misleading.

    // 4. Executive summary points
    let mut summary = Vec::new();
    let mut current_speaker = "";
    let mut speaker_points = Vec::new();

    for t in turns {
        if t.text.trim().len() > 15 {
            if t.speaker_name != current_speaker {
                current_speaker = &t.speaker_name;
                speaker_points.push(format!("{}: {}", current_speaker, t.text.trim()));
            } else if let Some(last) = speaker_points.last_mut() {
                last.push(' ');
                last.push_str(t.text.trim());
            }
        }
    }

    if speaker_points.is_empty() {
        summary.push(format!("Meeting concluded with {} turns recorded.", turns.len()));
    } else {
        for pt in speaker_points.into_iter().take(4) {
            let truncated = crate::utils::truncate_utf8_with_ellipsis(&pt, 160);
            summary.push(truncated);
        }
    }

    MeetingSummaryOutput {
        title,
        category,
        summary,
        action_items,
    }
}

fn clean_action_task(raw: &str) -> String {
    let task = raw.trim();
    // Capitalize first letter
    let mut chars = task.chars();
    match chars.next() {
        None => String::new(),
        Some(f) => f.to_uppercase().collect::<String>() + chars.as_str(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_summary_heuristics_engineering() {
        let turns = vec![
            DiarizedTurn {
                speaker_id: "speaker_you".to_string(),
                speaker_name: "You".to_string(),
                start_ms: 0,
                end_ms: 2000,
                channel: 0,
                text: "Let's review the new database architecture and Rust backend.".to_string(),
                snippet_path: None,
                candidate_snippets: Vec::new(),
                current_snippet_idx: 0,
            },
            DiarizedTurn {
                speaker_id: "speaker_remote_1".to_string(),
                speaker_name: "Alice".to_string(),
                start_ms: 2500,
                end_ms: 5000,
                channel: 1,
                text: "I will implement the SQLite migration for meeting turns.".to_string(),
                snippet_path: None,
                candidate_snippets: Vec::new(),
                current_snippet_idx: 0,
            },
        ];

        let out = extract_summary_heuristics(&turns, "Architecture Call");
        assert_eq!(out.category, "Engineering");
        assert_eq!(out.title, "Architecture Call");
        assert_eq!(out.action_items.len(), 2);
        assert_eq!(out.action_items[0].assignee, "Team");
        assert_eq!(out.action_items[1].assignee, "Alice");
        assert!(out.action_items[1].task.contains("implement the SQLite"));
    }

    fn turn(speaker: &str, text: &str) -> DiarizedTurn {
        DiarizedTurn {
            speaker_id: format!("speaker_{speaker}"),
            speaker_name: speaker.to_string(),
            start_ms: 0,
            end_ms: 2000,
            channel: 1,
            text: text.to_string(),
            snippet_path: None,
            candidate_snippets: Vec::new(),
            current_snippet_idx: 0,
        }
    }

    #[test]
    fn action_items_start_at_the_trigger_after_non_ascii_letters() {
        // Lowercasing "İ" adds a byte, so a position found in the lowercased
        // sentence is past the trigger in the original.
        let out = extract_summary_heuristics(&[turn("Alice", "İrem, can you share the report today.")], "Call");
        assert_eq!(out.action_items.len(), 1);
        assert_eq!(out.action_items[0].task, "Can you share the report today");
        // Lowercasing the Kelvin sign removes two bytes: the slice used to start
        // inside "é" and panic, taking the whole meeting save with it.
        let out = extract_summary_heuristics(&[turn("Alice", "\u{212A}é let's go over the slides")], "Call");
        assert_eq!(out.action_items[0].task, "Let's go over the slides");
    }

    #[test]
    fn action_triggers_only_match_at_the_start_of_a_word() {
        let out = extract_summary_heuristics(
            &[turn(
                "Alice",
                "We flew to Hawaii will be fun, nothing to displease anyone.",
            )],
            "Call",
        );
        assert!(out.action_items.is_empty(), "{:?}", out.action_items);
        let out = extract_summary_heuristics(&[turn("Alice", "Ok, I will send the deck tomorrow.")], "Call");
        assert_eq!(out.action_items[0].task, "I will send the deck tomorrow");
    }

    #[test]
    fn the_discussion_title_lists_people_in_the_order_they_spoke() {
        let turns = [
            turn("Zoe", "Hello everyone, thanks for joining."),
            turn("Adam", "Glad to be here today, really."),
        ];
        for _ in 0..5 {
            assert_eq!(
                extract_summary_heuristics(&turns, "Call").title,
                "Discussion with Zoe & Adam"
            );
        }
    }

    #[test]
    fn categories_match_whole_words_not_parts_of_words() {
        let client = extract_summary_heuristics(
            &[turn("Alice", "We trust the client with the contract renewal.")],
            "Call",
        );
        assert_eq!(client.category, "Client Sync");
        let planning = extract_summary_heuristics(
            &[turn("Alice", "Rapid capital planning for the next milestone.")],
            "Call",
        );
        assert_eq!(planning.category, "Planning");
        let engineering = extract_summary_heuristics(
            &[turn("Alice", "The API returns a bug, so we debug the backend.")],
            "Call",
        );
        assert_eq!(engineering.category, "Engineering");
    }

    #[test]
    fn calls_without_a_real_name_are_named_from_who_spoke_or_when() {
        use chrono::TimeZone;
        let at = chrono::Local.with_ymd_and_hms(2026, 10, 1, 15, 51, 0).unwrap();
        let title = |t: &str, platform: &str, app: &str, turns: &[DiarizedTurn]| {
            super::saved_meeting_title(t, platform, app, turns, at)
        };
        assert_eq!(
            title("Meet – zgk-mqcg-eba", "meet", "Google Chrome", &[]),
            "Google Meet call on Oct 1, 3:51 PM"
        );
        assert_eq!(
            title(
                "Meet – afb-mvgz-ata - Microphone recording - Google Chrome",
                "meet",
                "Google Chrome",
                &[]
            ),
            "Google Meet call on Oct 1, 3:51 PM"
        );
        assert_eq!(
            title("Zoom Meeting", "zoom", "zoom.us", &[]),
            "Zoom call on Oct 1, 3:51 PM"
        );
        let turns = [
            turn("You", "Hi there everyone."),
            turn("Speaker 2", "Hello."),
            turn("Priya", "Morning."),
            turn("Marcus", "Hey."),
        ];
        assert_eq!(
            title("Meet - kjd-mkci-ndg", "meet", "Google Chrome", &turns),
            "Google Meet call with Priya & Marcus"
        );
    }

    #[test]
    fn real_meeting_names_are_kept_without_the_browser_noise() {
        let at = chrono::Local::now();
        assert_eq!(
            super::saved_meeting_title(
                "Weekly product sync - Google Meet - Google Chrome",
                "meet",
                "Google Chrome",
                &[],
                at
            ),
            "Weekly product sync"
        );
        assert_eq!(
            super::saved_meeting_title(
                "Meet – Design review - Camera and microphone recording - Arc",
                "meet",
                "Arc",
                &[],
                at
            ),
            "Design review"
        );
        assert_eq!(
            super::saved_meeting_title("Q4 planning", "teams", "Microsoft Teams", &[], at),
            "Q4 planning"
        );
    }

    #[test]
    fn saved_meeting_metadata_does_not_create_phrase_matched_action_items() {
        let output = extract_summary_metadata(&[turn("Sam", "I will send the proposal tomorrow.")], "Project call");
        assert!(output.action_items.is_empty());
        assert_eq!(output.title, "Project call");
        assert!(!output.summary.is_empty());
    }

    #[test]
    fn heuristics_on_empty_meeting() {
        let out = extract_summary_heuristics(&[], "Call");
        assert_eq!(out.title, "Call");
        assert_eq!(out.category, "General");
        assert!(out.action_items.is_empty());
        assert_eq!(out.summary.len(), 1);
    }
}
