//! Speaker Diarization & Audio Snippet Engine for Taurscribe
//!
//! Provides deterministic dual-channel speaker separation:
//! - Channel 0 (Mic / Left): 100% deterministic ground truth for local user ("You")
//! - Channel 1 (System Loopback / Right): Remote meeting participants
//!
//! For remote participants, acoustic energy segmentation and spectral feature
//! clustering separate conversational turns into distinct speakers, extracting
//! clean 3-second isolated audio snippets for instant naming and voiceprint vault storage.

use serde::{Deserialize, Serialize};
use std::path::Path;

/// A single conversational turn spoken by an identified speaker
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DiarizedTurn {
    pub speaker_id: String,
    pub speaker_name: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub channel: u8, // 0 = Mic (You), 1 = System Loopback (Callers)
    pub text: String,
    pub snippet_path: Option<String>,
    #[serde(default)]
    pub candidate_snippets: Vec<String>,
    #[serde(default)]
    pub current_snippet_idx: usize,
}

/// Extracted acoustic characteristics used to cluster speakers on the call channel
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct AcousticFeatures {
    pub energy_rms: f32,
    pub spectral_centroid: f32,
    pub zero_crossing_rate: f32,
    pub pitch_proxy: f32,
}

impl AcousticFeatures {
    /// Normalized Euclidean distance between two acoustic feature sets
    pub fn distance(&self, other: &AcousticFeatures) -> f32 {
        let d_centroid = (self.spectral_centroid - other.spectral_centroid).abs() / 2000.0;
        let d_zcr = (self.zero_crossing_rate - other.zero_crossing_rate).abs() / 0.2;
        let d_pitch = (self.pitch_proxy - other.pitch_proxy).abs() / 150.0;
        (d_centroid * 0.45 + d_zcr * 0.35 + d_pitch * 0.20).min(1.0)
    }
}

/// Detected speaker cluster profile
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpeakerProfile {
    pub speaker_id: String,
    pub speaker_name: String,
    pub channel: u8,
    pub features: AcousticFeatures,
    #[serde(default)]
    pub embedding: Vec<f32>,
    pub turn_count: usize,
    pub total_duration_ms: u64,
    pub snippet_path: Option<String>,
    #[serde(default)]
    pub candidate_snippets: Vec<String>,
}

/// Raw audio turn slice before text alignment
#[derive(Debug, Clone)]
pub struct AudioTurnSegment {
    pub channel: u8,
    pub start_sample: usize,
    pub end_sample: usize,
    pub start_ms: u64,
    pub end_ms: u64,
    pub features: AcousticFeatures,
    pub cluster_id: usize,
}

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
const MIN_VOICE_MS: u64 = 200;

