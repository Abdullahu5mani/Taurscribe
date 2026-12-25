use super::*;

#[test]
fn capture_reader_resamples_long_tracks_without_a_full_rate_copy() {
    let path = std::env::temp_dir().join(format!("bounded-meeting-{}.wav", rand::random::<u64>()));
    let mut writer = hound::WavWriter::create(
        &path,
        hound::WavSpec {
            channels: 2,
            sample_rate: 48000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )
    .unwrap();
    for n in 0..48000 * 12 {
        let value = (n as f32 * 0.05).sin() * 0.2;
        writer.write_sample(value).unwrap();
        writer.write_sample(-value).unwrap();
    }
    writer.finalize().unwrap();
    let (mic, callers, rate) = read_capture_channels(&path, false).unwrap();
    assert_eq!(rate, 16000);
    assert_eq!(mic.len(), 16000 * 12);
    assert_eq!(mic.len(), callers.len());
    assert!(mic.iter().zip(&callers).all(|(m, r)| (m + r).abs() < 1e-6));
    let mono = crate::audio::audio_decode::decode_audio_mono_16k(&path).unwrap();
    assert_eq!(mono.len(), mic.len());
    assert!(mono.iter().all(|s| s.abs() < 1e-6));
    std::fs::remove_file(path).unwrap();
}

#[test]
fn timed_words_in_diarization_gaps_are_preserved_without_guessing_a_speaker() {
    use crate::meetings::meeting_transcript::{TimedText, TimedTranscript};
    let dir = std::env::temp_dir().join(format!("import-gap-{}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    let samples = vec![0.2f32; 10 * 16000];
    let segment = |start_ms, end_ms, cluster_id| AudioTurnSegment {
        channel: 1,
        start_sample: start_ms as usize * 16,
        end_sample: end_ms as usize * 16,
        start_ms,
        end_ms,
        features: AcousticFeatures::default(),
        cluster_id,
    };
    let cached = TimedTranscript {
        text: "Hello there. Sounds good. Goodbye now.".into(),
        units: [
            (100, 1900, "Hello there."),
            (3500, 4300, "Sounds good."),
            (6100, 7900, "Goodbye now."),
        ]
        .into_iter()
        .map(|(start_ms, end_ms, text)| TimedText {
            start_ms,
            end_ms,
            text: text.into(),
        })
        .collect(),
    };
    let mut decode = |_: &[f32], _: u32| -> Result<String, String> { panic!("all words have safe timestamps") };
    let turns = align_turns(
        &TurnAlignment {
            mic_noise: &[],
            mic_turns: &[],
            remote_turns: &[segment(0, 2000, 0), segment(6000, 8000, 1)],
            remote_profiles: &[profile("Alice", vec![]), profile("Bob", vec![])],
            raw_transcript: &cached.text,
            snippets_dir: &dir,
            meeting_id: 1,
            mic_samples: &samples,
            sys_samples: &samples,
            sample_rate: 16000,
            two_channels: false,
            cached: Some(&cached),
        },
        Some(&mut decode),
    )
    .unwrap();
    assert_eq!(
        turns.iter().map(|t| t.text.as_str()).collect::<Vec<_>>().join(" "),
        cached.text
    );
    assert_eq!(turns[1].speaker_id, "speaker_unassigned");
    assert_eq!((turns[1].start_ms, turns[1].end_ms), (3500, 4300));
    assert!(turns[1].snippet_path.is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

fn profile(id: &str, embedding: Vec<f32>) -> SpeakerProfile {
    SpeakerProfile {
        speaker_id: id.to_string(),
        speaker_name: id.to_string(),
        channel: 1,
        features: AcousticFeatures::default(),
        embedding,
        turn_count: 1,
        total_duration_ms: 1000,
        snippet_path: None,
        candidate_snippets: Vec::new(),
    }
}

#[test]
fn room_padding_never_adds_a_neighboring_speaker() {
    let segment = |start_ms, end_ms, cluster_id| AudioTurnSegment {
        channel: 1,
        start_sample: start_ms as usize,
        end_sample: end_ms as usize,
        start_ms,
        end_ms,
        features: AcousticFeatures::default(),
        cluster_id,
    };
    let dir = std::env::temp_dir().join(format!("room-padding-{}", rand::random::<u64>()));
    let profiles = vec![profile("Alice", vec![]), profile("Bob", vec![])];
    let mut recognized = |audio: &[f32], _: u32| {
        let alice = audio.iter().any(|x| *x > 0.0);
        let bob = audio.iter().any(|x| *x < 0.0);
        Ok(match (alice, bob) {
            (true, false) => "Alice",
            (false, true) => "Bob",
            _ => "Alice Bob",
        }
        .into())
    };
    for duration in [800, 100] {
        let samples = [vec![0.2; duration], vec![-0.2; duration]].concat();
        let turns = align_turns(
            &TurnAlignment {
                mic_noise: &[],
                mic_turns: &[],
                remote_turns: &[
                    segment(0, duration as u64, 0),
                    segment(duration as u64, duration as u64 * 2, 1),
                ],
                remote_profiles: &profiles,
                raw_transcript: "",
                snippets_dir: &dir,
                meeting_id: 1,
                mic_samples: &samples,
                sys_samples: &samples,
                sample_rate: 1000,
                two_channels: false,
                cached: None,
            },
            Some(&mut recognized),
        )
        .unwrap();
        assert_eq!(
            turns.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(),
            vec!["Alice", "Bob"]
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn timestamped_import_reuses_clear_turns_and_decodes_crossing_boundaries() {
    use crate::meetings::meeting_transcript::{TimedText, TimedTranscript};
    let segment = |start_ms, end_ms, cluster_id| AudioTurnSegment {
        channel: 1,
        start_sample: start_ms as usize,
        end_sample: end_ms as usize,
        start_ms,
        end_ms,
        features: AcousticFeatures::default(),
        cluster_id,
    };
    let turns = [segment(0, 1000, 0), segment(1000, 2000, 1)];
    let profiles = [profile("Alice", vec![]), profile("Bob", vec![])];
    let samples = vec![0.2; 2000];
    let dir = std::env::temp_dir().join(format!("timestamp-reuse-{}", rand::random::<u64>()));
    let mut calls = 0;
    let cached = TimedTranscript {
        text: "Hello goodbye".into(),
        units: vec![
            TimedText {
                start_ms: 100,
                end_ms: 500,
                text: "Hello".into(),
            },
            TimedText {
                start_ms: 1100,
                end_ms: 1500,
                text: "goodbye".into(),
            },
        ],
    };
    let mut transcribe = |_: &[f32], _: u32| {
        calls += 1;
        Ok("fallback".into())
    };
    let result = align_turns(
        &TurnAlignment {
            mic_noise: &[],
            mic_turns: &[],
            remote_turns: &turns,
            remote_profiles: &profiles,
            raw_transcript: "",
            snippets_dir: &dir,
            meeting_id: 1,
            mic_samples: &samples,
            sys_samples: &samples,
            sample_rate: 1000,
            two_channels: false,
            cached: Some(&cached),
        },
        Some(&mut transcribe),
    )
    .unwrap();
    assert_eq!(calls, 0);
    assert_eq!(
        result.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(),
        vec!["Hello", "Goodbye"]
    );
    let mut crossing = cached.clone();
    crossing.units[0].end_ms = 1050;
    let mut transcribe = |_: &[f32], _: u32| {
        calls += 1;
        Ok("fallback".into())
    };
    let result = align_turns(
        &TurnAlignment {
            mic_noise: &[],
            mic_turns: &[],
            remote_turns: &turns,
            remote_profiles: &profiles,
            raw_transcript: "",
            snippets_dir: &dir,
            meeting_id: 2,
            mic_samples: &samples,
            sys_samples: &samples,
            sample_rate: 1000,
            two_channels: false,
            cached: Some(&crossing),
        },
        Some(&mut transcribe),
    )
    .unwrap();
    assert_eq!(calls, 2);
    assert!(result.iter().all(|t| t.text == "fallback"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn room_without_acoustic_turns_does_not_assume_the_user_spoke() {
    let turns = align_turns(
        &TurnAlignment {
            mic_noise: &[],
            mic_turns: &[],
            remote_turns: &[],
            remote_profiles: &[],
            raw_transcript: "unattributed speech",
            snippets_dir: Path::new("unused"),
            meeting_id: 1,
            mic_samples: &[],
            sys_samples: &[],
            sample_rate: 16_000,
            two_channels: false,
            cached: None,
        },
        None,
    )
    .unwrap();
    assert_eq!(turns[0].speaker_name, "Speaker 1");
    assert_eq!(turns[0].channel, 1);
}

#[test]
fn in_person_the_closest_voice_above_the_threshold_is_you() {
    let me = vec![1.0, 0.0, 0.0];
    let profiles = vec![
        profile("speaker_remote_1", vec![0.0, 1.0, 0.0]),
        profile("speaker_remote_2", vec![0.9, 0.3, 0.0]),
        profile("speaker_remote_3", vec![0.7, 0.7, 0.0]),
        profile("speaker_remote_4", Vec::new()),
    ];
    assert_eq!(find_you(&profiles, &me, 0.6), Some(1));
    // Nobody close enough: no one is labelled "You".
    assert_eq!(find_you(&profiles, &me, 0.99), None);
    assert_eq!(find_you(&profiles[..1], &me, 0.6), None);
}

#[test]
fn in_person_speakers_are_you_vault_names_and_speaker_1_to_n() {
    let mut profiles = vec![
        profile("speaker_remote_1", Vec::new()),
        profile("speaker_remote_2", Vec::new()),
        profile("vault_sarah", Vec::new()),
        profile("speaker_remote_4", Vec::new()),
    ];
    profiles[2].speaker_name = "Sarah".into();
    name_room_speakers(&mut profiles, Some(1));
    let names: Vec<(&str, &str)> = profiles
        .iter()
        .map(|p| (p.speaker_id.as_str(), p.speaker_name.as_str()))
        .collect();
    assert_eq!(
        names,
        [
            ("speaker_remote_1", "Speaker 1"),
            ("speaker_you", "You"),
            ("vault_sarah", "Sarah"),
            ("speaker_remote_2", "Speaker 2")
        ]
    );
    // Without a voiceprint everyone is numbered, even a single speaker.
    let mut solo = vec![profile("speaker_remote_1", Vec::new())];
    solo[0].speaker_name = "Remote Participant".into();
    name_room_speakers(&mut solo, None);
    assert_eq!(solo[0].speaker_name, "Speaker 1");
}

#[test]
fn direct_channel_reader_preserves_samples_and_reports_corruption() {
    for channels in [1u16, 2, 6] {
        for format in [hound::SampleFormat::Float, hound::SampleFormat::Int] {
            let path = std::env::temp_dir().join(format!("meeting-read-{}.wav", rand::random::<u64>()));
            let bits = if format == hound::SampleFormat::Float { 32 } else { 16 };
            let mut writer = hound::WavWriter::create(
                &path,
                hound::WavSpec {
                    channels,
                    sample_rate: 16000,
                    bits_per_sample: bits,
                    sample_format: format,
                },
            )
            .unwrap();
            for n in 0..101 {
                for c in 0..channels {
                    let value = n as i16 * 10 + c as i16;
                    if format == hound::SampleFormat::Float {
                        writer.write_sample(value as f32 / 32768.0).unwrap();
                    } else {
                        writer.write_sample(value).unwrap();
                    }
                }
            }
            writer.finalize().unwrap();
            let (mic, remote, rate) = read_capture_channels(&path, false).unwrap();
            assert_eq!(rate, 16000);
            assert_eq!(mic, (0..101).map(|n| n as f32 * 10.0 / 32768.0).collect::<Vec<_>>());
            if channels == 1 {
                assert!(remote.is_empty());
            } else {
                assert_eq!(
                    remote,
                    (0..101).map(|n| (n * 10 + 1) as f32 / 32768.0).collect::<Vec<_>>()
                );
            }
            let (room, unused, _) = read_capture_channels(&path, true).unwrap();
            assert!(unused.is_empty());
            assert_eq!(room.len(), 101);
            for (n, sample) in room.iter().enumerate() {
                let expected = (n as f32 * 10.0 + (channels - 1) as f32 / 2.0) / 32768.0;
                assert!((sample - expected).abs() < 1e-7, "every native mic channel contributes");
            }
            let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            let len = file.metadata().unwrap().len();
            file.set_len(len - 1).unwrap();
            assert!(
                read_capture_channels(&path, false).is_err(),
                "corrupt sample cannot shift channel alignment"
            );
            assert!(read_capture_channels(&path, true).is_err());
            let _ = std::fs::remove_file(path);
        }
    }
}

#[test]
fn failed_middle_turn_cannot_become_a_completed_partial_meeting() {
    let segments: Vec<_> = (0..3)
        .map(|n| AudioTurnSegment {
            channel: 0,
            start_sample: n * 48000,
            end_sample: n * 48000 + 16000,
            start_ms: n as u64 * 3000,
            end_ms: n as u64 * 3000 + 1000,
            features: AcousticFeatures::default(),
            cluster_id: 0,
        })
        .collect();
    let mut calls = 0;
    let mut transcribe = |_: &[f32], _: u32| {
        calls += 1;
        if calls == 2 {
            Err("native inference failed".into())
        } else {
            Ok("recognized turn".into())
        }
    };
    let dir = std::env::temp_dir().join(format!("turn-failure-{}", rand::random::<u64>()));
    let result = align_turns(
        &TurnAlignment {
            mic_noise: &[],
            mic_turns: &segments,
            remote_turns: &[],
            remote_profiles: &[],
            raw_transcript: "preview",
            snippets_dir: &dir,
            meeting_id: 1,
            mic_samples: &vec![0.1; 112000],
            sys_samples: &[],
            sample_rate: 16000,
            two_channels: true,
            cached: None,
        },
        Some(&mut transcribe),
    );
    let error = result.unwrap_err();
    assert!(error.contains("native inference failed"));
    assert!(error.contains("3000") && error.contains("4000"));
    assert_eq!(calls, 2, "stop at failed turn instead of dropping it");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn valid_empty_turn_is_not_an_inference_failure() {
    let seg = AudioTurnSegment {
        channel: 0,
        start_sample: 0,
        end_sample: 16000,
        start_ms: 0,
        end_ms: 1000,
        features: AcousticFeatures::default(),
        cluster_id: 0,
    };
    let mut transcribe = |_: &[f32], _: u32| Ok(String::new());
    let dir = std::env::temp_dir().join(format!("empty-turn-{}", rand::random::<u64>()));
    assert!(align_turns(
        &TurnAlignment {
            mic_noise: &[],
            mic_turns: &[seg],
            remote_turns: &[],
            remote_profiles: &[],
            raw_transcript: "",
            snippets_dir: &dir,
            meeting_id: 1,
            mic_samples: &vec![0.0; 16000],
            sys_samples: &[],
            sample_rate: 16000,
            two_channels: true,
            cached: None
        },
        Some(&mut transcribe)
    )
    .is_ok());
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn test_extract_acoustic_features_synthetic() {
    let sample_rate = 48000;
    let mut sine = vec![0.0_f32; 48000]; // 1s sine at 440 Hz
    for (i, s) in sine.iter_mut().enumerate() {
        *s = (2.0 * std::f32::consts::PI * 440.0 * (i as f32) / (sample_rate as f32)).sin() * 0.5;
    }

    let feat = extract_acoustic_features(&sine, sample_rate);
    assert!(feat.energy_rms > 0.3);
    assert!(feat.zero_crossing_rate > 0.01);
    assert!(feat.spectral_centroid > 200.0);
}

#[test]
fn test_detect_channel_speech_segments() {
    let sample_rate = 48000;
    let mut audio = vec![0.0_f32; 48000 * 3]; // 3s total

    // Insert 1s of speech from 0.5s to 1.5s
    for (i, sample) in audio.iter_mut().enumerate().take(72000).skip(24000) {
        *sample = ((i as f32) * 0.05).sin() * 0.4;
    }

    let segments = detect_channel_speech_segments(&audio, sample_rate, 0, 0.05);
    assert!(!segments.is_empty());
    assert!(segments[0].start_ms >= 400 && segments[0].start_ms <= 600);
    assert!(segments[0].end_ms >= 1400);
}

#[test]
fn a_zero_sample_rate_does_not_divide_by_zero() {
    assert!(detect_channel_speech_segments(&[0.1; 1000], 0, 1, 0.05).is_empty());
    assert!(detect_channel_speech_segments(&[0.1; 1000], 24, 1, 0.05).is_empty());
}

#[test]
fn test_cluster_remote_turns() {
    let mut turns = vec![
        AudioTurnSegment {
            channel: 1,
            start_sample: 0,
            end_sample: 48000,
            start_ms: 0,
            end_ms: 1000,
            features: AcousticFeatures {
                energy_rms: 0.2,
                spectral_centroid: 1200.0,
                zero_crossing_rate: 0.04,
                pitch_proxy: 130.0,
            },
            cluster_id: 0,
        },
        AudioTurnSegment {
            channel: 1,
            start_sample: 96000,
            end_sample: 144000,
            start_ms: 2000,
            end_ms: 3000,
            features: AcousticFeatures {
                energy_rms: 0.22,
                spectral_centroid: 2800.0, // Significantly higher pitch/centroid
                zero_crossing_rate: 0.12,
                pitch_proxy: 240.0,
            },
            cluster_id: 0,
        },
    ];

    let profiles = cluster_remote_turns(&mut turns, 0.25);
    assert_eq!(profiles.len(), 2);
    assert_ne!(turns[0].cluster_id, turns[1].cluster_id);
}

#[test]
fn test_extract_3s_audio_snippet() {
    let sample_rate = 48000;
    let audio = vec![0.1_f32; 48000 * 5]; // 5 seconds
    let out_path = std::env::temp_dir().join("test_snippet_3s.wav");

    let res = extract_3s_audio_snippet(&audio, sample_rate, 1000, 2000, &out_path);
    assert!(res.is_ok());
    assert!(out_path.exists());

    let reader = hound::WavReader::open(&out_path).unwrap();
    assert_eq!(reader.spec().channels, 1);
    assert_eq!(reader.spec().sample_rate, 48000);
    assert_eq!(reader.duration(), 48000 * 3); // exactly 3 seconds

    let _ = std::fs::remove_file(&out_path);
}

#[test]
fn a_short_turn_snippet_does_not_play_the_next_speaker() {
    let sample_rate = 16_000;
    // This speaker says "yes" for 0.8 s; someone else talks right after.
    let mut audio = vec![0.5_f32; 16_000 * 5];
    audio[16_000 * 8 / 10..].fill(-0.5);
    let out_path = std::env::temp_dir().join(format!("test_snippet_isolated_{}.wav", std::process::id()));
    extract_3s_audio_snippet(&audio, sample_rate, 0, 800, &out_path).unwrap();
    let written: Vec<i16> = hound::WavReader::open(&out_path)
        .unwrap()
        .into_samples()
        .map(Result::unwrap)
        .collect();
    let _ = std::fs::remove_file(&out_path);
    assert_eq!(written.len(), 16_000 * 3);
    assert!(
        written[..16_000 * 8 / 10].iter().all(|&s| s > 0),
        "the turn itself is kept"
    );
    assert!(
        written.iter().all(|&s| s >= 0),
        "the next speaker leaked into this speaker's clip"
    );
}

#[test]
fn test_split_into_sentences() {
    let text = "Hello everyone! Welcome to the meeting. Can everyone hear me?";
    let sentences = split_into_sentences(text);
    assert_eq!(sentences.len(), 3);
    assert_eq!(sentences[0], "Hello everyone!");
    assert_eq!(sentences[1], "Welcome to the meeting.");
    assert_eq!(sentences[2], "Can everyone hear me?");
}

#[test]
fn test_align_transcript_to_turns_duration_weighted() {
    let mic_turns = vec![AudioTurnSegment {
        channel: 0,
        start_sample: 0,
        end_sample: 48000 * 6,
        start_ms: 0,
        end_ms: 6000, // 6 seconds long
        features: AcousticFeatures::default(),
        cluster_id: 0,
    }];

    let remote_turns = vec![AudioTurnSegment {
        channel: 1,
        start_sample: 48000 * 7,
        end_sample: 48000 * 9,
        start_ms: 7000,
        end_ms: 9000, // 2 seconds long
        features: AcousticFeatures::default(),
        cluster_id: 0,
    }];

    let profiles = vec![SpeakerProfile {
        speaker_id: "speaker_remote_1".to_string(),
        speaker_name: "Alice".to_string(),
        channel: 1,
        features: AcousticFeatures::default(),
        embedding: Vec::new(),
        turn_count: 1,
        total_duration_ms: 2000,
        snippet_path: None,
        candidate_snippets: Vec::new(),
    }];

    let raw_transcript = "We completed the architecture plan. All services are migrated. Sounds awesome!";
    let snippets_dir = std::env::temp_dir();
    let mic_dummy = vec![0.0_f32; 48000 * 10];
    let sys_dummy = vec![0.0_f32; 48000 * 10];

    let turns = align_turns(
        &TurnAlignment {
            mic_noise: &[],
            mic_turns: &mic_turns,
            remote_turns: &remote_turns,
            remote_profiles: &profiles,
            raw_transcript,
            snippets_dir: &snippets_dir,
            meeting_id: 999,
            mic_samples: &mic_dummy,
            sys_samples: &sys_dummy,
            sample_rate: 48000,
            two_channels: true,
            cached: None,
        },
        None,
    )
    .unwrap();

    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0].speaker_name, "You");
    assert!(turns[0].text.contains("architecture plan"));
    assert_eq!(turns[1].speaker_name, "Alice");
    assert!(turns[1].text.contains("awesome"));
}

#[test]
fn test_score_turn_purity_crosstalk_penalty() {
    let seg = AudioTurnSegment {
        channel: 1,
        start_sample: 0,
        end_sample: 48000 * 3,
        start_ms: 0,
        end_ms: 3000,
        features: AcousticFeatures::default(),
        cluster_id: 0,
    };

    let primary_audio = vec![0.1_f32; 48000 * 3];
    let clean_crosstalk = vec![0.0_f32; 48000 * 3];
    let loud_crosstalk = vec![0.2_f32; 48000 * 3]; // Loud user speaking over caller

    let clean_score = score_turn_purity(&seg, &primary_audio, &clean_crosstalk, 48000);
    let noisy_score = score_turn_purity(&seg, &primary_audio, &loud_crosstalk, 48000);

    assert!(clean_score > 0.6);
    assert!(noisy_score < clean_score);
    assert!(noisy_score < 0.45);
}

#[test]
fn test_unpunctuated_transcript_keeps_every_speaker() {
    let seg = |ch: u8, start: u64, end: u64| AudioTurnSegment {
        channel: ch,
        start_sample: 0,
        end_sample: 0,
        start_ms: start,
        end_ms: end,
        features: AcousticFeatures::default(),
        cluster_id: 0,
    };
    let mic = vec![seg(0, 0, 9_000)];
    let remote = vec![seg(1, 9_500, 29_000)];
    let profiles = cluster_remote_turns(&mut remote.clone(), 0.40);
    let text = "also a popular contrivance whereby love making may be suspended he hoped there would be stew for dinner turnips and carrots and bruised potatoes and fat mutton pieces to be ladled out in thick peppered flour fattened sauce";
    let dir = std::env::temp_dir().join(format!("taurscribe_align_{}", std::process::id()));
    let turns = align_turns(
        &TurnAlignment {
            mic_noise: &[],
            mic_turns: &mic,
            remote_turns: &remote,
            remote_profiles: &profiles,
            raw_transcript: text,
            snippets_dir: &dir,
            meeting_id: 1,
            mic_samples: &[],
            sys_samples: &[],
            sample_rate: 16_000,
            two_channels: true,
            cached: None,
        },
        None,
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        turns.iter().any(|t| t.channel == 0) && turns.iter().any(|t| t.channel == 1),
        "both speakers kept: {:?}",
        turns.iter().map(|t| (t.channel, t.text.len())).collect::<Vec<_>>()
    );
    let words: usize = turns.iter().map(|t| t.text.split_whitespace().count()).sum();
    assert_eq!(words, text.split_whitespace().count(), "no words lost");
}

#[test]
fn test_short_fragment_is_not_a_second_speaker() {
    let feat = |c: f32| AcousticFeatures {
        spectral_centroid: c,
        zero_crossing_rate: 0.1,
        pitch_proxy: 120.0,
        ..Default::default()
    };
    let seg = |start: u64, end: u64, c: f32| AudioTurnSegment {
        channel: 1,
        start_sample: 0,
        end_sample: 0,
        start_ms: start,
        end_ms: end,
        features: feat(c),
        cluster_id: 0,
    };
    // 6 s of one voice, then a 0.8 s burst that looks acoustically different.
    let mut segs = vec![
        seg(0, 3_000, 1500.0),
        seg(3_500, 6_500, 1520.0),
        seg(7_000, 7_800, 3400.0),
    ];
    let profiles = cluster_remote_turns(&mut segs, 0.40);
    assert_eq!(profiles.len(), 1);
    assert!(segs.iter().all(|s| s.cluster_id == 0));
    assert_eq!(profiles[0].speaker_name, "Remote Participant");
}

#[test]
fn test_quiet_caller_is_detected() {
    // 3 s of speech-like tone at -46 dBFS between silences: under the old
    // fixed 0.015 level this was dropped entirely.
    let sr = 48_000u32;
    let mut samples = vec![0.0f32; sr as usize];
    samples.extend((0..3 * sr as usize).map(|i| 0.007 * (i as f32 * 0.05).sin()));
    samples.extend(vec![0.0f32; sr as usize]);
    let segs = detect_channel_speech_segments(&samples, sr, 1, 0.015);
    let speech_ms: u64 = segs.iter().map(|s| s.end_ms - s.start_ms).sum();
    assert!(speech_ms >= 2_800, "detected {} ms of 3000", speech_ms);
    // Silence stays silence.
    assert!(detect_channel_speech_segments(&vec![0.0f32; 3 * sr as usize], sr, 1, 0.015).is_empty());
}

#[test]
fn test_voice_sample_path_follows_snippet_and_candidates() {
    let want = Path::new("/m/snippets/snippet_7_speaker_remote_1_voice.wav");
    assert_eq!(voice_sample_path("/m/snippets/snippet_7_speaker_remote_1.wav"), want);
    assert_eq!(
        voice_sample_path("/m/snippets/snippet_7_speaker_remote_1_cand_3.wav"),
        want
    );
}

#[test]
fn test_extract_candidate_snippets_ranking() {
    let sample_rate = 48000;
    let mut primary = vec![0.0_f32; 48000 * 15]; // 15 seconds
                                                 // Turn 1: 0..3s - low volume
    for sample in primary.iter_mut().take(48000 * 3) {
        *sample = 0.01;
    }
    // Turn 2: 5..8s - clear vocal speech
    primary[48000 * 5..48000 * 8].fill(0.15);

    let crosstalk = vec![0.0_f32; primary.len()];

    let turns = vec![
        AudioTurnSegment {
            channel: 1,
            start_sample: 0,
            end_sample: 48000 * 3,
            start_ms: 0,
            end_ms: 3000,
            features: AcousticFeatures::default(),
            cluster_id: 0,
        },
        AudioTurnSegment {
            channel: 1,
            start_sample: 48000 * 5,
            end_sample: 48000 * 8,
            start_ms: 5000,
            end_ms: 8000,
            features: AcousticFeatures::default(),
            cluster_id: 0,
        },
    ];

    let tmp_dir = std::env::temp_dir();
    let cands = extract_candidate_snippets(&primary, &crosstalk, &turns, sample_rate, &tmp_dir, "test_cand_rank", 2);

    assert!(!cands.is_empty());
    // Clean up
    for p in cands {
        let _ = std::fs::remove_file(p);
    }
}

#[test]
fn per_turn_transcription_uses_each_turns_own_channel() {
    // Mic channel is constant 0.1, call channel constant 0.3: the fake
    // transcriber reports which channel it was handed, so attribution is
    // checkable without an ASR model. The turns overlap in time (crosstalk).
    let rate = 16000u32;
    let mic = vec![0.1f32; rate as usize * 4];
    let sys = vec![0.3f32; rate as usize * 4];
    let seg = |channel: u8, start_ms: u64, end_ms: u64| AudioTurnSegment {
        channel,
        start_sample: (start_ms * rate as u64 / 1000) as usize,
        end_sample: (end_ms * rate as u64 / 1000) as usize,
        start_ms,
        end_ms,
        features: AcousticFeatures::default(),
        cluster_id: 0,
    };
    let mic_turns = vec![seg(0, 0, 2000)];
    let remote_turns = vec![seg(1, 1000, 3500)];
    let dir = std::env::temp_dir().join("taurscribe_per_turn_test");
    let _ = std::fs::create_dir_all(&dir);

    let mut calls = 0;
    let mut fake = |samples: &[f32], _rate: u32| -> Result<String, String> {
        calls += 1;
        let mean = samples.iter().sum::<f32>() / samples.len() as f32;
        Ok(if (mean - 0.1).abs() < 0.01 {
            "said on mic".into()
        } else {
            "said on call".into()
        })
    };
    let turns = align_turns(
        &TurnAlignment {
            mic_noise: &[],
            mic_turns: &mic_turns,
            remote_turns: &remote_turns,
            remote_profiles: &[],
            raw_transcript: "ignored when per-turn text exists",
            snippets_dir: &dir,
            meeting_id: 1,
            mic_samples: &mic,
            sys_samples: &sys,
            sample_rate: rate,
            two_channels: true,
            cached: None,
        },
        Some(&mut fake),
    )
    .unwrap();

    assert_eq!(calls, 2);
    assert_eq!(turns.len(), 2);
    assert_eq!((turns[0].channel, turns[0].text.as_str()), (0, "said on mic"));
    assert_eq!((turns[1].channel, turns[1].text.as_str()), (1, "said on call"));
}

#[test]
fn typing_on_your_microphone_is_not_a_turn_of_yours() {
    use crate::audio::denoise::tests::{jfk_16k, typing_16k};
    // 0–8 s typing, 10–21 s speech.
    let mut mic = typing_16k(8.0, 3);
    mic.extend(vec![0.0; 32_000]);
    mic.extend(jfk_16k());
    let detected = detect_channel_speech_segments(&mic, 16_000, 0, 0.015);
    assert!(
        detected.iter().any(|t| t.end_ms <= 8_100),
        "loudness alone calls the typing speech: {:?}",
        detected.iter().map(|t| (t.start_ms, t.end_ms)).collect::<Vec<_>>()
    );
    let (kept, noise) = keep_voiced_turns(detected, &mic, 16_000);
    assert!(
        kept.iter().all(|t| t.start_ms >= 8_000),
        "typing kept: {:?}",
        kept.iter().map(|t| (t.start_ms, t.end_ms)).collect::<Vec<_>>()
    );
    assert!(!kept.is_empty(), "the speech is kept");
    assert!(noise.iter().all(|&(_, end)| end <= 8_100) && !noise.is_empty());
}

#[test]
fn speech_recognition_noise_phrases_are_recognised() {
    for text in ["Thank you.", "thank you", "Thanks for watching!", "You", "Bye-bye."] {
        assert!(is_stock_phrase(text), "{text}");
    }
    for text in ["Thank you, Sarah.", "Thanks, that works", "Did you see it?"] {
        assert!(!is_stock_phrase(text), "{text}");
    }
}

#[test]
fn live_text_heard_over_typing_does_not_come_back_as_an_unassigned_turn() {
    use crate::meetings::meeting_transcript::{TimedText, TimedTranscript};
    let dir = std::env::temp_dir().join(format!("typing-noise-{}", rand::random::<u64>()));
    let samples = vec![0.0; 4_000];
    let cached = TimedTranscript {
        text: "Thank you.".into(),
        units: vec![TimedText {
            start_ms: 1_000,
            end_ms: 1_600,
            text: "Thank you.".into(),
        }],
    };
    let run = |noise: &[(u64, u64)]| {
        let mut transcribe = |_: &[f32], _: u32| Ok(String::new());
        align_turns(
            &TurnAlignment {
                mic_noise: noise,
                mic_turns: &[],
                remote_turns: &[],
                remote_profiles: &[],
                raw_transcript: "Thank you.",
                snippets_dir: &dir,
                meeting_id: 1,
                mic_samples: &samples,
                sys_samples: &samples,
                sample_rate: 1000,
                two_channels: true,
                cached: Some(&cached),
            },
            Some(&mut transcribe),
        )
        .unwrap()
    };
    assert!(
        run(&[]).iter().any(|t| t.speaker_id == "speaker_unassigned"),
        "without the noise span it is kept"
    );
    assert!(!run(&[(800, 2_000)])
        .iter()
        .any(|t| t.text.contains("Thank you") && t.speaker_id == "speaker_unassigned"));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn just_one_person_puts_every_turn_on_the_speaker_heard_longest() {
    let segment = |start_ms: u64, end_ms: u64, cluster_id| AudioTurnSegment {
        channel: 1,
        start_sample: start_ms as usize,
        end_sample: end_ms as usize,
        start_ms,
        end_ms,
        features: AcousticFeatures::default(),
        cluster_id,
    };
    let mut quiet = profile("speaker_2", vec![0.0, 1.0]);
    quiet.total_duration_ms = 400;
    let mut main = profile("speaker_1", vec![1.0, 0.0]);
    main.total_duration_ms = 9_000;
    main.turn_count = 3;
    let turns = vec![
        segment(0, 3_000, 1),
        segment(3_500, 3_900, 0),
        segment(4_000, 10_000, 1),
    ];
    let (turns, profiles) = as_one_speaker(turns, vec![quiet, main]);
    assert_eq!(profiles.len(), 1);
    assert_eq!(profiles[0].speaker_id, "speaker_1");
    assert_eq!((profiles[0].turn_count, profiles[0].total_duration_ms), (4, 9_400));
    assert!(turns.iter().all(|t| t.cluster_id == 0));
    // Times are untouched.
    assert_eq!(
        turns.iter().map(|t| (t.start_ms, t.end_ms)).collect::<Vec<_>>(),
        vec![(0, 3_000), (3_500, 3_900), (4_000, 10_000)]
    );
    // Nothing heard: nothing to merge.
    assert_eq!(as_one_speaker(Vec::new(), Vec::new()).1.len(), 0);
}

#[test]
fn a_short_turn_pooled_with_its_voice_keeps_that_speaker() {
    // The neural merge fixture: two long stretches of one voice, plus another
    // voice. Added here, three sub-second turns of the first voice. A per-turn
    // print never sees them. Pooling does, and they keep that speaker's id.
    // The other voice is two seconds, so the pooled pass still prints it and
    // leaves it alone.
    let turn = |speaker, start_ms, end_ms| crate::meetings::neural_diarizer::SpeakerTurn {
        speaker,
        start_ms,
        end_ms,
    };
    let turns = vec![
        turn(0, 0, 5_000),
        turn(1, 6_000, 11_000),
        turn(2, 12_000, 14_000),
        turn(3, 15_000, 15_700),
        turn(3, 17_000, 17_700),
        turn(3, 19_000, 19_700),
    ];
    let mut pcm = vec![0.1; 16_000 * 20];
    pcm[16_000 * 12..16_000 * 14].fill(0.8);
    let mut print = |p: &[f32]| Some(if p[0] > 0.5 { vec![0.0, 1.0] } else { vec![1.0, 0.0] });
    let merged = crate::meetings::diar_refine::merge_voices_with_hint(turns, &pcm, &mut print, None);
    let (out, _) = crate::meetings::diar_refine::refine(
        merged,
        &pcm,
        &mut print,
        &crate::meetings::diar_refine::RefineOptions::default(),
    );
    let speaker_at = |start: u64| out.iter().find(|t| t.start_ms == start).map(|t| t.speaker);
    assert_eq!(speaker_at(15_000), speaker_at(0), "{out:?}");
    assert_eq!(speaker_at(17_000), speaker_at(0), "{out:?}");
    assert_eq!(speaker_at(19_000), speaker_at(0), "{out:?}");
    assert_eq!(speaker_at(6_000), speaker_at(0), "{out:?}");
    assert_ne!(speaker_at(12_000), speaker_at(0), "{out:?}");
}

#[test]
fn an_import_with_one_person_has_one_speaker() {
    use crate::meetings::meeting_transcript::{TimedText, TimedTranscript};
    let dir = std::env::temp_dir().join(format!("import-one-person-{}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    let tone = |hz: f32, i: usize| (i as f32 * hz * std::f32::consts::TAU / 16000.0).sin() * 0.3;
    let samples: Vec<f32> = (0..16 * 16000)
        .map(|i| tone(if i < 8 * 16000 { 120.0 } else { 260.0 }, i))
        .collect();
    let cached = TimedTranscript {
        text: "Hello there. Goodbye now.".into(),
        units: [(500, 7000, "Hello there."), (8500, 15000, "Goodbye now.")]
            .map(|(start_ms, end_ms, text)| TimedText {
                start_ms,
                end_ms,
                text: text.into(),
            })
            .to_vec(),
    };
    let speaker = |start_ms: u64, end_ms: u64, speaker: usize| crate::meetings::neural_diarizer::SpeakerTurn {
        start_ms,
        end_ms,
        speaker,
    };
    let neural = Ok((vec![speaker(0, 8000, 0), speaker(8000, 16000, 1)], Vec::new()));
    let mut decode = |_: &[f32], _: u32| -> Result<String, String> { Ok("Hello".into()) };
    let turns = finish_room_import(
        &RoomRecording {
            samples: &samples,
            sample_rate: 16000,
            snippets_dir: &dir,
            stamp: 1,
            cached: &cached,
        },
        &mut decode,
        Some(1),
        Some(neural),
    )
    .unwrap();
    let speakers: std::collections::HashSet<_> = turns.iter().map(|t| t.speaker_id.as_str()).collect();
    assert_eq!(speakers.len(), 1, "{speakers:?}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn reused_import_text_is_tidied_and_spells_known_names() {
    use crate::app::lock::Recover as _;
    use crate::meetings::meeting_transcript::{TimedText, TimedTranscript};
    let _guard = crate::app::test_profile::app_db_lock().lock_or_recover();
    let conn = crate::meetings::commands::meetings::open_connection().unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO speaker_vault (id,name,created_at,sample_count,meeting_count,last_seen) VALUES ('p_reused','Abdullah','2026-12-21T00:00:00Z',0,0,'2026-12-21T00:00:00Z')",
        [],
    )
    .unwrap();
    let dir = std::env::temp_dir().join(format!("import-tidy-{}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir).unwrap();
    let samples = vec![0.2f32; 4 * 16000];
    let text = "thanks Abdulla , that works [music]";
    let cached = TimedTranscript {
        text: text.into(),
        units: vec![TimedText {
            start_ms: 100,
            end_ms: 3000,
            text: text.into(),
        }],
    };
    let mut decode = |_: &[f32], _: u32| -> Result<String, String> { panic!("the timed text is reused") };
    let turns = align_turns(
        &TurnAlignment {
            mic_noise: &[],
            mic_turns: &[],
            remote_turns: &[AudioTurnSegment {
                channel: 1,
                start_sample: 0,
                end_sample: samples.len(),
                start_ms: 0,
                end_ms: 4000,
                features: AcousticFeatures::default(),
                cluster_id: 0,
            }],
            remote_profiles: &[profile("Alice", vec![])],
            raw_transcript: &cached.text,
            snippets_dir: &dir,
            meeting_id: 1,
            mic_samples: &samples,
            sys_samples: &samples,
            sample_rate: 16000,
            two_channels: false,
            cached: Some(&cached),
        },
        Some(&mut decode),
    );
    conn.execute("DELETE FROM speaker_vault WHERE id='p_reused'", [])
        .unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(turns.unwrap()[0].text, "Thanks Abdullah, that works");
}

/// One chunk of an import with a time it cannot have, or no word times at all,
/// must not take the rescue of missed speech away from the rest of the meeting.
#[test]
fn speech_no_turn_covers_is_kept_when_another_chunk_has_bad_times() {
    use crate::meetings::meeting_transcript::{TimedText, TimedTranscript};
    let _db = crate::app::test_profile::app_db_lock()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let unit = |start_ms, end_ms, text: &str| TimedText {
        start_ms,
        end_ms,
        text: text.into(),
    };
    for (label, last_end, next_has_times) in [
        ("sound times", 30_900, true),
        ("ends past its chunk", 30_920, true),
        ("a later chunk has no word times", 30_900, false),
    ] {
        let mut cached = TimedTranscript::default();
        // Chunk 29.1-60.0 s: speech, then a remark at 45 s that no speaker turn covers.
        cached.append(
            TimedTranscript {
                text: "first. missed remark. later.".into(),
                units: vec![
                    unit(0, 9_000, "first."),
                    unit(15_900, 16_900, "missed remark."),
                    unit(22_000, last_end, "later."),
                ],
            },
            29_100,
        );
        cached.append(
            TimedTranscript {
                text: "next.".into(),
                units: next_has_times.then(|| unit(0, 4_000, "next.")).into_iter().collect(),
            },
            60_000,
        );
        let samples = vec![0.2f32; 16_000 * 92];
        let turn = |start_ms, end_ms, speaker| crate::meetings::neural_diarizer::SpeakerTurn {
            start_ms,
            end_ms,
            speaker,
        };
        let turns = vec![turn(29_100, 40_000, 0), turn(50_000, 92_000, 1)];
        let mut transcribe = |_: &[f32], _: u32| -> Result<String, String> { Ok("turn words".to_string()) };
        let dir = std::env::temp_dir().join(format!("import-chunks-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = finish_room_import(
            &RoomRecording {
                samples: &samples,
                sample_rate: 16_000,
                snippets_dir: &dir,
                stamp: 5,
                cached: &cached,
            },
            &mut transcribe,
            None,
            Some(Ok((turns, Vec::new()))),
        )
        .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            out.iter()
                .any(|t| t.speaker_id == "speaker_unassigned" && t.start_ms == 45_000),
            "{label}: the remark at 45 s is gone: {:?}",
            out.iter()
                .map(|t| (t.speaker_id.as_str(), t.start_ms, t.end_ms))
                .collect::<Vec<_>>()
        );
    }
}
