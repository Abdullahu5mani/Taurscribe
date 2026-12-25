use super::*;
use crate::meetings::diarization::DiarizedTurn;

#[test]
fn active_continuation_survives_original_window() {
    let p = Pending {
        meeting_id: 1,
        call_key: "meet|chrome|abc".into(),
        wav: PathBuf::from("/nonexistent/taurscribe-test.wav"),
        ended_at: 100,
        duration_ms: 1_000,
    };
    assert!(!should_discard(&p, true, 1_000, 10));
    assert!(should_discard(&p, false, 1_000, 10));
}

#[test]
fn a_kept_recording_claimed_by_a_rejoin_is_not_replaced_by_another_call() {
    let kept = Pending {
        meeting_id: 1,
        call_key: "meet|chrome|abc".into(),
        wav: PathBuf::from("/nonexistent/taurscribe-test.wav"),
        ended_at: 100,
        duration_ms: 1_000,
    };
    assert!(
        !may_replace(Some(&kept), 2, true),
        "another call's meeting deleted the claimed recording"
    );
    assert!(may_replace(Some(&kept), 2, false));
    assert!(
        may_replace(Some(&kept), 1, true),
        "the continued meeting itself updates it"
    );
    assert!(may_replace(None, 2, false));
}

fn info(url: &str, title: &str) -> MeetingInfo {
    MeetingInfo {
        pid: 1,
        app_name: "Google Chrome".into(),
        title: title.into(),
        url: url.into(),
        platform: "meet".into(),
        confidence: 90,
        should_record: true,
        is_using_mic: true,
        is_playing_audio: true,
    }
}

#[test]
fn same_call_by_link_then_title() {
    let a = call_key(Some(&info("https://meet.google.com/abc-defg-hij", "Standup"))).unwrap();
    let b = call_key(Some(&info("https://meet.google.com/abc-defg-hij", "Standup (2)"))).unwrap();
    assert_eq!(a, b, "the link identifies the call; the title can change");
    assert_ne!(
        a,
        call_key(Some(&info("https://meet.google.com/xyz", "Standup"))).unwrap()
    );
    assert!(call_key(Some(&info("", ""))).is_none());
    assert!(call_key(None).is_none());
}

#[test]
fn opaque_room_ids_keep_their_case() {
    let mut first = info("https://teams.microsoft.com/l/meetup-join/19%3Ameeting_AbCd", "Meeting");
    first.platform = "teams".into();
    let mut second = first.clone();
    second.url = first.url.replace("AbCd", "aBcD");
    assert_ne!(call_key(Some(&first)), call_key(Some(&second)));
    second.url = first
        .url
        .replace("https://teams.microsoft.com", "HTTPS://TEAMS.MICROSOFT.COM");
    assert_eq!(call_key(Some(&first)), call_key(Some(&second)));
}

#[test]
fn generic_titles_and_app_entry_urls_do_not_identify_a_call() {
    for title in ["Zoom Meeting", "Meeting", "Call", "Microsoft Teams"] {
        assert_eq!(call_key(Some(&info("", title))), None);
    }
    let mut teams = info("https://teams.microsoft.com/v2/", "Team chat");
    teams.platform = "teams".into();
    assert_eq!(call_key(Some(&teams)), None);
    let first = info("", "Design review");
    let mut second = first.clone();
    second.pid += 1;
    assert_ne!(call_key(Some(&first)), call_key(Some(&second)));
    assert_eq!(call_key(Some(&first)), call_key(Some(&first)));
}

