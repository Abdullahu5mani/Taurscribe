use super::*;

fn said(parsed: &ParsedTranscript) -> Vec<(&str, &str)> {
    parsed
        .turns
        .iter()
        .map(|t| (t.speaker_name.as_str(), t.text.as_str()))
        .collect()
}

fn times(parsed: &ParsedTranscript) -> Vec<(u64, u64)> {
    parsed.turns.iter().map(|t| (t.start_ms, t.end_ms)).collect()
}

fn assert_ordered(parsed: &ParsedTranscript) {
    for pair in parsed.turns.windows(2) {
        assert!(pair[0].start_ms <= pair[1].start_ms, "{:?}", times(parsed));
    }
    for turn in &parsed.turns {
        assert!(turn.end_ms > turn.start_ms, "{turn:?}");
        assert_eq!(turn.channel, 1);
        assert!(turn.snippet_path.is_none());
    }
}

#[test]
fn webvtt_with_voice_tags_merges_a_speakers_cues() {
    let text = "\u{feff}WEBVTT\r\nKind: captions\r\n\r\nNOTE written by Teams\r\n\r\n1\r\n00:00:01.000 --> 00:00:04.000\r\n<v Alice Smith>Hello everyone.</v>\r\n\r\n2\r\n00:00:04.500 --> 00:00:06.000\r\n<v Alice Smith>Let's start.</v>\r\n\r\n3\r\n00:00:06.000 --> 00:00:09.250 align:start\r\n<v Bob>Sounds <i>good</i> &amp; ready.</v>\r\n";
    let parsed = parse_transcript(text).unwrap();
    assert_eq!(parsed.format, TranscriptFormat::WebVtt);
    assert_eq!(
        said(&parsed),
        vec![
            ("Alice Smith", "Hello everyone. Let's start."),
            ("Bob", "Sounds good & ready.")
        ]
    );
    assert_eq!(times(&parsed), vec![(1_000, 6_000), (6_000, 9_250)]);
    assert_eq!(parsed.duration_ms, 9_250);
    assert_eq!(parsed.turns[0].speaker_id, "imported_1");
    assert_eq!(parsed.turns[1].speaker_id, "imported_2");
}

#[test]
fn names_written_last_first_are_speakers() {
    let vtt = "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\nSmith, John: hello\n\n00:00:03.000 --> 00:00:04.000\nDoe, Jane: hi\n\n00:00:05.000 --> 00:00:06.000\nSmith, John: bye\n";
    let parsed = parse_transcript(vtt).unwrap();
    assert_eq!(speaker_names(&parsed.turns), ["Smith, John", "Doe, Jane"]);
    assert_eq!(said(&parsed)[0], ("Smith, John", "hello"));
    let headings = parse_transcript("Smith, John  0:05\nhello\n\nvan Dyke, Anna M.  0:09\nhi\n").unwrap();
    assert_eq!(speaker_names(&headings.turns), ["Smith, John", "van Dyke, Anna M."]);
    for name in [
        "Yes, and then",
        "Monday, 3 March",
        "Well, okay",
        "Smith,John",
        "Smith, ",
        ", John",
        "A, B, C",
    ] {
        assert!(!looks_like_name(name), "{name}");
    }
}

#[test]
fn webvtt_with_name_prefixes_and_class_voice_tags() {
    let zoom = "WEBVTT\n\n1\n00:00:00.000 --> 00:00:02.000\nAlice: Hi Bob.\n\n2\n00:00:02.000 --> 00:00:05.000\nBob: Hi Alice, how are you?\n\n3\n00:00:05.000 --> 00:00:07.000\nAlice: Good.\n";
    let parsed = parse_transcript(zoom).unwrap();
    assert_eq!(
        said(&parsed),
        vec![
            ("Alice", "Hi Bob."),
            ("Bob", "Hi Alice, how are you?"),
            ("Alice", "Good.")
        ]
    );
    assert_eq!(parsed.turns[2].speaker_id, "imported_1");

    let classed = "WEBVTT\n\n00:01.000 --> 00:03.000\n<v.loud Carol>Quiet please\n";
    let parsed = parse_transcript(classed).unwrap();
    assert_eq!(said(&parsed), vec![("Carol", "Quiet please")]);
    assert_eq!(times(&parsed), vec![(1_000, 3_000)]);
}