/// Splits microphone turns into speech and noise (typing, clicks, knocks),
/// returning the noise as time spans so nothing is transcribed there.
fn keep_voiced_turns(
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
fn is_stock_phrase(text: &str) -> bool {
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

    if sentences.is_empty() && !text.trim().is_empty() {
        sentences.push(text.trim().to_string());
    }

    sentences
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
    pub cached: Option<&'a crate::meeting_transcript::TimedTranscript>,
    /// Microphone stretches found to be noise (typing): text the live
    /// transcriber heard there is not kept as an unassigned turn.
    pub mic_noise: &'a [(u64, u64)],
}

/// Aligns a transcribed string or sentences to diarized turns.
fn align_turns(input: &TurnAlignment, transcriber: Option<TurnTranscriber<'_>>) -> Result<Vec<DiarizedTurn>, String> {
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
    crate::meeting_job::check_current()?;
    let mut all_turns: Vec<RawTurn> = Vec::new();

    // 1. Process local mic turns (Channel 0 = You)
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
        all_turns.push((
            t.start_ms,
            t.end_ms,
            0,
            "speaker_you".to_string(),
            "You".to_string(),
            you_primary.clone(),
            you_candidates.clone(),
        ));
    }

    // 2. Process remote call turns (Channel 1)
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

        all_turns.push((t.start_ms, t.end_ms, 1, speaker_id, speaker_name, snippet, candidates));
    }

    // Recognition can hear speech that diarization missed altogether. Keep it
    // at its original timestamp with an unknown speaker, rather than silently
    // dropping it or attributing it to the nearest person.
    if transcriber.is_some() {
        if let Some(cached) = cached.filter(|text| text.covers_text()) {
            let missing: Vec<_> = cached
                .units
                .iter()
                .filter(|unit| {
                    let overlaps = |a: u64, b: u64| unit.start_ms < b && unit.end_ms > a;
                    !all_turns.iter().any(|turn| overlaps(turn.0, turn.1))
                        && !mic_noise.iter().any(|&(a, b)| overlaps(a, b))
                })
                .collect();
            for unit in missing {
                all_turns.push((
                    unit.start_ms,
                    unit.end_ms,
                    1,
                    "speaker_unassigned".into(),
                    "Unassigned speaker".into(),
                    None,
                    Vec::new(),
                ));
            }
        }
    }

    // Sort chronologically by start time
    all_turns.sort_by_key(|t| t.0);

    // If no acoustic turns were found, create a fallback single turn
    if all_turns.is_empty() {
        return Ok(vec![DiarizedTurn {
            speaker_id: if two_channels { "speaker_you" } else { "speaker_room_1" }.to_string(),
            speaker_name: if two_channels { "You" } else { "Speaker 1" }.to_string(),
            start_ms: 0,
            end_ms: 1000,
            channel: if two_channels { 0 } else { 1 },
            text: raw_transcript.trim().to_string(),
            snippet_path: None,
            candidate_snippets: Vec::new(),
            current_snippet_idx: 0,
        }]);
    }

    // Consolidate consecutive turns by the same speaker if gap is small (< 1500ms)
    let mut consolidated: Vec<RawTurn> = Vec::new();
    for t in all_turns {
        if let Some(last) = consolidated.last_mut() {
            if last.3 == t.3 && t.0.saturating_sub(last.1) <= 1500 {
                last.1 = t.1.max(last.1);
                if last.5.is_none() {
                    last.5 = t.5;
                }
                if last.6.is_empty() {
                    last.6 = t.6;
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
        let intervals: Vec<_> = consolidated.iter().map(|t| (t.0, t.1)).collect();
        let cached = cached.filter(|text| text.covers_text());
        let mut reused_count = 0;
        for (turn_index, t) in consolidated.iter().enumerate() {
            crate::meeting_job::check_current()?;
            let source = if t.2 == 0 { mic_samples } else { sys_samples };
            let mut start_ms = t.0.saturating_sub(250);
            let mut end_ms = t.1.saturating_add(250);
            if !two_channels {
                for other in &consolidated {
                    if other.3 == t.3 {
                        continue;
                    }
                    if other.1 <= t.0 {
                        start_ms = start_ms.max(other.1);
                    } else if other.0 >= t.1 {
                        end_ms = end_ms.min(other.0);
                    } else {
                        // Shared-mic overlap cannot be isolated by padding.
                        // Keep the assigned interval without adding more speech.
                        start_ms = start_ms.max(t.0);
                        end_ms = end_ms.min(t.1);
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
                balanced = crate::audio_preprocess::balance_turn_level(&source[start..end]);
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
                .map(Ok)
                .unwrap_or_else(|| transcribe(audio, sample_rate))
                .map_err(|e| format!("Could not transcribe {} at {}–{} ms: {e}", t.4, t.0, t.1))?;
            {
                let text = text.trim().to_string();
                let noise_phrase = t.2 == 0
                    && is_stock_phrase(&text)
                    && crate::denoise::sustained_voice_ms(audio, sample_rate).is_ok_and(|ms| ms < MIN_VOICE_MS);
                if noise_phrase {
                    log::info!("[DIARIZE] Dropped \"{text}\" at {} ms: no voice under it", t.0);
                }
                if !text.is_empty() && !noise_phrase {
                    per_turn.push(DiarizedTurn {
                        speaker_id: t.3.clone(),
                        speaker_name: t.4.clone(),
                        start_ms: t.0,
                        end_ms: t.1,
                        channel: t.2,
                        text,
                        snippet_path: t.5.clone(),
                        candidate_snippets: t.6.clone(),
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
            speaker_id: first.3.clone(),
            speaker_name: first.4.clone(),
            start_ms: first.0,
            end_ms: first.1,
            channel: first.2,
            text: raw_transcript.trim().to_string(),
            snippet_path: first.5.clone(),
            candidate_snippets: first.6.clone(),
            current_snippet_idx: 0,
        }]);
    }

    // Duration-weighted assignment of sentences to speech turns
    let total_chars: usize = sentences.iter().map(|s| s.len().max(1)).sum();
    let total_dur_ms: u64 = consolidated.iter().map(|t| t.1.saturating_sub(t.0).max(1000)).sum();

    let mut turn_texts: Vec<Vec<String>> = vec![Vec::new(); consolidated.len()];
    let mut cum_chars = 0usize;

    for sent in &sentences {
        let sent_mid = cum_chars + (sent.len() / 2);
        cum_chars += sent.len();

        let progress = if total_chars > 0 {
            sent_mid as f64 / total_chars as f64
        } else {
            0.0
        };

        // Find corresponding turn based on cumulative duration
        let target_turn_idx = {
            let mut cum_dur = 0u64;
            let mut matched_idx = 0;
            for (idx, t) in consolidated.iter().enumerate() {
                let dur = t.1.saturating_sub(t.0).max(1000);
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
                speaker_id: t.3,
                speaker_name: t.4,
                start_ms: t.0,
                end_ms: t.1,
                channel: t.2,
                text: joined_text,
                snippet_path: t.5,
                candidate_snippets: t.6,
                current_snippet_idx: 0,
            });
        }
    }

    if result_turns.is_empty() {
        result_turns.push(DiarizedTurn {
            speaker_id: if two_channels { "speaker_you" } else { "speaker_room_1" }.to_string(),
            speaker_name: if two_channels { "You" } else { "Speaker 1" }.to_string(),
            start_ms: 0,
            end_ms: 1000,
            channel: if two_channels { 0 } else { 1 },
            text: raw_transcript.trim().to_string(),
            snippet_path: None,
            candidate_snippets: Vec::new(),
            current_snippet_idx: 0,
        });
    }

    Ok(result_turns)
}

/// Splits the call channel into speakers: Nemotron-3 Diarization when its model
/// is installed, otherwise energy segmentation + acoustic clustering.
fn split_remote_speakers(sys_samples: &[f32], sample_rate: u32) -> (Vec<AudioTurnSegment>, Vec<SpeakerProfile>) {
    split_remote_speakers_hint(sys_samples, sample_rate, None)
}
fn split_remote_speakers_hint(
    sys_samples: &[f32],
    sample_rate: u32,
    expected: Option<usize>,
) -> (Vec<AudioTurnSegment>, Vec<SpeakerProfile>) {
    if sys_samples.is_empty() {
        return (Vec::new(), Vec::new());
    }
    if crate::neural_diarizer::model_path().is_some() {
        let neural = crate::audio_preprocess::mono_16k(sys_samples, sample_rate)
            .and_then(|pcm| crate::neural_diarizer::diarize_and_refine_16k(&pcm, false, expected));
        match neural {
            Ok(turns) if !turns.is_empty() => {
                return turns_to_segments(&turns, sys_samples, sample_rate);
            }
            Ok(_) => log::info!("[DIARIZE] Nemotron-3 found no speech on the call channel; using energy segmentation"),
            Err(e) => log::warn!("[DIARIZE] Nemotron-3 failed ({e}); using acoustic clustering"),
        }
    }
    if crate::meeting_job::check_current().is_err() {
        return (Vec::new(), Vec::new());
    }
    let mut turns = detect_channel_speech_segments(sys_samples, sample_rate, 1, 0.015);
    let profiles = cluster_remote_turns(&mut turns, 0.40);
    if let Ok(pcm) = crate::audio_preprocess::mono_16k(sys_samples, sample_rate) {
        let labels = turns
            .iter()
            .map(|t| crate::neural_diarizer::SpeakerTurn {
                start_ms: t.start_sample as u64 * 1000 / sample_rate as u64,
                end_ms: t.end_sample as u64 * 1000 / sample_rate as u64,
                speaker: t.cluster_id,
            })
            .collect();
        let refined = refine_with_voiceprints(labels, &pcm, false, expected);
        return turns_to_segments(&refined, sys_samples, sample_rate);
    }
    (turns, profiles)
}

/// Splits a room recording into speakers: like [`split_remote_speakers`], but
/// with the voiceprint check ([`crate::neural_diarizer::split_mixed_speakers`])
/// that separates similar voices the separator heard as one person. Also
/// returns the diarizer's raw segments (empty without the neural model), which
/// keep overlapping speech for [`add_overlap_lines`].
fn split_room_speakers(
    samples: &[f32],
    sample_rate: u32,
    expected: Option<usize>,
) -> (
    Vec<AudioTurnSegment>,
    Vec<SpeakerProfile>,
    Vec<crate::neural_diarizer::SpeakerTurn>,
) {
    let fallback = |samples, sample_rate| {
        let (turns, profiles) = split_remote_speakers(samples, sample_rate);
        (turns, profiles, Vec::new())
    };
    if crate::meeting_job::check_current().is_err() {
        return (Vec::new(), Vec::new(), Vec::new());
    }
    if samples.is_empty() || crate::neural_diarizer::model_path().is_none() {
        return fallback(samples, sample_rate);
    }
    let pcm = match crate::audio_preprocess::mono_16k(samples, sample_rate) {
        Ok(pcm) => pcm,
        Err(_) => return fallback(samples, sample_rate),
    };
    match crate::neural_diarizer::diarize_and_refine_16k_with_raw(&pcm, true, expected) {
        Ok((turns, raw)) if !turns.is_empty() => {
            let (turns, profiles) = turns_to_segments(&turns, samples, sample_rate);
            (turns, profiles, raw)
        }
        _ => fallback(samples, sample_rate),
    }
}

/// "Just one person": every turn is the same speaker. The count hint alone is
/// soft (it never fuses voices that sound clearly different), but the user
/// said so, and a mic moved or a cough still splits one voice into several.
/// The speaker heard longest names the merged one; overlap lines are dropped.
pub(crate) fn as_one_speaker(
    mut turns: Vec<AudioTurnSegment>,
    profiles: Vec<SpeakerProfile>,
) -> (Vec<AudioTurnSegment>, Vec<SpeakerProfile>) {
    let Some(mut keep) = profiles.iter().max_by_key(|p| p.total_duration_ms).cloned() else {
        return (turns, profiles);
    };
    keep.turn_count = profiles.iter().map(|p| p.turn_count).sum();
    keep.total_duration_ms = profiles.iter().map(|p| p.total_duration_ms).sum();
    for t in &mut turns {
        t.cluster_id = 0;
    }
    (turns, vec![keep])
}

/// settings.json key: give each speaker in a two-speaker overlap their own line
/// (on unless turned off in Settings → Meetings).
pub const SEPARATE_OVERLAPS_KEY: &str = "meeting_separate_overlaps";

fn separate_overlaps_enabled() -> bool {
    crate::mcp_server::read_settings()
        .and_then(|v| v.get(SEPARATE_OVERLAPS_KEY)?.as_bool())
        .unwrap_or(true)
}

/// Rewrites a room recording's turns so two people talking at once read as
/// each one's own line ([`crate::overlap_separation::add_overlap_lines`]).
/// Needs the diarizer's raw segments and the speaker recognition model. Any
/// failure keeps the turns as they were: a meeting never fails over this.
fn add_overlap_lines(
    turns: Vec<DiarizedTurn>,
    samples: &[f32],
    sample_rate: u32,
    raw: &[crate::neural_diarizer::SpeakerTurn],
    transcriber: TurnTranscriber<'_>,
) -> Vec<DiarizedTurn> {
    if raw.is_empty() || turns.is_empty() || !separate_overlaps_enabled() {
        return turns;
    }
    let engine = crate::speaker_embedding::get_speaker_engine();
    if !engine.lock().map(|e| e.uses_neural_model()).unwrap_or(false) {
        return turns;
    }
    let started = std::time::Instant::now();
    let result = crate::audio_preprocess::mono_16k(samples, sample_rate).and_then(|pcm| {
        let mut separator = crate::voice_separation::Separator::new()?;
        let mut separate = |audio: &[f32]| separator.separate(audio);
        let mut embed = |audio: &[f32]| {
            crate::meeting_job::check_current().ok()?;
            engine.lock().ok()?.compute_embedding(audio, 16_000).ok()
        };
        let mut transcribe = |audio: &[f32]| transcriber(audio, 16_000);
        let mut tools = crate::overlap_separation::OverlapTools {
            separate: &mut separate,
            embed: &mut embed,
            transcribe: &mut transcribe,
        };
        crate::overlap_separation::add_overlap_lines(turns.clone(), &pcm, raw, &mut tools)
    });
    match result {
        Ok((out, report)) => {
            log::info!(
                "[OVERLAP] {} two-speaker overlaps, {} given per-speaker lines ({} lines) in {:.1}s",
                report.regions,
                report.used,
                report.lines,
                started.elapsed().as_secs_f64()
            );
            out
        }
        Err(e) => {
            log::warn!("[OVERLAP] Overlapping speech left as it was: {e}");
            turns
        }
    }
}

/// Checks the separator's speakers against voiceprints (CAM++): on a room
/// recording (`split`), splits a speaker holding two clearly different voices;
/// then merges speakers that are one voice and folds in fragment speakers.
/// Missing fingerprints leave speakers intact.
pub(crate) fn refine_with_voiceprints(
    turns: Vec<crate::neural_diarizer::SpeakerTurn>,
    pcm: &[f32],
    split: bool,
    expected: Option<usize>,
) -> Vec<crate::neural_diarizer::SpeakerTurn> {
    let engine = crate::speaker_embedding::get_speaker_engine();
    let neural = engine.lock().map(|e| e.uses_neural_model()).unwrap_or(false);
    let mut voiceprint = |audio: &[f32]| {
        if !neural || crate::meeting_job::check_current().is_err() {
            return None;
        }
        engine.lock().ok()?.compute_embedding(audio, 16_000).ok()
    };
    let turns = if split && neural {
        crate::neural_diarizer::split_mixed_speakers(turns, pcm, &mut voiceprint)
    } else {
        turns
    };
    let turns = crate::neural_diarizer::merge_voices_with_hint(turns, pcm, &mut voiceprint, expected);
    if !crate::diar_refine::enabled() {
        return turns;
    }
    // Second pass: pooled voiceprints catch the speakers the first pass could not
    // print (many short turns) and fold true fragments into their neighbours.
    let (turns, report) = crate::diar_refine::refine(
        turns,
        pcm,
        &mut voiceprint,
        &crate::diar_refine::RefineOptions { expected },
    );
    if report.speakers_in != report.speakers_out {
        log::info!(
            "[DIARIZE] Re-clustering: {} -> {} speakers ({} merged, {} folded in)",
            report.speakers_in,
            report.speakers_out,
            report.merged.len(),
            report.absorbed.len()
        );
    }
    turns
}

/// Builds channel-1 turn segments and one profile per speaker from neural turns.
fn turns_to_segments(
    turns: &[crate::neural_diarizer::SpeakerTurn],
    samples: &[f32],
    sample_rate: u32,
) -> (Vec<AudioTurnSegment>, Vec<SpeakerProfile>) {
    let to_sample = |ms: u64| ((ms as u128 * sample_rate as u128 / 1000) as usize).min(samples.len());
    let segments: Vec<AudioTurnSegment> = turns
        .iter()
        .filter_map(|t| {
            let (s, e) = (to_sample(t.start_ms), to_sample(t.end_ms));
            (e > s).then(|| AudioTurnSegment {
                channel: 1,
                start_sample: s,
                end_sample: e,
                start_ms: t.start_ms,
                end_ms: t.end_ms,
                features: extract_acoustic_features(&samples[s..e], sample_rate),
                cluster_id: t.speaker,
            })
        })
        .collect();
    let n = segments.iter().map(|s| s.cluster_id + 1).max().unwrap_or(0);
    let profiles = (0..n)
        .map(|i| {
            let mine: Vec<&AudioTurnSegment> = segments.iter().filter(|s| s.cluster_id == i).collect();
            let longest = mine.iter().max_by_key(|s| s.end_ms - s.start_ms);
            SpeakerProfile {
                speaker_id: format!("speaker_remote_{}", i + 1),
                speaker_name: if n == 1 {
                    "Remote Participant".to_string()
                } else {
                    format!("Speaker {}", i + 1)
                },
                channel: 1,
                features: longest.map(|s| s.features.clone()).unwrap_or_default(),
                embedding: Vec::new(),
                turn_count: mine.len(),
                total_duration_ms: mine.iter().map(|s| s.end_ms - s.start_ms).sum(),
                snippet_path: None,
                candidate_snippets: Vec::new(),
            }
        })
        .collect();
    (segments, profiles)
}

/// Transcribes one turn's audio; an empty success means no speech, an error
/// aborts completion so the caller keeps the stereo source for recovery.
/// A turn before it becomes a `DiarizedTurn`: start and end ms, channel,
/// speaker id, text, snippet path, and the passages merged into it.
type RawTurn = (u64, u64, u8, String, String, Option<String>, Vec<String>);
pub type TurnTranscriber<'a> = &'a mut dyn FnMut(&[f32], u32) -> Result<String, String>;
/// An owned `TurnTranscriber`, built once per meeting.
pub type BoxedTurnTranscriber<'a> = Box<dyn FnMut(&[f32], u32) -> Result<String, String> + 'a>;

/// Convenience pipeline: loads a recorded WAV (mono or stereo), extracts channels,
/// detects speech segments, clusters remote callers, extracts 3s snippets, and aligns text.
pub fn diarize_meeting_recording(
    wav_path: &Path,
    raw_transcript: &str,
    snippets_dir: &Path,
    meeting_id: i64,
) -> Result<Vec<DiarizedTurn>, String> {
    diarize_meeting_recording_with(wav_path, raw_transcript, snippets_dir, meeting_id, None, false)
}

/// Decode directly into microphone/call channels without a third full buffer.
fn read_meeting_channels(wav_path: &Path) -> Result<(Vec<f32>, Vec<f32>, u32), String> {
    read_capture_channels(wav_path, false)
}

fn read_capture_channels(wav_path: &Path, room: bool) -> Result<(Vec<f32>, Vec<f32>, u32), String> {
    let mut reader = hound::WavReader::open(wav_path)
        .map_err(|e| format!("Could not open meeting audio {}: {e}", wav_path.display()))?;
    let spec = reader.spec();
    let sample_rate = spec.sample_rate;
    let channels = spec.channels;
    if sample_rate == 0 || channels == 0 {
        return Err("Meeting audio has an invalid sample rate or channel count".into());
    }
    // Read directly into the channels: do not retain another full stereo copy,
    // and never silently skip corrupt samples and shift the channels' alignment.
    let mut mic_samples = Vec::new();
    let mut sys_samples = Vec::new();
    let target_rate = sample_rate.min(16_000);
    let mut mic_resampler = crate::audio_preprocess::StreamingResampler::with_target(sample_rate, target_rate, 10_240)?;
    let mut sys_resampler = crate::audio_preprocess::StreamingResampler::with_target(sample_rate, target_rate, 10_240)?;
    let mut mic_packet = Vec::with_capacity(10_240);
    let mut sys_packet = Vec::with_capacity(10_240);
    let mut frame_sum = 0.0;
    let mut sample_count = 0;
    let mut push = |idx: usize, sample: f32| -> Result<(), String> {
        if !sample.is_finite() {
            return Err("Meeting audio contains a non-finite sample".into());
        }
        sample_count += 1;
        if room {
            frame_sum += sample / channels as f32;
            if (idx + 1).is_multiple_of(channels as usize) {
                mic_packet.push(frame_sum);
                frame_sum = 0.0;
            }
        } else {
            match idx % channels as usize {
                0 => mic_packet.push(sample),
                1 => sys_packet.push(sample),
                _ => {}
            }
        }
        if (idx + 1).is_multiple_of(channels as usize) && mic_packet.len() >= 10_240 {
            mic_samples.extend(mic_resampler.push(&mic_packet)?);
            sys_samples.extend(sys_resampler.push(&sys_packet)?);
            mic_packet.clear();
            sys_packet.clear();
        }
        Ok(())
    };
    match spec.sample_format {
        hound::SampleFormat::Float => {
            for (idx, sample) in reader.samples::<f32>().enumerate() {
                push(idx, sample.map_err(|e| format!("Could not read meeting audio: {e}"))?)?;
            }
        }
        hound::SampleFormat::Int => {
            let max_val = (1i64 << (spec.bits_per_sample.max(1) - 1)) as f32;
            for (idx, sample) in reader.samples::<i32>().enumerate() {
                let sample = sample.map_err(|e| format!("Could not read meeting audio: {e}"))?;
                push(idx, (sample as f32 / max_val).clamp(-1.0, 1.0))?;
            }
        }
    }

    if sample_count % channels as usize != 0 {
        return Err("Meeting audio ends with an incomplete sample frame".into());
    }
    mic_samples.extend(mic_resampler.push(&mic_packet)?);
    sys_samples.extend(sys_resampler.push(&sys_packet)?);
    mic_samples.extend(mic_resampler.finish()?);
    sys_samples.extend(sys_resampler.finish()?);
    Ok((mic_samples, sys_samples, target_rate))
}

/// Like [`diarize_meeting_recording`], but transcribes each detected turn from its
/// own channel with `transcriber` instead of distributing `raw_transcript`.
/// `in_person`: a one-microphone room recording, where everyone (the user
/// included) is on the one track.
pub fn diarize_meeting_recording_with(
    wav_path: &Path,
    raw_transcript: &str,
    snippets_dir: &Path,
    meeting_id: i64,
    transcriber: Option<TurnTranscriber<'_>>,
    in_person: bool,
) -> Result<Vec<DiarizedTurn>, String> {
    diarize_meeting_recording_with_hint(
        wav_path,
        raw_transcript,
        snippets_dir,
        meeting_id,
        transcriber,
        in_person,
        None,
    )
}

pub fn diarize_meeting_recording_with_hint(
    wav_path: &Path,
    raw_transcript: &str,
    snippets_dir: &Path,
    meeting_id: i64,
    transcriber: Option<TurnTranscriber<'_>>,
    in_person: bool,
    expected: Option<usize>,
) -> Result<Vec<DiarizedTurn>, String> {
    if in_person {
        let me = crate::commands::meetings::open_connection()
            .ok()
            .and_then(|conn| crate::commands::my_voice::my_voice_embedding(&conn));
        return diarize_in_person_recording_hint(
            wav_path,
            raw_transcript,
            snippets_dir,
            meeting_id,
            transcriber,
            me.as_deref(),
            expected,
        );
    }
    let (mic_samples, sys_samples, sample_rate) = read_meeting_channels(wav_path)?;

    let (mic_turns, mic_noise) = keep_voiced_turns(
        detect_channel_speech_segments(&mic_samples, sample_rate, 0, 0.015),
        &mic_samples,
        sample_rate,
    );
    let (remote_turns, mut remote_profiles) = split_remote_speakers_hint(
        &sys_samples,
        sample_rate,
        expected.map(|n| n.saturating_sub(usize::from(!mic_turns.is_empty())).max(1)),
    );
    identify_speakers(
        &mut remote_profiles,
        &remote_turns,
        &sys_samples,
        &mic_samples,
        sample_rate,
        snippets_dir,
        meeting_id,
    );

    align_turns(
        &TurnAlignment {
            mic_turns: &mic_turns,
            remote_turns: &remote_turns,
            remote_profiles: &remote_profiles,
            raw_transcript,
            snippets_dir,
            meeting_id,
            mic_samples: &mic_samples,
            sys_samples: &sys_samples,
            sample_rate,
            two_channels: true,
            cached: None,
            mic_noise: &mic_noise,
        },
        transcriber,
    )
}

/// A room recording: the separator splits the one track into speakers, the
/// one matching `me` (the user's voiceprint from "Your voice") becomes "You"
/// and the rest are vault names or Speaker 1, 2, …
pub fn diarize_in_person_recording(
    wav_path: &Path,
    raw_transcript: &str,
    snippets_dir: &Path,
    meeting_id: i64,
    transcriber: Option<TurnTranscriber<'_>>,
    me: Option<&[f32]>,
) -> Result<Vec<DiarizedTurn>, String> {
    diarize_in_person_recording_hint(
        wav_path,
        raw_transcript,
        snippets_dir,
        meeting_id,
        transcriber,
        me,
        None,
    )
}
fn diarize_in_person_recording_hint(
    wav_path: &Path,
    raw_transcript: &str,
    snippets_dir: &Path,
    meeting_id: i64,
    transcriber: Option<TurnTranscriber<'_>>,
    me: Option<&[f32]>,
    expected: Option<usize>,
) -> Result<Vec<DiarizedTurn>, String> {
    let (samples, _, sample_rate) = read_capture_channels(wav_path, true)?;
    let samples = &samples[..];
    let (turns, profiles, raw) = split_room_speakers(samples, sample_rate, expected);
    let (turns, mut profiles, raw) = if expected == Some(1) {
        let (turns, profiles) = as_one_speaker(turns, profiles);
        (turns, profiles, Vec::new())
    } else {
        (turns, profiles, raw)
    };
    let mut transcriber = transcriber;
    // One track: no other channel to check clips against for crosstalk.
    identify_speakers(
        &mut profiles,
        &turns,
        samples,
        &[],
        sample_rate,
        snippets_dir,
        meeting_id,
    );

    let you = me.and_then(|me| find_you(&profiles, me, crate::speaker_embedding::match_threshold()));
    if let Some(idx) = you {
        log::info!(
            "[DIARIZE] In person: {} is you (voiceprint match)",
            profiles[idx].speaker_id
        );
    }
    name_room_speakers(&mut profiles, you);

    // The user's turns go on channel 0, as on a call: the UI shows them as
    // "You", and they are never offered for the speaker vault.
    let (mut you_turns, others): (Vec<AudioTurnSegment>, Vec<AudioTurnSegment>) =
        turns.into_iter().partition(|t| Some(t.cluster_id) == you);
    for t in &mut you_turns {
        t.channel = 0;
    }
    let aligned = align_turns(
        &TurnAlignment {
            mic_noise: &[],
            mic_turns: &you_turns,
            remote_turns: &others,
            remote_profiles: &profiles,
            raw_transcript,
            snippets_dir,
            meeting_id,
            mic_samples: samples,
            sys_samples: samples,
            sample_rate,
            two_channels: false,
            cached: None,
        },
        transcriber.as_mut().map(|t| &mut **t as TurnTranscriber<'_>),
    )?;
    Ok(match transcriber {
        Some(transcriber) => add_overlap_lines(aligned, samples, sample_rate, &raw, transcriber),
        None => aligned,
    })
}

/// A decoded room recording being imported.
#[derive(Clone, Copy)]
pub struct RoomRecording<'a> {
    pub samples: &'a [f32],
    pub sample_rate: u32,
    pub snippets_dir: &'a Path,
    /// Names this import's speaker snippets.
    pub stamp: i64,
    /// The transcript decoded beside the speaker separation.
    pub cached: &'a crate::meeting_transcript::TimedTranscript,
}

/// Finalize a transcript-first import using an already decoded room recording.
/// A concurrent neural run (its tidy turns and raw segments, as
/// `diarize_16k_with_raw` returns them) is reused; ambiguous text is still
/// decoded per speaker.
pub fn finish_room_import(
    room: &RoomRecording,
    transcriber: TurnTranscriber<'_>,
    expected: Option<usize>,
    neural: Option<Result<crate::neural_diarizer::TurnsAndRaw, String>>,
) -> Result<Vec<DiarizedTurn>, String> {
    let RoomRecording {
        samples, sample_rate, ..
    } = *room;
    crate::meeting_job::check_current()?;
    let memory = |step: &str| crate::memory::maybe_log_process_memory_with_sizes(&format!("room import: {step}"), &[]);
    memory("start");
    let (turns, mut profiles, raw) =
        if let Some(Ok((turns, raw))) = neural.filter(|r| r.as_ref().is_ok_and(|(t, _)| !t.is_empty())) {
            let pcm = crate::audio_preprocess::mono_16k(samples, sample_rate)?;
            let turns = refine_with_voiceprints(turns, &pcm, true, expected);
            memory("voiceprints refined");
            let (turns, profiles) = turns_to_segments(&turns, samples, sample_rate);
            (turns, profiles, raw)
        } else {
            split_room_speakers(samples, sample_rate, expected)
        };
    memory("segments");
    let turns = finish_room_segments(room, &mut *transcriber, turns, &mut profiles)?;
    let turns = add_overlap_lines(turns, samples, sample_rate, &raw, transcriber);
    memory("overlaps");
    Ok(turns)
}

/// [`finish_room_import`] with speaker turns already refined (as the worker
/// returns them), for the memory probe.
#[cfg(test)]
pub(crate) fn finish_room_import_refined(
    room: &RoomRecording,
    transcriber: TurnTranscriber<'_>,
    turns: Vec<crate::neural_diarizer::SpeakerTurn>,
) -> Result<Vec<DiarizedTurn>, String> {
    let RoomRecording {
        samples, sample_rate, ..
    } = *room;
    let (segments, mut profiles) = turns_to_segments(&turns, samples, sample_rate);
    finish_room_segments(room, transcriber, segments, &mut profiles)
}

/// Names a room recording's speakers and transcribes their turns.
fn finish_room_segments(
    room: &RoomRecording,
    transcriber: TurnTranscriber<'_>,
    turns: Vec<AudioTurnSegment>,
    profiles: &mut [SpeakerProfile],
) -> Result<Vec<DiarizedTurn>, String> {
    let RoomRecording {
        samples,
        sample_rate,
        snippets_dir,
        stamp,
        cached,
    } = *room;
    let memory = |step: &str| crate::memory::maybe_log_process_memory_with_sizes(&format!("room import: {step}"), &[]);
    crate::meeting_job::check_current()?;
    identify_speakers(profiles, &turns, samples, &[], sample_rate, snippets_dir, stamp);
    memory("speakers identified");
    crate::meeting_job::check_current()?;
    let me = crate::commands::meetings::open_connection()
        .ok()
        .and_then(|conn| crate::commands::my_voice::my_voice_embedding(&conn));
    let you = me
        .as_deref()
        .and_then(|me| find_you(profiles, me, crate::speaker_embedding::match_threshold()));
    name_room_speakers(profiles, you);
    let (mut you_turns, others): (Vec<AudioTurnSegment>, Vec<AudioTurnSegment>) =
        turns.into_iter().partition(|t| Some(t.cluster_id) == you);
    for turn in &mut you_turns {
        turn.channel = 0;
    }
    let longest = you_turns
        .iter()
        .chain(&others)
        .map(|t| t.end_ms.saturating_sub(t.start_ms))
        .max()
        .unwrap_or(0);
    let aligned = align_turns(
        &TurnAlignment {
            mic_noise: &[],
            mic_turns: &you_turns,
            remote_turns: &others,
            remote_profiles: profiles,
            raw_transcript: &cached.text,
            snippets_dir,
            meeting_id: stamp,
            mic_samples: samples,
            sys_samples: samples,
            sample_rate,
            two_channels: false,
            cached: Some(cached),
        },
        Some(transcriber),
    );
    crate::memory::maybe_log_process_memory_with_sizes(
        "room import: turns aligned",
        &[
            ("turns", you_turns.len() + others.len()),
            ("longest_turn_ms", longest as usize),
        ],
    );
    aligned
}

/// The speaker whose voiceprint is closest to the user's, if close enough.
fn find_you(profiles: &[SpeakerProfile], me: &[f32], threshold: f32) -> Option<usize> {
    profiles
        .iter()
        .enumerate()
        .filter(|(_, p)| !p.embedding.is_empty())
        .map(|(i, p)| (i, crate::speaker_embedding::cosine_similarity(&p.embedding, me)))
        .filter(|(_, sim)| *sim >= threshold)
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

/// Names in-person speakers: the user "You", vault matches keep their names,
/// everyone else is Speaker 1, 2, … in order of who spoke first (there is no
/// "remote participant" in a room).
fn name_room_speakers(profiles: &mut [SpeakerProfile], you: Option<usize>) {
    let mut n = 0;
    for (idx, p) in profiles.iter_mut().enumerate() {
        if Some(idx) == you {
            p.speaker_id = "speaker_you".to_string();
            p.speaker_name = "You".to_string();
        } else if p.speaker_id.starts_with("speaker_remote_") {
            n += 1;
            p.speaker_id = format!("speaker_remote_{n}");
            p.speaker_name = format!("Speaker {n}");
        }
    }
}

/// Picks voice clips for each speaker, builds their voiceprints, and gives
/// speakers in the speaker vault their names. `crosstalk_samples` is the other
/// channel of a call (clips where it also has speech are avoided), or empty.
fn identify_speakers(
    remote_profiles: &mut [SpeakerProfile],
    remote_turns: &[AudioTurnSegment],
    sys_samples: &[f32],
    mic_samples: &[f32],
    sample_rate: u32,
    snippets_dir: &Path,
    meeting_id: i64,
) {
    // Query enrolled vault speaker profiles for cross-meeting recognition
    // Every voiceprint of every person (a person matches by their closest one),
    // and the samples the user said were not them.
    let (vault_speakers, rejected) = crate::commands::meetings::open_connection()
        .map(|conn| {
            (
                crate::commands::voice_bank::load_voiceprints(&conn),
                crate::commands::voice_bank::load_rejections(&conn),
            )
        })
        .unwrap_or_default();

    // Vault person id -> (profile index, similarity): one person per meeting cluster.
    let mut vault_links: std::collections::HashMap<String, (usize, f32)> = std::collections::HashMap::new();

    // Extract candidate snippets and compute embeddings for remote profiles
    for (idx, profile) in remote_profiles.iter_mut().enumerate() {
        if crate::meeting_job::check_current().is_err() {
            break;
        }
        let cluster_turns: Vec<AudioTurnSegment> =
            remote_turns.iter().filter(|t| t.cluster_id == idx).cloned().collect();

        let cands = extract_candidate_snippets(
            sys_samples,
            mic_samples,
            &cluster_turns,
            sample_rate,
            snippets_dir,
            &format!("snippet_{}_{}", meeting_id, profile.speaker_id),
            3,
        );

        if let Some(first) = cands.first() {
            profile.snippet_path = Some(first.clone());

            // The voiceprint comes from all of this caller's speech, not the 3 s
            // playback clip: more speech, fewer missed matches (see
            // MIN_VOICEPRINT_SECONDS).
            let voice_path = voice_sample_path(first);
            if let Some(secs) = write_voice_sample(sys_samples, sample_rate, &cluster_turns, &voice_path) {
                if secs >= crate::speaker_embedding::MIN_VOICEPRINT_SECONDS {
                    if let Some(emb) = crate::speaker_embedding::embedding_from_wav(&voice_path.to_string_lossy()) {
                        profile.embedding = emb;
                    }
                } else {
                    log::info!(
                        "[INFO] Cluster {}: {:.1}s of speech, too little for a reliable voiceprint (need {:.0}s); not voice-matched",
                        profile.speaker_id, secs, crate::speaker_embedding::MIN_VOICEPRINT_SECONDS
                    );
                }
            }
        }
        profile.candidate_snippets = cands;

        // Auto-match against enrolled speaker vault: only with a neural speaker
        // model. The acoustic fallback scores different people ~0.98 alike and
        // would merge them; without a model, people are linked by name only.
        let neural = crate::speaker_embedding::get_speaker_engine()
            .lock()
            .map(|e| e.uses_neural_model())
            .unwrap_or(false);
        if neural && !profile.embedding.is_empty() && !vault_speakers.is_empty() {
            if let Some((v_id, v_name, sim)) = crate::commands::voice_bank::best_person(
                &profile.embedding,
                &vault_speakers,
                &rejected,
                crate::speaker_embedding::match_threshold(),
            ) {
                log::info!(
                    "[INFO] Auto-recognized speaker: cluster {} matched enrolled vault speaker '{}' ({}) (similarity: {:.3})",
                    profile.speaker_id, v_name, v_id, sim
                );
                // Two different callers in one meeting are two people: if a
                // person already matched an earlier cluster better, keep that.
                let better_elsewhere = vault_links.get(&v_id).map(|(_, s)| *s >= sim).unwrap_or(false);
                if !better_elsewhere {
                    vault_links.insert(v_id.clone(), (idx, sim));
                    profile.speaker_id = v_id;
                    profile.speaker_name = v_name;
                }
            }
        }
    }

    // Undo weaker links that a later, closer cluster took over.
    for (idx, profile) in remote_profiles.iter_mut().enumerate() {
        if crate::meeting_job::check_current().is_err() {
            break;
        }
        if let Some((winner, _)) = vault_links.get(&profile.speaker_id) {
            if *winner != idx {
                profile.speaker_id = format!("speaker_remote_{}", idx + 1);
                profile.speaker_name = format!("Speaker {}", idx + 1);
            }
        }
    }
}

/// Decode imported mixed audio using the same validation as room diarization.
pub fn read_room_audio(path: &Path) -> Result<(Vec<f32>, u32), String> {
    let (samples, _, rate) = read_capture_channels(path, true)?;
    Ok((samples, rate))
}

#[cfg(test)]
mod tests;
