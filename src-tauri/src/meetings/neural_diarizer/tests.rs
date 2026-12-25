#[test]
fn worker_refine_argument_round_trips_and_rejects_garbage() {
    assert_eq!(parse_refine_arg("refine:1:0"), Some((true, None)));
    assert_eq!(parse_refine_arg("refine:0:3"), Some((false, Some(3))));
    for bad in ["refine:2:0", "refine:1", "refine:1:x", "refine:1:0:9", "split:1:0", ""] {
        assert_eq!(parse_refine_arg(bad), None, "{bad}");
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn a_failed_speaker_worker_returns_an_error_without_terminating_the_app() {
    let result = super::isolated_diarization(
        std::path::Path::new("unused-model"),
        &[0.0; 160],
        std::path::Path::new("/usr/bin/false"),
        None,
    );
    assert!(result.unwrap_err().contains("Speaker separation worker stopped"));
}

use super::*;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn worker_audio_survives_the_file_exactly_and_bad_files_are_refused() {
    let dir = std::env::temp_dir().join(format!("taurscribe-pcm-{:032x}", rand::random::<u128>()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("audio.f32");
    let pcm: Vec<f32> = (0..BLOCK_SAMPLES + 3).map(|n| (n as f32 * 0.001).sin()).collect();
    write_pcm(&path, &pcm).unwrap();
    assert_eq!(read_pcm(&path).unwrap(), pcm);
    std::fs::write(&path, [0u8; 6]).unwrap();
    assert!(read_pcm(&path).unwrap_err().contains("alignment"));
    std::fs::write(&path, f32::NAN.to_le_bytes()).unwrap();
    assert!(read_pcm(&path).unwrap_err().contains("Invalid speaker audio sample"));
    let _ = std::fs::remove_dir_all(dir);
}

/// 16 kHz audio of `(voice, seconds)` parts separated by 0.5 s pauses;
/// each voice is a tone at its own pitch.
fn talk(parts: &[(usize, f32)]) -> (Vec<f32>, Vec<(u64, u64, usize)>) {
    let mut pcm = Vec::new();
    let mut spans = Vec::new();
    for &(voice, secs) in parts {
        pcm.extend(vec![0.0; 8_000]);
        let start = pcm.len() as u64 / 16;
        let hz = 150.0 + 90.0 * voice as f32;
        pcm.extend(
            (0..(secs * 16_000.0) as usize).map(|n| 0.3 * (n as f32 * hz * std::f32::consts::TAU / 16_000.0).sin()),
        );
        spans.push((start, pcm.len() as u64 / 16, voice));
    }
    pcm.extend(vec![0.0; 8_000]);
    (pcm, spans)
}

/// A stand-in voiceprint: which pitch the audio is, as a one-hot vector.
fn pitch_print(audio: &[f32]) -> Option<Vec<f32>> {
    let crossings = audio.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count() as f32;
    let hz = crossings * 16_000.0 / audio.len() as f32;
    let voice = ((hz - 150.0) / 90.0).round().clamp(0.0, 3.0) as usize;
    let mut e = vec![0.05; 4];
    e[voice] = 1.0;
    Some(e)
}

#[test]
fn a_turn_is_cut_at_its_pauses() {
    let (pcm, spans) = talk(&[(0, 2.0), (1, 3.0)]);
    let whole = SpeakerTurn {
        start_ms: spans[0].0,
        end_ms: spans[1].1,
        speaker: 0,
    };
    let pieces = pause_pieces(&pcm, &whole);
    assert_eq!(pieces.len(), 2, "{pieces:?}");
    for ((s, e), (ts, te, _)) in pieces.iter().zip(&spans) {
        assert!(s.abs_diff(*ts) <= 40 && e.abs_diff(*te) <= 40, "{s}-{e} vs {ts}-{te}");
    }
}

#[test]
fn two_voices_heard_as_one_speaker_are_split() {
    // The separator put voices 0 and 1 together as speaker 0; voice 2 is speaker 1.
    let (pcm, spans) = talk(&[(0, 4.0), (1, 3.0), (2, 3.0), (0, 3.0), (1, 4.0)]);
    let turns = vec![
        SpeakerTurn {
            start_ms: spans[0].0,
            end_ms: spans[1].1,
            speaker: 0,
        },
        SpeakerTurn {
            start_ms: spans[2].0,
            end_ms: spans[2].1,
            speaker: 1,
        },
        SpeakerTurn {
            start_ms: spans[3].0,
            end_ms: spans[4].1,
            speaker: 0,
        },
    ];
    let out = split_mixed_speakers(turns, &pcm, &mut pitch_print);
    let speakers: Vec<usize> = out.iter().map(|t| t.speaker).collect();
    assert_eq!(speakers, [0, 1, 2, 0, 1], "{out:?}");
}

#[test]
fn a_short_piece_follows_its_own_sentence_not_the_next_speaker() {
    // Voice 1 says a short phrase, pauses, then a long one; voice 0 answers
    // right after. The separator heard both as speaker 0.
    let (pcm, spans) = talk(&[(0, 4.0), (1, 1.2), (1, 3.0), (0, 3.5), (1, 3.0)]);
    let turns = vec![SpeakerTurn {
        start_ms: spans[0].0,
        end_ms: spans[4].1,
        speaker: 0,
    }];
    let out = split_mixed_speakers(turns, &pcm, &mut pitch_print);
    let voice_at = |ms: u64| {
        out.iter()
            .find(|t| t.start_ms <= ms && ms < t.end_ms)
            .map(|t| t.speaker)
    };
    // The 1.2 s phrase belongs with the 3 s one after it (same voice).
    assert_eq!(voice_at(spans[1].0 + 500), voice_at(spans[2].0 + 500), "{out:?}");
    assert_ne!(voice_at(spans[1].0 + 500), voice_at(spans[0].0 + 500), "{out:?}");
}

#[test]
fn one_voice_is_never_split_and_short_leftovers_stay() {
    let (pcm, spans) = talk(&[(0, 4.0), (0, 3.0), (3, 2.5), (0, 3.0)]);
    // 2.5 s of a different voice is too little to be another person.
    let turns = vec![SpeakerTurn {
        start_ms: spans[0].0,
        end_ms: spans[3].1,
        speaker: 0,
    }];
    let out = split_mixed_speakers(turns.clone(), &pcm, &mut pitch_print);
    assert_eq!(out, turns);
    // Without voiceprints nothing changes either.
    assert_eq!(split_mixed_speakers(turns.clone(), &pcm, &mut |_| None), turns);
}

#[test]
fn grouping_keeps_similar_items_together() {
    let sim = vec![
        vec![1.0, 0.8, 0.2, 0.3],
        vec![0.8, 1.0, 0.25, 0.2],
        vec![0.2, 0.25, 1.0, 0.7],
        vec![0.3, 0.2, 0.7, 1.0],
    ];
    let mut groups = group_by_similarity(&sim, 0.55);
    groups.iter_mut().for_each(|g| g.sort());
    groups.sort();
    assert_eq!(groups, vec![vec![0, 1], vec![2, 3]]);
    assert_eq!(group_by_similarity(&sim, 0.1).len(), 1);
}

fn t(start_ms: u64, end_ms: u64, speaker: usize) -> SpeakerTurn {
    SpeakerTurn {
        start_ms,
        end_ms,
        speaker,
    }
}

#[test]
fn joins_same_speaker_and_trims_overlap() {
    let got = tidy_turns_with_order(vec![t(0, 2000, 3), t(2500, 4000, 3), t(3500, 6000, 5)]).0;
    assert_eq!(got, vec![t(0, 4000, 0), t(4000, 6000, 1)]);
}

#[test]
fn drops_fragments_then_rejoins() {
    let got = tidy_turns_with_order(vec![t(0, 2000, 0), t(2100, 2200, 1), t(2300, 5000, 0)]).0;
    assert_eq!(got, vec![t(0, 5000, 0)]);
}

#[test]
fn renumbers_by_first_appearance() {
    let got = tidy_turns_with_order(vec![t(0, 1000, 4), t(3000, 4000, 2), t(6000, 7000, 4)]).0;
    assert_eq!(got.iter().map(|t| t.speaker).collect::<Vec<_>>(), vec![0, 1, 0]);
}

#[test]
fn raw_segments_use_the_turns_speaker_numbers() {
    // Model slot 5 talks first, slot 2 overlaps it, slot 7 only in a fragment.
    let raw = vec![t(3000, 6000, 2), t(0, 4000, 5), t(6500, 6600, 7), t(7000, 9000, 2)];
    let (turns, order) = tidy_turns_with_order(raw.clone());
    assert_eq!(turns, vec![t(0, 4000, 0), t(4000, 9000, 1)]);
    let renumbered = renumber_raw(raw, &order);
    assert_eq!(
        renumbered,
        vec![t(0, 4000, 0), t(3000, 6000, 1), t(6500, 6600, 2), t(7000, 9000, 1)]
    );
}

mod merge_tests {
    use super::super::*;
    fn turn(id: usize, a: u64, b: u64) -> SpeakerTurn {
        SpeakerTurn {
            speaker: id,
            start_ms: a,
            end_ms: b,
        }
    }
    #[test]
    fn duplicate_voices_merge_without_losing_timing_or_brief_real_speakers() {
        let turns = vec![turn(0, 0, 5000), turn(1, 6000, 11000), turn(2, 12000, 13000)];
        let mut pcm = vec![0.1; 16000 * 13];
        pcm[16000 * 12..].fill(0.8);
        let mut print = |p: &[f32]| Some(if p[0] > 0.5 { vec![0.0, 1.0] } else { vec![1.0, 0.0] });
        let out = crate::meetings::diar_refine::merge_same_voices(turns.clone(), &pcm, &mut print);
        assert_eq!(
            out.iter().map(|t| (t.start_ms, t.end_ms)).collect::<Vec<_>>(),
            turns.iter().map(|t| (t.start_ms, t.end_ms)).collect::<Vec<_>>()
        );
        assert_eq!(out[0].speaker, out[1].speaker);
        assert_ne!(out[0].speaker, out[2].speaker);
    }
    #[test]
    fn missing_prints_and_overlapping_voices_are_not_collapsed() {
        let turns = vec![turn(0, 0, 5000), turn(1, 3000, 7000)];
        let pcm = vec![0.1; 16000 * 7];
        assert_eq!(
            crate::meetings::diar_refine::merge_same_voices(turns.clone(), &pcm, &mut |_| None),
            turns
        );
        assert_eq!(
            crate::meetings::diar_refine::merge_same_voices(turns.clone(), &pcm, &mut |_| Some(vec![1.0, 0.0])),
            turns
        );
    }
    #[test]
    fn count_hint_does_not_lower_identity_threshold() {
        let turns = vec![turn(0, 0, 5000), turn(1, 6000, 11000)];
        let mut pcm = vec![0.1; 16000 * 11];
        pcm[16000 * 6..].fill(0.8);
        // Similar but below 0.60: the old hint-only 0.55 threshold merged them.
        let out = crate::meetings::diar_refine::merge_voices_with_hint(
            turns.clone(),
            &pcm,
            &mut |p| {
                Some(if p[0] < 0.5 {
                    vec![1.0, 0.0]
                } else {
                    vec![0.57, 0.8216447]
                })
            },
            Some(1),
        );
        assert_eq!(out, turns);
    }
    #[test]
    fn speaker_hint_does_not_force_distinct_people_into_one_voice() {
        let turns = vec![turn(0, 0, 5000), turn(1, 6000, 11000)];
        let mut pcm = vec![0.1; 16000 * 11];
        pcm[16000 * 6..].fill(0.8);
        let out = crate::meetings::diar_refine::merge_voices_with_hint(
            turns.clone(),
            &pcm,
            &mut |p| Some(if p[0] < 0.5 { vec![1.0, 0.0] } else { vec![0.0, 1.0] }),
            Some(1),
        );
        assert_eq!(out, turns);
    }
}

/// A voiceprint by loudness: three "voices" at peaks 0.3, 0.6 and anything else.
fn loudness_print(audio: &[f32]) -> Option<Vec<f32>> {
    let peak = audio.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    Some(if (0.25..0.35).contains(&peak) {
        vec![1.0, 0.0, 0.0]
    } else if peak > 0.55 {
        vec![0.0, 1.0, 0.0]
    } else {
        vec![0.0, 0.0, 1.0]
    })
}

#[test]
fn splitting_one_speaker_does_not_cut_quiet_speech_from_another() {
    const MS: usize = 16;
    let mut pcm = vec![0.0f32; 24_000 * MS];
    // Speaker 0: two different voices heard as one person.
    pcm[0..5_000 * MS].fill(0.30);
    pcm[6_000 * MS..11_000 * MS].fill(0.60);
    // Speaker 1: speech, a breath, then a phrase trailing off 20 dB quieter.
    pcm[12_000 * MS..16_000 * MS].fill(0.50);
    pcm[17_500 * MS..22_000 * MS].fill(0.05);
    let turns = vec![t(0, 5_000, 0), t(6_000, 11_000, 0), t(12_000, 22_000, 1)];
    let out = split_mixed_speakers(turns, &pcm, &mut loudness_print);
    assert_eq!(count_speakers(&out), 3, "{out:?}");
    assert!(
        out.iter().any(|t| t.start_ms == 12_000 && t.end_ms == 22_000),
        "speaker 2's turn lost its quiet phrase: {out:?}"
    );
}

#[test]
fn a_split_speaker_keeps_every_moment_of_their_turns() {
    const MS: usize = 16;
    let mut pcm = vec![0.0f32; 24_000 * MS];
    // One turn holding two voices: the first trails off, the second starts
    // quietly and trails off too.
    pcm[0..5_000 * MS].fill(0.30);
    pcm[5_500 * MS..7_000 * MS].fill(0.02);
    pcm[8_000 * MS..8_500 * MS].fill(0.02);
    pcm[8_500 * MS..14_000 * MS].fill(0.60);
    pcm[15_000 * MS..18_000 * MS].fill(0.02);
    let out = split_mixed_speakers(vec![t(0, 18_000, 0)], &pcm, &mut loudness_print);
    assert_eq!(count_speakers(&out), 2, "{out:?}");
    assert_eq!(out.first().map(|t| t.start_ms), Some(0), "{out:?}");
    assert_eq!(out.last().map(|t| t.end_ms), Some(18_000), "{out:?}");
    assert!(
        out.windows(2).all(|w| w[0].end_ms == w[1].start_ms),
        "time was cut out: {out:?}"
    );
}

/// The downloaded model itself: the first Windows and Linux file came from a
/// converter whose settings our runtime can't read, and nothing noticed.
#[test]
#[ignore = "Requires TAURSCRIBE_TEST_DIAR_MODEL and TAURSCRIBE_TEST_DIAR_WAV: two people taking four turns, 16 kHz."]
fn the_downloaded_model_tells_two_people_apart() {
    let model = PathBuf::from(std::env::var_os("TAURSCRIBE_TEST_DIAR_MODEL").expect("model path"));
    assert_eq!(model.file_name().unwrap(), DIARIZATION_MODEL_FILE);
    let wav = std::env::var_os("TAURSCRIBE_TEST_DIAR_WAV").expect("recording path");
    let (pcm, rate) = crate::audio::audio_decode::decode_audio_mono_f32(std::path::Path::new(&wav)).unwrap();
    assert_eq!(rate, 16_000);
    let started = std::time::Instant::now();
    let (raw, backend) = neural_worker::run_model(&model, &pcm).unwrap();
    let (turns, _) = tidy_turns_with_order(raw);
    println!(
        "{backend}: {:.1}s for {:.1}s of sound: {turns:?}",
        started.elapsed().as_secs_f32(),
        pcm.len() as f32 / 16_000.0
    );
    let order: Vec<usize> = turns.iter().map(|t| t.speaker).collect();
    assert_eq!(order, [0, 1, 0, 1]);
}