#[test]
fn webvtt_cue_with_two_voices_splits_its_time() {
    let text = "WEBVTT\n\n00:00:00.000 --> 00:00:04.000\n<v Ann>one two three\n<v Ben>four\n";
    let parsed = parse_transcript(text).unwrap();
    assert_eq!(said(&parsed), vec![("Ann", "one two three"), ("Ben", "four")]);
    assert_eq!(times(&parsed), vec![(0, 3_000), (3_000, 4_000)]);
}

#[test]
fn srt_is_read_with_comma_milliseconds() {
    let text = "1\n00:00:01,000 --> 00:00:03,500\nDana: First line\nstill Dana\n\n2\n00:00:20,000 --> 00:00:22,000\nDana: After a long pause\n\n3\n00:00:22,000 --> 00:00:25,000\nEli: My turn\n";
    let parsed = parse_transcript(text).unwrap();
    assert_eq!(parsed.format, TranscriptFormat::Srt);
    // The 16.5 s pause keeps Dana's cues apart.
    assert_eq!(
        said(&parsed),
        vec![
            ("Dana", "First line still Dana"),
            ("Dana", "After a long pause"),
            ("Eli", "My turn")
        ]
    );
    assert_eq!(times(&parsed)[0], (1_000, 3_500));
    assert_eq!(parsed.turns[0].speaker_id, parsed.turns[1].speaker_id);
}

#[test]
fn captions_without_speakers_become_one_speaker_in_bounded_turns() {
    let mut text = String::from("WEBVTT\n\n");
    for i in 0..60u64 {
        text.push_str(&format!(
            "00:{:02}:{:02}.000 --> 00:{:02}:{:02}.500\nline {i}\n\n",
            i * 3 / 60,
            i * 3 % 60,
            i * 3 / 60,
            i * 3 % 60 + 2
        ));
    }
    let parsed = parse_transcript(&text).unwrap();
    assert!(parsed.turns.len() >= 2, "180 s of captions should not be one turn");
    assert!(parsed.turns.iter().all(|t| t.speaker_name == "Speaker 1"));
    assert_ordered(&parsed);
}

#[test]
fn otter_export_with_heading_lines_and_footer() {
    let text = "Weekly sync\nThu, Dec 3, 2026 10:00AM • 32:15\n\nAlice Smith  0:05\nGood morning, let's get going with the roadmap.\n\nBob Jones  0:12\nSure. I have two updates\nand a question.\n\nAlice Smith  1:02:03\nWrapping up.\n\nTranscribed by https://otter.ai\n";
    let parsed = parse_transcript(text).unwrap();
    assert_eq!(parsed.format, TranscriptFormat::Headings);
    assert_eq!(
        said(&parsed),
        vec![
            ("Alice Smith", "Good morning, let's get going with the roadmap."),
            ("Bob Jones", "Sure. I have two updates and a question."),
            ("Alice Smith", "Wrapping up."),
        ]
    );
    assert_eq!(parsed.turns[0].start_ms, 5_000);
    assert_eq!(parsed.turns[0].end_ms, 12_000);
    assert_eq!(parsed.turns[2].start_ms, 3_723_000);
    // Eight words then an hour of nothing: the turn isn't stretched across it.
    assert!(parsed.turns[1].end_ms < 60_000, "{:?}", times(&parsed));
    assert_ordered(&parsed);
}

#[test]
fn bracketed_name_and_parenthesised_time_headings() {
    let parsed = parse_transcript("[Alice] 10:15:32\nHello there\n[Bob] 10:15:40\nHi\n").unwrap();
    assert_eq!(said(&parsed), vec![("Alice", "Hello there"), ("Bob", "Hi")]);
    // A clock time is moved to start the meeting at zero.
    // Two words then a pause: the turn ends before the next one starts.
    assert_eq!(times(&parsed)[0], (0, 7_000));
    assert_eq!(parsed.turns[1].start_ms, 8_000);

    let parsed = parse_transcript("Alice (0:05)\nHello there\n\nBob (0:09)\nHi\n").unwrap();
    assert_eq!(said(&parsed), vec![("Alice", "Hello there"), ("Bob", "Hi")]);
    assert_eq!(parsed.turns[0].start_ms, 5_000);
}

