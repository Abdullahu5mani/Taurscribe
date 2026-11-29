use super::{AcousticFeatures, AudioTurnSegment, SpeakerProfile};
use std::path::Path;

/// Calculates RMS energy, zero-crossing rate, and spectral proxy for a mono audio slice
pub fn extract_acoustic_features(samples: &[f32], sample_rate: u32) -> AcousticFeatures {
    if samples.is_empty() {
        return AcousticFeatures::default();
    }

    // 1. RMS Energy
    let sum_sq: f32 = samples.iter().map(|&s| s * s).sum();
    let energy_rms = (sum_sq / samples.len() as f32).sqrt();

    // 2. Zero-crossing rate
    let mut zcr_count = 0;
    for i in 1..samples.len() {
        if (samples[i] >= 0.0 && samples[i - 1] < 0.0) || (samples[i] < 0.0 && samples[i - 1] >= 0.0) {
            zcr_count += 1;
        }
    }
    let zero_crossing_rate = zcr_count as f32 / samples.len() as f32;

    // 3. Spectral Centroid approximation using first-order difference filter
    let mut num = 0.0_f32;
    let mut den = 0.0_f32;
    for i in 1..samples.len() {
        let diff = (samples[i] - samples[i - 1]).abs();
        let amp = samples[i].abs();
        num += diff * (sample_rate as f32 * 0.25);
        den += amp + 1e-6;
    }
    let spectral_centroid = (num / den).clamp(200.0, 5000.0);

    // 4. Pitch proxy via short-time normalized autocorrelation
    let max_lag = ((sample_rate as f32) / 75.0) as usize; // min pitch 75 Hz
    let min_lag = ((sample_rate as f32) / 350.0) as usize; // max pitch 350 Hz
    let mut best_corr = 0.0_f32;
    let mut best_lag = min_lag;

    let scan_len = samples.len().min(4800); // 100ms window
    if scan_len > max_lag {
        for lag in min_lag..max_lag {
            let mut corr = 0.0_f32;
            for j in 0..(scan_len - lag) {
                corr += samples[j] * samples[j + lag];
            }
            if corr > best_corr {
                best_corr = corr;
                best_lag = lag;
            }
        }
    }
    let pitch_proxy = if best_lag > 0 {
        sample_rate as f32 / best_lag as f32
    } else {
        150.0
    };

    AcousticFeatures {
        energy_rms,
        spectral_centroid,
        zero_crossing_rate,
        pitch_proxy,
    }
}

/// Detects conversational speech segments on a single channel of 48kHz audio
/// Speech/silence level for one channel. A fixed level drops quiet talkers:
/// call audio arrives well below a local mic (a caller through Meet sat mostly
/// under -36 dBFS, so two thirds of his words were never transcribed). Uses the
/// channel's own noise floor and speech level, never stricter than `max_rms`
/// and never below -54 dBFS.
pub fn adaptive_speech_threshold(frame_rms: &[f32], max_rms: f32) -> f32 {
    const MIN_RMS: f32 = 0.002;
    let mut sorted: Vec<f32> = frame_rms.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let pct = |p: f32| sorted[((sorted.len() - 1) as f32 * p) as usize];
    let noise_floor = pct(0.20);
    let speech_level = pct(0.95);
    (noise_floor * 4.0)
        .max(speech_level * 0.08)
        .clamp(MIN_RMS, max_rms.max(MIN_RMS))
}

/// Held voice (`denoise::sustained_voice_ms`) a stretch of your microphone
/// needs to be a turn of yours. Loudness alone made typing a turn, and speech
/// recognition then heard "Thank you." in the key clicks.
pub(crate) const MIN_VOICE_MS: u64 = 200;

/// Splits microphone turns into speech and noise (typing, clicks, knocks),
/// returning the noise as time spans so nothing is transcribed there.
pub(crate) fn keep_voiced_turns(
    turns: Vec<AudioTurnSegment>,
    samples: &[f32],
    sample_rate: u32,
) -> (Vec<AudioTurnSegment>, Vec<(u64, u64)>) {
    let mut noise = Vec::new();
    let kept: Vec<_> = turns
        .into_iter()
        .filter(|t| {
            let audio = &samples[t.start_sample.min(samples.len())..t.end_sample.min(samples.len())];
            // Unreadable audio keeps its turn, as before.
            let voiced = crate::denoise::sustained_voice_ms(audio, sample_rate).unwrap_or(u64::MAX);
            if voiced >= MIN_VOICE_MS {
                return true;
            }
            noise.push((t.start_ms, t.end_ms));
            false
        })
        .collect();
    if !noise.is_empty() {
        log::info!(
            "[DIARIZE] Dropped {} microphone stretches with no voice (typing or clicks)",
            noise.len()
        );
    }
    (kept, noise)
}

