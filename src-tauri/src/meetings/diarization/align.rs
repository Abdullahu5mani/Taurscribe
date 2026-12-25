use super::acoustics::{extract_candidate_snippets, is_stock_phrase, MIN_VOICE_MS};
use super::{AudioTurnSegment, DiarizedTurn, SpeakerProfile, TurnTranscriber};
use std::path::Path;

/// Splits text into individual sentences while preserving sentence punctuation
pub fn split_into_sentences(text: &str) -> Vec<String> {
    let mut sentences = Vec::new();
    let mut current = String::new();

    for ch in text.chars() {
        current.push(ch);
        if ch == '.' || ch == '?' || ch == '!' || ch == '\n' {
            let trimmed = current.trim();
            if !trimmed.is_empty() {
                sentences.push(trimmed.to_string());
            }
            current.clear();
        }
    }
    let trimmed = current.trim();
    if !trimmed.is_empty() {
        sentences.push(trimmed.to_string());
    }

    sentences
}

/// What `align_turns` matches the transcript against: each channel's turns
/// and audio, and the remote speakers' profiles.
pub(crate) struct TurnAlignment<'a> {
    pub mic_turns: &'a [AudioTurnSegment],
    pub remote_turns: &'a [AudioTurnSegment],
    pub remote_profiles: &'a [SpeakerProfile],
    pub raw_transcript: &'a str,
    pub snippets_dir: &'a Path,
    pub meeting_id: i64,
    pub mic_samples: &'a [f32],
    pub sys_samples: &'a [f32],
    pub sample_rate: u32,
    /// False for a one-track (in-person) recording, where both sample slices
    /// are the same track and there is no crosstalk to avoid.
    pub two_channels: bool,
    pub cached: Option<&'a crate::meetings::meeting_transcript::TimedTranscript>,
    /// Microphone stretches found to be noise (typing): text the live
    /// transcriber heard there is not kept as an unassigned turn.
    pub mic_noise: &'a [(u64, u64)],
}

fn fallback_turn(two_channels: bool, raw_transcript: &str) -> DiarizedTurn {
    DiarizedTurn {
        speaker_id: if two_channels { "speaker_you" } else { "speaker_room_1" }.to_string(),
        speaker_name: if two_channels { "You" } else { "Speaker 1" }.to_string(),
        start_ms: 0,
        end_ms: 1000,
        channel: if two_channels { 0 } else { 1 },
        text: raw_transcript.trim().to_string(),
        snippet_path: None,
        candidate_snippets: Vec::new(),
        current_snippet_idx: 0,
    }
}