#[test]
fn joins_with_a_gap() {
    let d = std::env::temp_dir().join(format!("ts_join_{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 1000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    for (name, v, n) in [("a.wav", 0.5f32, 300), ("b.wav", -0.5, 200)] {
        let mut w = hound::WavWriter::create(d.join(name), spec).unwrap();
        for _ in 0..n * 2 {
            w.write_sample(v).unwrap();
        }
        w.finalize().unwrap();
    }
    join_wavs(&d.join("a.wav"), &d.join("b.wav"), &d.join("ab.wav")).unwrap();
    let r = hound::WavReader::open(d.join("ab.wav")).unwrap();
    assert_eq!(r.duration(), 300 + 1000 + 200);
    let samples = r.into_samples::<f32>().collect::<Result<Vec<_>, _>>().unwrap();
    assert!(samples[..600].iter().all(|&s| s == 0.5));
    assert!(samples[600..2600].iter().all(|&s| s == 0.0));
    assert!(samples[2600..].iter().all(|&s| s == -0.5));
    std::fs::remove_dir_all(&d).ok();
}

#[test]
fn continuation_preserves_integer_pcm_channels_and_source_files_exactly() {
    let d = std::env::temp_dir().join(format!("ts_join_pcm_{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    for bits in [16, 24, 32] {
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 8000,
            bits_per_sample: bits,
            sample_format: hound::SampleFormat::Int,
        };
        let a = d.join(format!("a-{bits}.wav"));
        let b = d.join(format!("b-{bits}.wav"));
        let out = d.join(format!("out-{bits}.wav"));
        let first = [1i32, -2, 300, -400, 32767, -32768];
        let second = [-900i32, 1000, -1500, 2000];
        for (path, values) in [(&a, first.as_slice()), (&b, second.as_slice())] {
            let mut w = hound::WavWriter::create(path, spec).unwrap();
            for &sample in values {
                w.write_sample(sample).unwrap();
            }
            w.finalize().unwrap();
        }
        let original_a = std::fs::read(&a).unwrap();
        let original_b = std::fs::read(&b).unwrap();
        join_wavs(&a, &b, &out).unwrap();
        let mut reader = hound::WavReader::open(out).unwrap();
        assert_eq!(reader.spec(), spec);
        let samples = reader.samples::<i32>().collect::<Result<Vec<_>, _>>().unwrap();
        assert_eq!(&samples[..first.len()], &first);
        let gap = (8000.0 * GAP_SECONDS) as usize * 2;
        assert!(samples[first.len()..first.len() + gap].iter().all(|&s| s == 0));
        assert_eq!(&samples[first.len() + gap..], &second);
        assert_eq!(std::fs::read(a).unwrap(), original_a);
        assert_eq!(std::fs::read(b).unwrap(), original_b);
    }
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn mismatched_continuations_preserve_existing_output_and_both_inputs() {
    let d = std::env::temp_dir().join(format!("ts_join_mismatch_{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let a = d.join("a.wav");
    let b = d.join("b.wav");
    let out = d.join("out.wav");
    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: 8000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    for mismatch in [
        hound::WavSpec { channels: 1, ..spec },
        hound::WavSpec {
            sample_rate: 16000,
            ..spec
        },
        hound::WavSpec {
            bits_per_sample: 24,
            ..spec
        },
    ] {
        for (path, format) in [(&a, spec), (&b, mismatch)] {
            let mut w = hound::WavWriter::create(path, format).unwrap();
            for _ in 0..format.channels {
                w.write_sample(100i32).unwrap();
            }
            w.finalize().unwrap();
        }
        std::fs::write(&out, b"existing playback").unwrap();
        let original_a = std::fs::read(&a).unwrap();
        let original_b = std::fs::read(&b).unwrap();
        assert!(join_wavs(&a, &b, &out).unwrap_err().contains("recordings differ"));
        assert_eq!(std::fs::read(&out).unwrap(), b"existing playback");
        assert_eq!(std::fs::read(&a).unwrap(), original_a);
        assert_eq!(std::fs::read(&b).unwrap(), original_b);
    }
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn a_float_first_part_joins_a_16_bit_second_part_converted() {
    let d = std::env::temp_dir().join(format!("ts_join_mixed_{:032x}", rand::random::<u128>()));
    std::fs::create_dir_all(&d).unwrap();
    let float = hound::WavSpec {
        channels: 2,
        sample_rate: 8000,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let pcm = crate::dictation::commands::recording::recording_spec(2, 8000);
    let (a, b, out) = (d.join("a.wav"), d.join("b.wav"), d.join("out.wav"));
    let mut w = hound::WavWriter::create(&a, float).unwrap();
    for v in [0.5f32, -0.5, 1.5, -1.0] {
        w.write_sample(v).unwrap();
    }
    w.finalize().unwrap();
    let mut w = hound::WavWriter::create(&b, pcm).unwrap();
    for v in [100i16, -100] {
        w.write_sample(v).unwrap();
    }
    w.finalize().unwrap();
    join_wavs(&a, &b, &out).unwrap();
    let mut reader = hound::WavReader::open(&out).unwrap();
    assert_eq!(reader.spec(), pcm);
    let samples = reader.samples::<i16>().collect::<Result<Vec<_>, _>>().unwrap();
    assert_eq!(&samples[..4], &[16384, -16384, 32767, -32767]);
    assert_eq!(&samples[samples.len() - 2..], &[100, -100]);
    // The other way round is not a recording this app makes.
    assert!(join_wavs(&b, &a, &out).unwrap_err().contains("recordings differ"));
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn names_carry_over_by_overlap() {
    let t = |id: &str, name: &str, s: u64, e: u64| DiarizedTurn {
        speaker_id: id.into(),
        speaker_name: name.into(),
        start_ms: s,
        end_ms: e,
        channel: 1,
        text: String::new(),
        snippet_path: None,
        candidate_snippets: vec![],
        current_snippet_idx: 0,
    };
    let old: Vec<crate::meetings::commands::meetings::StoredTurn> = vec![
        ("person_bob".into(), "Bob".into(), 0, 5000, 1, None, None),
        ("speaker_remote_2".into(), "Speaker 2".into(), 5000, 9000, 1, None, None),
    ];
    let mut turns = vec![
        t("speaker_remote_1", "Speaker 1", 0, 5000),
        t("speaker_remote_2", "Speaker 2", 5000, 9000),
        t("speaker_remote_1", "Speaker 1", 12000, 15000),
    ];
    carry_names(&mut turns, &old, 10_000);
    assert_eq!(turns[0].speaker_name, "Bob");
    assert_eq!(turns[2].speaker_id, "person_bob", "Bob's later turns follow");
    assert_eq!(turns[1].speaker_name, "Speaker 2", "unnamed speakers are left alone");
}

/// Dana is recognised from the vault in both parts. Someone else who spoke over
/// the end of one of Dana's sentences was given Dana's name, and Dana's id.
#[test]
fn a_rejoined_calls_second_speaker_does_not_take_a_recognised_persons_name() {
    let t = |id: &str, name: &str, s: u64, e: u64| DiarizedTurn {
        speaker_id: id.into(),
        speaker_name: name.into(),
        start_ms: s,
        end_ms: e,
        channel: 1,
        text: String::new(),
        snippet_path: None,
        candidate_snippets: vec![],
        current_snippet_idx: 0,
    };
    let old: Vec<crate::meetings::commands::meetings::StoredTurn> =
        vec![("person_dana".into(), "Dana".into(), 0, 10_000, 1, None, None)];
    let mut turns = vec![
        t("person_dana", "Dana", 0, 10_000),
        t("speaker_remote_1", "Speaker 1", 9_800, 20_000),
    ];
    carry_names(&mut turns, &old, 30_000);
    assert_eq!(
        (turns[1].speaker_id.as_str(), turns[1].speaker_name.as_str()),
        ("speaker_remote_1", "Speaker 1")
    );
    assert_eq!(turns[0].speaker_name, "Dana");
}

/// The detector names a call without a title ("Slack huddle"). Two such calls
/// in a row were taken for one and joined into a single meeting.
#[test]
fn calls_without_a_title_of_their_own_are_never_joined() {
    for title in [
        "Zoom meeting",
        "Microsoft Teams call",
        "Slack huddle",
        "Discord call",
        "Webex meeting",
        " slack huddle ",
    ] {
        assert_eq!(call_key(Some(&info("", title))), None, "{title}");
    }
    assert!(call_key(Some(&info("", "Slack huddle in #design"))).is_some());
}

#[test]
fn equal_overlaps_pick_the_same_name_every_time() {
    let t = |id: &str, s: u64, e: u64| DiarizedTurn {
        speaker_id: id.into(),
        speaker_name: "Speaker 1".into(),
        start_ms: s,
        end_ms: e,
        channel: 1,
        text: String::new(),
        snippet_path: None,
        candidate_snippets: vec![],
        current_snippet_idx: 0,
    };
    // The new caller overlaps Ann and Bob by exactly the same amount.
    let old: Vec<crate::meetings::commands::meetings::StoredTurn> = vec![
        ("person_bob".into(), "Bob".into(), 1000, 2000, 1, None, None),
        ("person_ann".into(), "Ann".into(), 0, 1000, 1, None, None),
    ];
    // Each run builds fresh HashMaps with new random seeds; the result
    // used to follow their iteration order.
    for _ in 0..50 {
        let mut turns = vec![t("speaker_remote_1", 0, 2000)];
        carry_names(&mut turns, &old, 5_000);
        assert_eq!(turns[0].speaker_name, "Ann");
        assert_eq!(turns[0].speaker_id, "person_ann");
    }
}

fn heard(id: &str, name: &str, start_s: u64, end_s: u64) -> DiarizedTurn {
    DiarizedTurn {
        speaker_id: id.into(),
        speaker_name: name.into(),
        start_ms: start_s * 1000,
        end_ms: end_s * 1000,
        channel: 1,
        text: "words".into(),
        snippet_path: None,
        candidate_snippets: Vec::new(),
        current_snippet_idx: 0,
    }
}

fn kept(id: &str, name: &str, start_s: i64, end_s: i64) -> crate::meetings::commands::meetings::StoredTurn {
    (id.into(), name.into(), start_s * 1000, end_s * 1000, 1, None, None)
}

/// The user fixed one short line, then rejoined the call, and the separator
/// heard that line as one of the other callers again.
#[test]
fn rejoining_does_not_rename_a_whole_speaker_after_one_line() {
    for (id, name) in [("manual_1_a", "Carol"), ("background", "Background")] {
        let old = [
            kept("speaker_remote_1", "Speaker 1", 0, 60),
            kept(id, name, 61, 63),
            kept("speaker_remote_2", "Speaker 2", 64, 120),
        ];
        let mut new = vec![
            heard("speaker_remote_1", "Speaker 1", 0, 60),
            heard("speaker_remote_1", "Speaker 1", 61, 63),
            heard("speaker_remote_2", "Speaker 2", 64, 120),
            heard("speaker_remote_1", "Speaker 1", 125, 180),
        ];
        crate::meetings::meeting_continuation::carry_names(&mut new, &old, 121_000);
        let names: Vec<&str> = new.iter().map(|t| t.speaker_name.as_str()).collect();
        assert_eq!(names, ["Speaker 1", "Speaker 1", "Speaker 2", "Speaker 1"]);
    }
}

/// The separator's edges move between runs: a name still follows the speaker
/// whose speech is mostly the named one's.
#[test]
fn a_name_follows_a_speaker_who_is_mostly_the_named_one() {
    let old = [
        kept("speaker_remote_1", "Dana", 0, 40),
        kept("speaker_remote_2", "Speaker 2", 40, 60),
    ];
    let mut new = vec![
        heard("speaker_remote_2", "Speaker 2", 0, 45),
        heard("speaker_remote_1", "Speaker 1", 45, 60),
    ];
    crate::meetings::meeting_continuation::carry_names(&mut new, &old, 61_000);
    let names: Vec<&str> = new.iter().map(|t| t.speaker_name.as_str()).collect();
    assert_eq!(names, ["Dana", "Speaker 1"]);
}

/// Only the same call, soon enough after it ended, is joined onto a meeting.
#[test]
fn only_the_same_call_within_the_window_is_joined() {
    let wav = std::env::temp_dir().join(format!("taurscribe-kept-{:016x}.wav", rand::random::<u64>()));
    std::fs::write(&wav, b"kept").unwrap();
    let kept = Pending {
        meeting_id: 1,
        call_key: "meet|abc".into(),
        wav: wav.clone(),
        ended_at: 1_000,
        duration_ms: 60_000,
    };
    assert!(continues(&kept, "meet|abc", 1_000 + 10 * 60, false, 10));
    assert!(!continues(&kept, "meet|other", 1_001, false, 10), "another call");
    assert!(
        !continues(&kept, "meet|abc", 1_000 + 10 * 60 + 1, false, 10),
        "too late"
    );
    // Claimed when the recording began, however long it waited since.
    assert!(continues(&kept, "meet|abc", 1_000 + 3_600, true, 10));
    assert!(!continues(&kept, "meet|other", 1_001, true, 10));
    std::fs::remove_file(&wav).unwrap();
    assert!(!continues(&kept, "meet|abc", 1_001, false, 10), "nothing to join onto");
}

mod relocated_continuation_tests {
    use super::super::*;
    #[test]
    fn relocated_metadata_resolves_the_kept_wav_in_its_current_directory() {
        let root = std::env::temp_dir().join(format!("taurscribe-relocated-{:016x}", rand::random::<u64>()));
        let directory = root.join("new/continuation");
        std::fs::create_dir_all(&directory).unwrap();
        let pending = Pending {
            meeting_id: 42,
            call_key: "call".into(),
            wav: root.join("old/continuation/meeting_42.wav"),
            ended_at: now(),
            duration_ms: 1000,
        };
        std::fs::write(directory.join("pending.json"), serde_json::to_vec(&pending).unwrap()).unwrap();
        std::fs::write(directory.join("meeting_42.wav"), b"retained stereo recording").unwrap();
        let relocated = load_in(&directory).unwrap();
        assert_eq!(relocated.wav, directory.join("meeting_42.wav"));
        assert!(!should_discard(&relocated, false, now(), 10));
        std::fs::remove_dir_all(root).unwrap();
    }
}

mod lifecycle_regression_tests {
    use super::super::*;
    use crate::meetings::diarization::DiarizedTurn;

    fn caller(id: &str, start_ms: u64, end_ms: u64) -> DiarizedTurn {
        DiarizedTurn {
            speaker_id: id.into(),
            speaker_name: id.into(),
            start_ms,
            end_ms,
            channel: 1,
            text: "words".into(),
            snippet_path: None,
            candidate_snippets: Vec::new(),
            current_snippet_idx: 0,
        }
    }

    fn kept(directory: &Path, meeting_id: i64) -> PathBuf {
        let wav = directory.join(format!("meeting_{meeting_id}.wav"));
        std::fs::write(&wav, b"kept stereo recording").unwrap();
        let pending = Pending {
            meeting_id,
            call_key: "call".into(),
            wav: wav.clone(),
            ended_at: now(),
            duration_ms: 600_000,
        };
        std::fs::write(directory.join("pending.json"), serde_json::to_vec(&pending).unwrap()).unwrap();
        wav
    }

    /// A trimmed meeting forgets its kept recording, so a later continuation
    /// can't bring back the trimmed audio or carry names by stale times.
    #[test]
    fn forgetting_a_meeting_drops_only_its_own_kept_recording() {
        let directory = std::env::temp_dir()
            .join(format!("taurscribe-forget-{:016x}", rand::random::<u64>()))
            .join("continuation");
        std::fs::create_dir_all(&directory).unwrap();
        let wav = kept(&directory, 5);
        forget_meeting_in(&directory, 6);
        assert!(
            wav.exists() && load_in(&directory).is_some(),
            "another meeting's copy was dropped"
        );
        forget_meeting_in(&directory, 5);
        assert!(!wav.exists());
        assert!(load_in(&directory).is_none());
        std::fs::remove_dir_all(directory.parent().unwrap()).unwrap();
    }

    /// Part 2 started while part 1 was still processing, so there was nothing
    /// to claim at its start. When part 1 is saved it pins itself for part 2,
    /// and the window timer then leaves the kept recording alone.
    #[test]
    fn a_continuation_started_during_processing_keeps_the_recording_pinned() {
        let key = format!("meet|chrome|https://meet.google.com/{:016x}", rand::random::<u64>());
        let meeting_id = 900_000 + (rand::random::<u32>() % 100_000) as i64;
        let ended_at = 1_000_000; // part 1's recording ended
        let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
        in_flight().push(InFlight {
            token,
            call_key: key.clone(),
            started_at: ended_at + 60, // part 2 began a minute later
            claimed: None,
        });
        // A recording of another call, and one that began after the window.
        let other = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
        in_flight().push(InFlight {
            token: other,
            call_key: key.clone(),
            started_at: ended_at + 11 * 60,
            claimed: None,
        });
        claim_for_later_recordings(meeting_id, &key, ended_at, 10);
        let claimed = is_claimed(meeting_id);
        let late_claimed = in_flight().iter().any(|e| e.token == other && e.claimed.is_some());
        let p = Pending {
            meeting_id,
            call_key: key,
            wav: std::env::temp_dir().join("taurscribe-continuation-unused.wav"),
            ended_at,
            duration_ms: 1_800_000,
        };
        let discarded = should_discard(&p, claimed, ended_at + 10 * 60 + 5, 10);
        // Part 2 is processed and drops its entry: the pin goes with it.
        // (Not via ProcessingClaim's Drop, which also checks the app's real folder.)
        forget_in_flight(token);
        forget_in_flight(other);
        assert!(claimed, "part 2 did not pin the kept recording");
        assert!(!late_claimed, "a recording started after the window was pinned");
        assert!(!discarded);
        assert!(!is_claimed(meeting_id));
    }

    #[test]
    fn the_second_part_alone_is_timed_from_its_own_start() {
        // Part 1 is 60 s, then 1 s of gap: part 2 begins at 61 s.
        let turns = vec![
            caller("a", 0, 30_000),
            caller("b", 59_000, 62_000), // crosses the seam
            caller("c", 70_000, 80_000),
        ];
        let part2 = second_part_turns(&turns, 60_000);
        let times: Vec<_> = part2
            .iter()
            .map(|t| (t.speaker_id.as_str(), t.start_ms, t.end_ms))
            .collect();
        assert_eq!(times, [("b", 0, 1_000), ("c", 9_000, 19_000)]);
    }
}