/// What speech recognition says over noise. Dropped from your own turns when
/// there is hardly any voice under it.
pub(crate) fn is_stock_phrase(text: &str) -> bool {
    let words: String = text
        .chars()
        .filter(|c| *c != '\'' && *c != '’')
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .flat_map(char::to_lowercase)
        .collect();
    matches!(
        words.split_whitespace().collect::<Vec<_>>().join(" ").as_str(),
        "thank you"
            | "thank you very much"
            | "thank you so much"
            | "thanks"
            | "thank you for watching"
            | "thanks for watching"
            | "you"
            | "bye"
            | "bye bye"
    )
}

pub fn detect_channel_speech_segments(
    samples: &[f32],
    sample_rate: u32,
    channel: u8,
    silence_threshold_rms: f32,
) -> Vec<AudioTurnSegment> {
    if samples.is_empty() {
        return Vec::new();
    }

    let frame_size = (sample_rate as usize * 40) / 1000; // 40ms frame (1920 samples @ 48kHz)
    let min_speech_frames = 6; // At least 240ms of continuous speech
    let max_silence_gap_frames = 12; // Merge pauses shorter than 480ms

    let mut segments = Vec::new();
    if frame_size == 0 {
        return segments;
    }
    let num_frames = samples.len() / frame_size;
    if num_frames == 0 {
        return segments;
    }
    let frame_rms: Vec<f32> = (0..num_frames)
        .map(|f| {
            let frame = &samples[f * frame_size..((f + 1) * frame_size).min(samples.len())];
            (frame.iter().map(|&s| s * s).sum::<f32>() / frame.len() as f32).sqrt()
        })
        .collect();
    let threshold = adaptive_speech_threshold(&frame_rms, silence_threshold_rms);
    let mut in_speech = false;
    let mut speech_start_frame = 0;
    let mut silence_frames = 0;

    for (f, &rms) in frame_rms.iter().enumerate().take(num_frames) {
        if rms >= threshold {
            if !in_speech {
                in_speech = true;
                speech_start_frame = f;
            }
            silence_frames = 0;
        } else if in_speech {
            silence_frames += 1;
            if silence_frames >= max_silence_gap_frames {
                // Speech ended
                let speech_end_frame = f - silence_frames + 1;
                if speech_end_frame > speech_start_frame + min_speech_frames {
                    let s_idx = speech_start_frame * frame_size;
                    let e_idx = (speech_end_frame * frame_size).min(samples.len());
                    let turn_slice = &samples[s_idx..e_idx];
                    let features = extract_acoustic_features(turn_slice, sample_rate);

                    let start_ms = ((s_idx as f64 / sample_rate as f64) * 1000.0) as u64;
                    let end_ms = ((e_idx as f64 / sample_rate as f64) * 1000.0) as u64;

                    segments.push(AudioTurnSegment {
                        channel,
                        start_sample: s_idx,
                        end_sample: e_idx,
                        start_ms,
                        end_ms,
                        features,
                        cluster_id: 0,
                    });
                }
                in_speech = false;
                silence_frames = 0;
            }
        }
    }

    // Flush trailing speech segment if audio ended during speech
    if in_speech {
        let speech_end_frame = num_frames;
        if speech_end_frame > speech_start_frame + min_speech_frames {
            let s_idx = speech_start_frame * frame_size;
            let e_idx = (speech_end_frame * frame_size).min(samples.len());
            let turn_slice = &samples[s_idx..e_idx];
            let features = extract_acoustic_features(turn_slice, sample_rate);

            let start_ms = ((s_idx as f64 / sample_rate as f64) * 1000.0) as u64;
            let end_ms = ((e_idx as f64 / sample_rate as f64) * 1000.0) as u64;

            segments.push(AudioTurnSegment {
                channel,
                start_sample: s_idx,
                end_sample: e_idx,
                start_ms,
                end_ms,
                features,
                cluster_id: 0,
            });
        }
    }

    // Merge close consecutive segments on the same channel if gap < 1000ms
    let mut merged: Vec<AudioTurnSegment> = Vec::new();
    for seg in segments {
        if let Some(last) = merged.last_mut() {
            if seg.start_ms.saturating_sub(last.end_ms) < 1000 {
                last.end_sample = seg.end_sample;
                last.end_ms = seg.end_ms;
                let s_idx = last.start_sample;
                let e_idx = last.end_sample.min(samples.len());
                if s_idx < e_idx {
                    last.features = extract_acoustic_features(&samples[s_idx..e_idx], sample_rate);
                }
                continue;
            }
        }
        merged.push(seg);
    }

    merged
}