#[test]
fn timestamped_chat_lines_in_several_styles() {
    for text in [
        "[00:01:02] Alice: Hello\n[00:01:10] Bob: Hi there\n",
        "00:01:02 Alice: Hello\n00:01:10 Bob: Hi there\n",
        "00:01:02 - Alice: Hello\n00:01:10 - Bob: Hi there\n",
        "Alice (00:01:02): Hello\nBob (00:01:10): Hi there\n",
        "Alice [1:02]: Hello\nBob [1:10]: Hi there\n",
    ] {
        let parsed = parse_transcript(text).unwrap();
        assert_eq!(parsed.format, TranscriptFormat::Timestamped, "{text}");
        assert_eq!(said(&parsed), vec![("Alice", "Hello"), ("Bob", "Hi there")], "{text}");
        assert_eq!(parsed.turns[0].start_ms, 62_000, "{text}");
        assert_eq!(parsed.turns[1].start_ms, 70_000, "{text}");
        assert_ordered(&parsed);
    }
}

#[test]
fn timestamped_lines_without_names_and_continuation_lines() {
    let parsed = parse_transcript("[00:00:01] first thing\n[00:00:04] second thing\nmore of the second\n").unwrap();
    assert_eq!(
        said(&parsed),
        vec![
            ("Speaker 1", "first thing"),
            ("Speaker 1", "second thing more of the second")
        ]
    );
    assert_eq!(times(&parsed)[0], (1_000, 4_000));
}

#[test]
fn speaker_lines_without_times_get_synthesised_times() {
    let text =
        "Alice: We should ship it on Friday if the tests pass.\nBob: Agreed.\nAlice: Great, I'll tell the team.\n";
    let parsed = parse_transcript(text).unwrap();
    assert_eq!(parsed.format, TranscriptFormat::SpeakerLines);
    assert_eq!(said(&parsed)[1], ("Bob", "Agreed."));
    // Ten words at 150 a minute is four seconds.
    assert_eq!(times(&parsed)[0], (0, 4_000));
    assert_eq!(times(&parsed)[1], (4_000, 5_000));
    assert_eq!(parsed.turns[2].start_ms, 5_000);
    assert_eq!(parsed.duration_ms, parsed.turns[2].end_ms);
    assert_ordered(&parsed);
}

#[test]
fn speaker_headings_without_times() {
    let parsed = parse_transcript("Alice:\nHello there\nhow are you\n\nBob:\nFine thanks\n").unwrap();
    assert_eq!(
        said(&parsed),
        vec![("Alice", "Hello there how are you"), ("Bob", "Fine thanks")]
    );
}

#[test]
fn two_speakers_once_each_still_count() {
    let parsed = parse_transcript("Alice: hi\nBob: hello\n").unwrap();
    assert_eq!(said(&parsed), vec![("Alice", "hi"), ("Bob", "hello")]);
}

#[test]
fn labels_that_are_not_people_stay_in_the_text() {
    let text = "Note: the budget is due.\n\nWe talked about hiring and the plan for next quarter.\n\nAgenda: review.\n";
    let parsed = parse_transcript(text).unwrap();
    assert_eq!(parsed.format, TranscriptFormat::Plain);
    assert!(parsed.turns.iter().all(|t| t.speaker_name == "Speaker 1"));
    assert_eq!(parsed.turns[0].text, "Note: the budget is due.");

    // One stray "word: text" among prose is not a speaker either.
    let parsed =
        parse_transcript("Reminder: bring snacks.\nThen we discussed the roadmap at length.\nAnd the launch.\n")
            .unwrap();
    assert_eq!(parsed.format, TranscriptFormat::Plain);
    assert_eq!(parsed.turns.len(), 1);
}