/// Aligns a transcribed string or sentences to diarized turns.
pub(crate) fn align_turns(
    input: &TurnAlignment,
    transcriber: Option<TurnTranscriber<'_>>,
) -> Result<Vec<DiarizedTurn>, String> {
    let TurnAlignment {
        mic_turns,
        remote_turns,
        remote_profiles,
        raw_transcript,
        snippets_dir,
        meeting_id,
        mic_samples,
        sys_samples,
        sample_rate,
        two_channels,
        cached,
        mic_noise,
    } = *input;
    crate::meetings::meeting_job::check_current()?;
    let mut all_turns: Vec<DiarizedTurn> = Vec::new();

    let you_candidates = extract_candidate_snippets(
        mic_samples,
        if two_channels { sys_samples } else { &[] },
        mic_turns,
        sample_rate,
        snippets_dir,
        &format!("snippet_{}_you", meeting_id),
        3,
    );
    let you_primary = you_candidates.first().cloned();

    for t in mic_turns {
        all_turns.push(DiarizedTurn {
            start_ms: t.start_ms,
            end_ms: t.end_ms,
            channel: 0,
            speaker_id: "speaker_you".to_string(),
            speaker_name: "You".to_string(),
            text: String::new(),
            snippet_path: you_primary.clone(),
            candidate_snippets: you_candidates.clone(),
            current_snippet_idx: 0,
        });
    }

    for t in remote_turns {
        let profile = remote_profiles.get(t.cluster_id);
        let speaker_id = profile
            .map(|p| p.speaker_id.clone())
            .unwrap_or_else(|| "speaker_remote_1".to_string());
        let speaker_name = profile
            .map(|p| p.speaker_name.clone())
            .unwrap_or_else(|| "Remote Speaker".to_string());
        let snippet = profile.and_then(|p| p.snippet_path.clone());
        let candidates = profile.map(|p| p.candidate_snippets.clone()).unwrap_or_default();

        all_turns.push(DiarizedTurn {
            start_ms: t.start_ms,
            end_ms: t.end_ms,
            channel: 1,
            speaker_id,
            speaker_name,
            text: String::new(),
            snippet_path: snippet,
            candidate_snippets: candidates,
            current_snippet_idx: 0,
        });
    }

    // Recognition can hear speech that diarization missed altogether. Keep it
    // at its original timestamp with an unknown speaker, rather than silently
    // dropping it or attributing it to the nearest person. Unlike reuse below,
    // this needs no complete transcript: each decoded piece has sound times or
    // none, and one without them must not lose what the others heard.
    if transcriber.is_some() {
        if let Some(cached) = cached {
            let missing: Vec<_> = cached
                .units
                .iter()
                .filter(|unit| {
                    let overlaps = |a: u64, b: u64| unit.start_ms < b && unit.end_ms > a;
                    !all_turns.iter().any(|turn| overlaps(turn.start_ms, turn.end_ms))
                        && !mic_noise.iter().any(|&(a, b)| overlaps(a, b))
                })
                .collect();
            for unit in missing {
                all_turns.push(DiarizedTurn {
                    start_ms: unit.start_ms,
                    end_ms: unit.end_ms,
                    channel: 1,
                    speaker_id: "speaker_unassigned".into(),
                    speaker_name: "Unassigned speaker".into(),
                    text: String::new(),
                    snippet_path: None,
                    candidate_snippets: Vec::new(),
                    current_snippet_idx: 0,
                });
            }
        }
    }

    all_turns.sort_by_key(|t| t.start_ms);

    if all_turns.is_empty() {
        return Ok(vec![fallback_turn(two_channels, raw_transcript)]);
    }

    let mut consolidated: Vec<DiarizedTurn> = Vec::new();
    for t in all_turns {
        if let Some(last) = consolidated.last_mut() {
            if last.speaker_id == t.speaker_id && t.start_ms.saturating_sub(last.end_ms) <= 1500 {
                last.end_ms = t.end_ms.max(last.end_ms);
                if last.snippet_path.is_none() {
                    last.snippet_path = t.snippet_path;
                }
                if last.candidate_snippets.is_empty() {
                    last.candidate_snippets = t.candidate_snippets;
                }
                continue;
            }
        }
        consolidated.push(t);
    }

    // Preferred: transcribe every turn from its OWN channel of the recording.
    // Text then belongs to the right speaker by construction (overlapping speech
    // is transcribed on both sides), and nothing the live transcriber dropped is
    // lost. The duration-weighted distribution below is only the fallback.
    if let Some(transcribe) = transcriber {
        let min_len = (sample_rate as usize) * 2 / 5; // 400 ms minimum ASR input
        let mut per_turn = Vec::new();
        let intervals: Vec<_> = consolidated.iter().map(|t| (t.start_ms, t.end_ms)).collect();
        let cached = cached.filter(|text| text.covers_text());
        // Reused text never went through the transcriber, which tidies its
        // text and spells the names of people the user knows.
        let names = cached.map_or_else(
            || crate::meetings::known_names::KnownNames::from_parts(Vec::new(), Vec::new(), false),
            |_| crate::meetings::known_names::KnownNames::load(),
        );
        let mut reused_count = 0;
        for (turn_index, t) in consolidated.iter().enumerate() {
            crate::meetings::meeting_job::check_current()?;
            let source = if t.channel == 0 { mic_samples } else { sys_samples };
            let mut start_ms = t.start_ms.saturating_sub(250);
            let mut end_ms = t.end_ms.saturating_add(250);
            if !two_channels {
                for other in &consolidated {
                    if other.speaker_id == t.speaker_id {
                        continue;
                    }
                    if other.end_ms <= t.start_ms {
                        start_ms = start_ms.max(other.end_ms);
                    } else if other.start_ms >= t.end_ms {
                        end_ms = end_ms.min(other.start_ms);
                    } else {
                        // Shared-mic overlap cannot be isolated by padding.
                        // Keep the assigned interval without adding more speech.
                        start_ms = start_ms.max(t.start_ms);
                        end_ms = end_ms.min(t.end_ms);
                    }
                }
            }
            let start = (start_ms as usize * sample_rate as usize / 1000).min(source.len());
            let end = (end_ms as usize * sample_rate as usize / 1000).min(source.len());
            if end <= start || (two_channels && end - start < min_len) {
                continue;
            }
            // One microphone in a room: bring quieter, further-away speakers up.
            let mut balanced;
            let audio = if two_channels {
                &source[start..end]
            } else {
                balanced = crate::audio::audio_preprocess::balance_turn_level(&source[start..end]);
                // A brief reply between speakers must not disappear when safe
                // context is shorter than the recognizer's minimum input.
                // Add silence rather than borrowing another person's speech.
                if balanced.len() < min_len {
                    balanced.resize(min_len, 0.0);
                }
                &balanced[..]
            };
            let reused = cached.and_then(|text| text.for_turn_validated(turn_index, &intervals));
            if reused.is_some() {
                reused_count += 1;
            }
            let text = reused
                .map(|text| Ok(names.correct(&crate::app::utils::clean_transcript(&text))))
                .unwrap_or_else(|| transcribe(audio, sample_rate))
                .map_err(|e| {
                    format!(
                        "Could not transcribe {} at {}–{} ms: {e}",
                        t.speaker_name, t.start_ms, t.end_ms
                    )
                })?;
            {
                let text = text.trim().to_string();
                let noise_phrase = t.channel == 0
                    && is_stock_phrase(&text)
                    && crate::audio::denoise::sustained_voice_ms(audio, sample_rate).is_ok_and(|ms| ms < MIN_VOICE_MS);
                if noise_phrase {
                    log::info!("[DIARIZE] Dropped \"{text}\" at {} ms: no voice under it", t.start_ms);
                }
                if !text.is_empty() && !noise_phrase {
                    per_turn.push(DiarizedTurn {
                        speaker_id: t.speaker_id.clone(),
                        speaker_name: t.speaker_name.clone(),
                        start_ms: t.start_ms,
                        end_ms: t.end_ms,
                        channel: t.channel,
                        text,
                        snippet_path: t.snippet_path.clone(),
                        candidate_snippets: t.candidate_snippets.clone(),
                        current_snippet_idx: 0,
                    });
                }
            }
        }
        if !per_turn.is_empty() {
            log::info!(
                "[DIARIZE] {} turns: {} reused from timestamps, {} decoded per speaker",
                per_turn.len(),
                reused_count,
                consolidated.len().saturating_sub(reused_count)
            );
            return Ok(per_turn);
        }
        log::info!("[DIARIZE] Per-turn transcription produced no text; falling back to transcript distribution");
    }

    let mut sentences = split_into_sentences(raw_transcript);

    // With fewer sentences than turns (unpunctuated or run-on text) whole
    // sentences cannot follow the speakers: one sentence used to land entirely
    // on the first turn and every other speaker's turns were dropped. Split by
    // words instead, so each turn gets its share in order.
    if sentences.len() < consolidated.len() {
        sentences = raw_transcript.split_whitespace().map(str::to_string).collect();
    }
    if sentences.is_empty() {
        let first = &consolidated[0];
        return Ok(vec![DiarizedTurn {
            speaker_id: first.speaker_id.clone(),
            speaker_name: first.speaker_name.clone(),
            start_ms: first.start_ms,
            end_ms: first.end_ms,
            channel: first.channel,
            text: raw_transcript.trim().to_string(),
            snippet_path: first.snippet_path.clone(),
            candidate_snippets: first.candidate_snippets.clone(),
            current_snippet_idx: 0,
        }]);
    }

    let total_chars: usize = sentences.iter().map(|s| s.len().max(1)).sum();
    let total_dur_ms: u64 = consolidated
        .iter()
        .map(|t| t.end_ms.saturating_sub(t.start_ms).max(1000))
        .sum();

    let mut turn_texts: Vec<Vec<String>> = vec![Vec::new(); consolidated.len()];
    let mut cum_chars = 0usize;

    for sent in &sentences {
        let sent_mid = cum_chars + (sent.len() / 2);
        cum_chars += sent.len();

        let progress = sent_mid as f64 / total_chars as f64;

        // Find corresponding turn based on cumulative duration
        let target_turn_idx = {
            let mut cum_dur = 0u64;
            let mut matched_idx = 0;
            for (idx, t) in consolidated.iter().enumerate() {
                let dur = t.end_ms.saturating_sub(t.start_ms).max(1000);
                cum_dur += dur;
                let turn_prog = cum_dur as f64 / total_dur_ms as f64;
                if progress <= turn_prog || idx == consolidated.len() - 1 {
                    matched_idx = idx;
                    break;
                }
            }
            matched_idx
        };

        turn_texts[target_turn_idx].push(sent.clone());
    }

    let mut result_turns = Vec::new();
    for (idx, t) in consolidated.into_iter().enumerate() {
        let joined_text = turn_texts[idx].join(" ");
        if !joined_text.trim().is_empty() {
            result_turns.push(DiarizedTurn {
                speaker_id: t.speaker_id,
                speaker_name: t.speaker_name,
                start_ms: t.start_ms,
                end_ms: t.end_ms,
                channel: t.channel,
                text: joined_text,
                snippet_path: t.snippet_path,
                candidate_snippets: t.candidate_snippets,
                current_snippet_idx: 0,
            });
        }
    }

    if result_turns.is_empty() {
        result_turns.push(fallback_turn(two_channels, raw_transcript));
    }

    Ok(result_turns)
}