/// Clusters remote turn segments on Channel 1 into distinct speakers based on acoustic features
pub fn cluster_remote_turns(segments: &mut [AudioTurnSegment], distance_threshold: f32) -> Vec<SpeakerProfile> {
    if segments.is_empty() {
        return Vec::new();
    }

    let mut clusters: Vec<(AcousticFeatures, usize, u64)> = Vec::new(); // (centroid, count, total_ms)

    for seg in segments.iter_mut() {
        let mut best_cluster = None;
        let mut min_dist = distance_threshold;

        for (idx, (centroid, _, _)) in clusters.iter().enumerate() {
            let dist = seg.features.distance(centroid);
            if dist < min_dist {
                min_dist = dist;
                best_cluster = Some(idx);
            }
        }

        let cluster_idx = match best_cluster {
            Some(idx) => {
                // Update running centroid
                let (ref mut centroid, ref mut count, ref mut total_ms) = clusters[idx];
                let dur = seg.end_ms.saturating_sub(seg.start_ms);
                *count += 1;
                *total_ms += dur;
                centroid.spectral_centroid =
                    (centroid.spectral_centroid * 0.7) + (seg.features.spectral_centroid * 0.3);
                centroid.zero_crossing_rate =
                    (centroid.zero_crossing_rate * 0.7) + (seg.features.zero_crossing_rate * 0.3);
                centroid.pitch_proxy = (centroid.pitch_proxy * 0.7) + (seg.features.pitch_proxy * 0.3);
                idx
            }
            None => {
                let idx = clusters.len();
                let dur = seg.end_ms.saturating_sub(seg.start_ms);
                clusters.push((seg.features.clone(), 1, dur));
                idx
            }
        };

        seg.cluster_id = cluster_idx;
    }

    // A cluster with under 2 s of speech is a fragment (a word's tail, a cough, a
    // burst the acoustic features misread), not another person: fold it into the
    // closest real speaker. One caller came out as "Speaker 1" + a 0.8 s
    // "Speaker 2" on a Teams call.
    const MIN_SPEAKER_MS: u64 = 2_000;
    if clusters.iter().any(|c| c.2 >= MIN_SPEAKER_MS) {
        let mut remap: Vec<usize> = (0..clusters.len()).collect();
        for i in 0..clusters.len() {
            if clusters[i].2 >= MIN_SPEAKER_MS {
                continue;
            }
            let target = (0..clusters.len())
                .filter(|&j| clusters[j].2 >= MIN_SPEAKER_MS)
                .min_by(|&a, &b| {
                    clusters[i]
                        .0
                        .distance(&clusters[a].0)
                        .partial_cmp(&clusters[i].0.distance(&clusters[b].0))
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .unwrap();
            remap[i] = target;
            clusters[target].1 += clusters[i].1;
            clusters[target].2 += clusters[i].2;
        }
        // Renumber the surviving clusters 0..n in order.
        let kept: Vec<usize> = (0..clusters.len()).filter(|&i| remap[i] == i).collect();
        for seg in segments.iter_mut() {
            seg.cluster_id = kept.iter().position(|&k| k == remap[seg.cluster_id]).unwrap_or(0);
        }
        clusters = kept.iter().map(|&k| clusters[k].clone()).collect();
    }

    clusters
        .into_iter()
        .enumerate()
        .map(|(i, (feat, count, dur))| SpeakerProfile {
            speaker_id: format!("speaker_remote_{}", i + 1),
            speaker_name: if clusters_count(segments) == 1 {
                "Remote Participant".to_string()
            } else {
                format!("Speaker {}", i + 1)
            },
            channel: 1,
            features: feat,
            embedding: Vec::new(),
            turn_count: count,
            total_duration_ms: dur,
            snippet_path: None,
            candidate_snippets: Vec::new(),
        })
        .collect()
}

fn clusters_count(segments: &[AudioTurnSegment]) -> usize {
    let mut ids: Vec<usize> = segments.iter().map(|s| s.cluster_id).collect();
    ids.sort_unstable();
    ids.dedup();
    ids.len()
}

/// Extracts a clean 3-second isolated audio snippet (mono 16-bit PCM WAV) for a speaker
pub fn extract_3s_audio_snippet(
    samples: &[f32],
    sample_rate: u32,
    target_start_ms: u64,
    target_end_ms: u64,
    output_path: &Path,
) -> Result<(), String> {
    if let Some(parent) = output_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let clip_duration_ms = 3000_u64;
    let turn_dur = target_end_ms.saturating_sub(target_start_ms);

    // Pick 3-second window centered in the turn or starting at turn start
    let (window_start_ms, window_end_ms) = if turn_dur <= clip_duration_ms {
        (target_start_ms, target_start_ms + clip_duration_ms)
    } else {
        let mid = (target_start_ms + target_end_ms) / 2;
        (mid.saturating_sub(clip_duration_ms / 2), mid + (clip_duration_ms / 2))
    };

    let to_sample = |ms: u64| ((ms as f64 / 1000.0) * sample_rate as f64) as usize;
    let start_sample = to_sample(window_start_ms);
    let end_sample = to_sample(window_end_ms);
    // A turn shorter than the clip is followed by silence, not by whoever spoke next.
    let turn_end_sample = to_sample(target_end_ms).min(samples.len());

    let total_samples = sample_rate as usize * 3; // exactly 3s @ 48kHz = 144,000 samples
    let mut snippet_samples = Vec::with_capacity(total_samples);

    for (idx, &sample) in samples.iter().enumerate().take(end_sample).skip(start_sample) {
        snippet_samples.push(if idx < turn_end_sample { sample } else { 0.0_f32 });
    }

    // Write out 16-bit PCM WAV via hound
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };

    let mut writer = hound::WavWriter::create(output_path, spec)
        .map_err(|e| format!("Failed to create WAV writer for snippet: {}", e))?;

    for &s in &snippet_samples {
        let val_i16 = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
        writer
            .write_sample(val_i16)
            .map_err(|e| format!("Failed to write snippet sample: {}", e))?;
    }

    writer
        .finalize()
        .map_err(|e| format!("Failed to finalize snippet WAV: {}", e))?;

    Ok(())
}

/// Where a caller's combined speech for voiceprints lives, next to their
/// playback clip: `snippet_<meeting>_<speaker>[_cand_N].wav` -> `snippet_<meeting>_<speaker>_voice.wav`.
pub fn voice_sample_path(snippet_path: &str) -> std::path::PathBuf {
    let p = Path::new(snippet_path);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("snippet");
    let base = match stem.rfind("_cand_") {
        Some(i) if stem[i + 6..].chars().all(|c| c.is_ascii_digit()) => &stem[..i],
        _ => stem,
    };
    p.with_file_name(format!("{}_voice.wav", base))
}

/// Writes the caller's turns back to back (up to 30 s) as 16-bit mono WAV.
/// Returns the seconds of speech written.
pub fn write_voice_sample(samples: &[f32], sample_rate: u32, turns: &[AudioTurnSegment], out: &Path) -> Option<f32> {
    const MAX_SECONDS: usize = 30;
    let cap = sample_rate as usize * MAX_SECONDS;
    let mut speech: Vec<f32> = Vec::new();
    for t in turns {
        let a = t.start_sample.min(samples.len());
        let b = t.end_sample.min(samples.len());
        speech.extend_from_slice(&samples[a..b]);
        if speech.len() >= cap {
            speech.truncate(cap);
            break;
        }
    }
    if speech.is_empty() {
        return None;
    }
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(out, spec).ok()?;
    for &x in &speech {
        w.write_sample((x.clamp(-1.0, 1.0) * 32767.0) as i16).ok()?;
    }
    w.finalize().ok()?;
    Some(speech.len() as f32 / sample_rate as f32)
}

/// Scores the purity of an audio turn segment for isolated voice snippet selection.
/// Penalizes crosstalk (if other channel has speech during the same window)
/// and prefers segments close to 3000ms duration with strong speech energy.
pub fn score_turn_purity(
    seg: &AudioTurnSegment,
    primary_samples: &[f32],
    crosstalk_samples: &[f32],
    _sample_rate: u32,
) -> f32 {
    let dur_ms = seg.end_ms.saturating_sub(seg.start_ms);
    if dur_ms < 600 {
        return 0.0;
    }

    // 1. Duration score (peak around 2500ms - 4500ms)
    let dur_score = if (2000..=5000).contains(&dur_ms) {
        1.0
    } else if dur_ms < 2000 {
        dur_ms as f32 / 2000.0
    } else {
        (10000.0 - (dur_ms as f32).min(10000.0)) / 5000.0
    }
    .clamp(0.1, 1.0);

    // 2. Primary speech energy RMS
    let s_idx = seg.start_sample.min(primary_samples.len());
    let e_idx = seg.end_sample.min(primary_samples.len());
    let primary_rms = if s_idx < e_idx {
        let sum_sq: f32 = primary_samples[s_idx..e_idx].iter().map(|&s| s * s).sum();
        (sum_sq / (e_idx - s_idx) as f32).sqrt()
    } else {
        0.0
    };

    let energy_score = (primary_rms / 0.15).clamp(0.0, 1.0);

    // 3. Crosstalk penalty: evaluate other channel energy over the same sample window
    let mut crosstalk_penalty = 1.0_f32;
    if !crosstalk_samples.is_empty() {
        let c_s_idx = seg.start_sample.min(crosstalk_samples.len());
        let c_e_idx = seg.end_sample.min(crosstalk_samples.len());
        if c_s_idx < c_e_idx {
            let sum_sq: f32 = crosstalk_samples[c_s_idx..c_e_idx].iter().map(|&s| s * s).sum();
            let cross_rms = (sum_sq / (c_e_idx - c_s_idx) as f32).sqrt();
            if cross_rms > 0.025 {
                // Severe crosstalk penalty if the other channel is speaking simultaneously
                crosstalk_penalty = (0.025 / cross_rms).powi(2).clamp(0.01, 0.5);
            }
        }
    }

    (dur_score * 0.6 + energy_score * 0.4) * crosstalk_penalty
}

/// Extracts up to `max_candidates` (default 3) distinct, non-overlapping clean 3s voice snippets
/// for a speaker cluster, sorted by highest purity.
pub fn extract_candidate_snippets(
    primary_samples: &[f32],
    crosstalk_samples: &[f32],
    turns: &[AudioTurnSegment],
    sample_rate: u32,
    snippets_dir: &Path,
    prefix: &str,
    max_candidates: usize,
) -> Vec<String> {
    if turns.is_empty() {
        return Vec::new();
    }

    // Score all turns
    let mut scored_turns: Vec<(usize, f32)> = turns
        .iter()
        .enumerate()
        .map(|(idx, t)| {
            let score = score_turn_purity(t, primary_samples, crosstalk_samples, sample_rate);
            (idx, score)
        })
        .collect();

    // Sort descending by purity score
    scored_turns.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

    let mut candidate_paths = Vec::new();
    let mut chosen_intervals: Vec<(u64, u64)> = Vec::new();

    for (turn_idx, _score) in scored_turns {
        if candidate_paths.len() >= max_candidates {
            break;
        }

        let turn = &turns[turn_idx];
        // Ensure candidates don't excessively overlap (at least 1.5s apart)
        let overlaps = chosen_intervals.iter().any(|(s, e)| {
            let overlap_s = turn.start_ms.max(*s);
            let overlap_e = turn.end_ms.min(*e);
            overlap_s < overlap_e && overlap_e - overlap_s > 1000
        });

        if overlaps && !candidate_paths.is_empty() {
            continue;
        }

        let cand_num = candidate_paths.len() + 1;
        let filename = if cand_num == 1 {
            format!("{}.wav", prefix)
        } else {
            format!("{}_cand_{}.wav", prefix, cand_num)
        };
        let file_path = snippets_dir.join(&filename);

        if extract_3s_audio_snippet(primary_samples, sample_rate, turn.start_ms, turn.end_ms, &file_path).is_ok() {
            chosen_intervals.push((turn.start_ms, turn.end_ms));
            candidate_paths.push(file_path.to_string_lossy().to_string());
        }
    }

    // Fallback: if no candidates passed (e.g. all scored 0), take the longest turn
    if candidate_paths.is_empty() {
        if let Some(longest) = turns.iter().max_by_key(|t| t.end_ms.saturating_sub(t.start_ms)) {
            let file_path = snippets_dir.join(format!("{}.wav", prefix));
            if extract_3s_audio_snippet(
                primary_samples,
                sample_rate,
                longest.start_ms,
                longest.end_ms,
                &file_path,
            )
            .is_ok()
            {
                candidate_paths.push(file_path.to_string_lossy().to_string());
            }
        }
    }

    candidate_paths
}