#[test]
fn sentences_and_urls_are_not_names() {
    assert!(!looks_like_name("So what I was thinking was"));
    assert!(!looks_like_name("Really?"));
    assert!(!looks_like_name("12"));
    assert!(looks_like_name("Dr. Jane Doe"));
    assert!(looks_like_name("Speaker 2"));
    assert!(looks_like_name("José García (Guest)"));
    // "See you at 10:30" once is a sentence, not a heading.
    let parsed = parse_transcript("We'll meet again.\nSee you at 10:30\nBye now.\n").unwrap();
    assert_eq!(parsed.format, TranscriptFormat::Plain);
    assert_eq!(parsed.turns.len(), 1);
    // A link is text, not "https" speaking.
    let parsed = parse_transcript("Alice: see https://example.com\nBob: thanks\nAlice: np\n").unwrap();
    assert_eq!(said(&parsed)[0], ("Alice", "see https://example.com"));
}

#[test]
fn plain_paragraphs_are_turns_of_one_speaker() {
    let parsed = parse_transcript("First paragraph\nwraps here.\n\n\nSecond paragraph.\n").unwrap();
    assert_eq!(parsed.format, TranscriptFormat::Plain);
    assert_eq!(
        said(&parsed),
        vec![
            ("Speaker 1", "First paragraph wraps here."),
            ("Speaker 1", "Second paragraph.")
        ]
    );
    assert_eq!(parsed.turns[0].speaker_id, parsed.turns[1].speaker_id);
    assert_ordered(&parsed);
}

#[test]
fn google_meet_style_time_markers_date_the_next_line() {
    let text = "Project kickoff - Transcript\n00:00:00\n\nAlice: Welcome all.\nBob: Thanks.\n00:05:00\n\nAlice: Five minutes in.\n";
    let parsed = parse_transcript(text).unwrap();
    assert_eq!(
        said(&parsed),
        vec![
            ("Alice", "Welcome all."),
            ("Bob", "Thanks."),
            ("Alice", "Five minutes in.")
        ]
    );
    assert_eq!(parsed.turns[0].start_ms, 0);
    assert_eq!(parsed.turns[2].start_ms, 300_000);
    assert_ordered(&parsed);
}

#[test]
fn speaker_names_match_regardless_of_case_and_keep_first_spelling() {
    let parsed = parse_transcript("alice: one\nBob: two\nALICE: three\n").unwrap();
    assert_eq!(parsed.turns[2].speaker_id, "imported_1");
    assert_eq!(parsed.turns[2].speaker_name, "alice");
    assert_eq!(speaker_names(&parsed.turns), vec!["alice", "Bob"]);
}

#[test]
fn empty_input_is_an_error() {
    for text in [
        "",
        "\u{feff}  \r\n\r\n",
        "WEBVTT\n\nNOTE nothing here\n",
        "Transcribed by https://otter.ai",
    ] {
        let error = parse_transcript(text).unwrap_err();
        assert!(error.contains("No transcript text"), "{text:?}: {error}");
    }
}

#[test]
fn times_parse_with_fractions() {
    assert_eq!(parse_time("00:00:01.5"), Some(1_500));
    assert_eq!(parse_time("00:00:01,250"), Some(1_250));
    assert_eq!(parse_time("1:02:03"), Some(3_723_000));
    assert_eq!(parse_time("0:0:7.25"), Some(7_250));
    assert_eq!(parse_time("12:34"), Some(754_000));
}

#[test]
fn teams_vtt_with_cue_ids_and_otter_unknown_speakers() {
    let teams = "WEBVTT\n\n6b3c9a2e-1f4d-4c2a-9e0b-1a2b3c4d5e6f/17-0\n00:00:03.120 --> 00:00:05.480\n<v Priya Patel>Can everyone hear me?</v>\n\n6b3c9a2e-1f4d-4c2a-9e0b-1a2b3c4d5e6f/18-0\n00:00:06.000 --> 00:00:07.000\n<v Sam Lee>Yes.</v>\n";
    let parsed = parse_transcript(teams).unwrap();
    assert_eq!(
        said(&parsed),
        vec![("Priya Patel", "Can everyone hear me?"), ("Sam Lee", "Yes.")]
    );

    let otter = "Unknown Speaker  0:00\nHello?\n\nSpeaker 2  0:03\nHi, yes.\n";
    let parsed = parse_transcript(otter).unwrap();
    assert_eq!(speaker_names(&parsed.turns), vec!["Unknown Speaker", "Speaker 2"]);
}

#[test]
fn odd_input_never_panics() {
    for text in [
        "-->",
        "00:00 --> ",
        "1\n99:99:99,999 --> 00:00:00,000\nx",
        "[]: :",
        "::::",
        "[0:00]",
        "0:00\n0:01\n",
        "a:\n:b",
        "<v >",
        "WEBVTT\n\n00:00.000 --> 00:01.000\n<v Ann>",
        "\u{feff}",
        "\0\0",
        "é: ü\né: ö",
        "[00:00:01.5555] x",
    ] {
        let _ = parse_transcript(text);
    }
}

#[test]
fn a_sentence_that_ends_with_a_time_stays_what_was_said() {
    for (text, expected) in [
        (
            "Alice Smith  0:05\nCan we move the review?\nLet's do it at 2:30\n\nBob  0:12\nSure.\n",
            "Can we move the review? Let's do it at 2:30",
        ),
        (
            "Alice Smith  0:05\nThe call starts at 10:00\nso join a bit early.\n\nBob  0:12\nSure.\n",
            "The call starts at 10:00 so join a bit early.",
        ),
        (
            "Alice Smith  0:05\nWe are free\nUntil Friday 10:00\n\nBob  0:12\nSure.\n",
            "We are free Until Friday 10:00",
        ),
    ] {
        let parsed = parse_transcript(text).unwrap();
        assert_eq!(said(&parsed), [("Alice Smith", expected), ("Bob", "Sure.")]);
    }
}

#[test]
fn headings_written_with_one_space_are_still_speakers() {
    let parsed = parse_transcript("Alice van der Berg 0:05\nHello.\nSpeaker 2 0:09\nHi.\n").unwrap();
    assert_eq!(said(&parsed), [("Alice van der Berg", "Hello."), ("Speaker 2", "Hi.")]);
    // A title on the line above doesn't make the first heading part of it.
    let parsed = parse_transcript("Weekly sync\nAlice Smith 0:05\nHello.\nBob d'Angelo 0:09\nHi.\n").unwrap();
    assert_eq!(speaker_names(&parsed.turns), ["Alice Smith", "Bob d'Angelo"]);
    // Two spaces mark a heading however the name is written.
    let parsed = parse_transcript("maria from sales  0:05\nHello.\n\nbob  0:09\nHi.\n").unwrap();
    assert_eq!(said(&parsed), [("maria from sales", "Hello."), ("bob", "Hi.")]);
}

#[test]
fn a_long_opening_paragraph_without_a_name_is_kept() {
    let intro = "Welcome everyone and thank you for joining on such short notice today because we have a lot to cover before the board meets on Friday and I want every one of these points written down.";
    let short = "Okay, let's get started with the budget review then.";
    for opening in [intro, short] {
        let text = format!("{opening}\n\nAlice: I will take the budget.\nBob: I will take hiring.\nAlice: Good.\n");
        let parsed = parse_transcript(&text).unwrap();
        assert_eq!(said(&parsed)[0], ("Speaker 1", opening));
    }
    // A title and a date are still left out.
    let parsed =
        parse_transcript("Weekly sync\nThu, 7 Nov 2026\n\nAlice: Morning.\nBob: Hi.\nAlice: Right.\n").unwrap();
    assert_eq!(said(&parsed)[0].0, "Alice");
}

#[test]
fn clock_times_that_cross_midnight_stay_in_order() {
    let text =
        "[23:58:10] Alice: Nearly midnight, last item.\n[23:59:40] Bob: Agreed.\n[00:01:05] Alice: Happy new year.\n";
    let parsed = parse_transcript(text).unwrap();
    assert_ordered(&parsed);
    let starts: Vec<u64> = times(&parsed).iter().map(|t| t.0).collect();
    assert_eq!(starts, [0, 90_000, 175_000]);
    assert!(parsed.duration_ms < 4 * 60 * 1000, "{}", parsed.duration_ms);
}
