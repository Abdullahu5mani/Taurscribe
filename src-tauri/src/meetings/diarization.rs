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

mod acoustics;
mod align;

pub use acoustics::{
    adaptive_speech_threshold, cluster_remote_turns, detect_channel_speech_segments, extract_3s_audio_snippet,
    extract_acoustic_features, extract_candidate_snippets, score_turn_purity, voice_sample_path, write_voice_sample,
};
pub(crate) use acoustics::{is_stock_phrase, keep_voiced_turns};
pub use align::split_into_sentences;
pub(crate) use align::{align_turns, TurnAlignment};

/// Splits the call channel into speakers: Nemotron-3 Diarization when its model
/// is installed, otherwise energy segmentation + acoustic clustering.
fn split_remote_speakers_hint(
    sys_samples: &[f32],
    sample_rate: u32,
    expected: Option<usize>,
) -> (Vec<AudioTurnSegment>, Vec<SpeakerProfile>) {
    if sys_samples.is_empty() {
        return (Vec::new(), Vec::new());
    }
    if crate::meetings::neural_diarizer::model_path().is_some() {
        let neural = crate::audio::audio_preprocess::mono_16k(sys_samples, sample_rate).and_then(|pcm| {
            crate::meetings::neural_diarizer::diarize_and_refine_16k_with_raw(&pcm, false, expected)
                .map(|(turns, _)| turns)
        });
        match neural {
            Ok(turns) if !turns.is_empty() => {
                return turns_to_segments(&turns, sys_samples, sample_rate);
            }
            Ok(_) => log::info!("[DIARIZE] Nemotron-3 found no speech on the call channel; using energy segmentation"),
            Err(e) => log::warn!("[DIARIZE] Nemotron-3 failed ({e}); using acoustic clustering"),
        }
    }
    if crate::meetings::meeting_job::check_current().is_err() {
        return (Vec::new(), Vec::new());
    }
    let mut turns = detect_channel_speech_segments(sys_samples, sample_rate, 1, 0.015);
    let profiles = cluster_remote_turns(&mut turns, 0.40);
    if let Ok(pcm) = crate::audio::audio_preprocess::mono_16k(sys_samples, sample_rate) {
        let labels = turns
            .iter()
            .map(|t| crate::meetings::neural_diarizer::SpeakerTurn {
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

/// Splits a room recording into speakers: like the call-channel split, but
/// with the voiceprint check ([`crate::meetings::neural_diarizer::split_mixed_speakers`])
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
    Vec<crate::meetings::neural_diarizer::SpeakerTurn>,
) {
    let fallback = |samples, sample_rate| {
        let (turns, profiles) = split_remote_speakers_hint(samples, sample_rate, None);
        (turns, profiles, Vec::new())
    };
    if crate::meetings::meeting_job::check_current().is_err() {
        return (Vec::new(), Vec::new(), Vec::new());
    }
    if samples.is_empty() || crate::meetings::neural_diarizer::model_path().is_none() {
        return fallback(samples, sample_rate);
    }
    let pcm = match crate::audio::audio_preprocess::mono_16k(samples, sample_rate) {
        Ok(pcm) => pcm,
        Err(_) => return fallback(samples, sample_rate),
    };
    match crate::meetings::neural_diarizer::diarize_and_refine_16k_with_raw(&pcm, true, expected) {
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
    crate::app::settings_file::read_settings()
        .and_then(|v| v.get(SEPARATE_OVERLAPS_KEY)?.as_bool())
        .unwrap_or(true)
}

/// Rewrites a room recording's turns so two people talking at once read as
/// each one's own line ([`crate::meetings::overlap_separation::add_overlap_lines`]).
/// Needs the diarizer's raw segments and the speaker recognition model. Any
/// failure keeps the turns as they were: a meeting never fails over this.
fn add_overlap_lines(
    turns: Vec<DiarizedTurn>,
    samples: &[f32],
    sample_rate: u32,
    raw: &[crate::meetings::neural_diarizer::SpeakerTurn],
    transcriber: TurnTranscriber<'_>,
) -> Vec<DiarizedTurn> {
    if raw.is_empty() || turns.is_empty() || !separate_overlaps_enabled() {
        return turns;
    }
    let engine = crate::meetings::speaker_embedding::get_speaker_engine();
    if !engine.lock().map(|e| e.uses_neural_model()).unwrap_or(false) {
        return turns;
    }
    let started = std::time::Instant::now();
    let result = crate::audio::audio_preprocess::mono_16k(samples, sample_rate).and_then(|pcm| {
        let mut separator = crate::meetings::voice_separation::Separator::new()?;
        let mut separate = |audio: &[f32]| separator.separate(audio);
        let mut embed = |audio: &[f32]| {
            crate::meetings::meeting_job::check_current().ok()?;
            engine.lock().ok()?.compute_embedding(audio, 16_000).ok()
        };
        let mut transcribe = |audio: &[f32]| transcriber(audio, 16_000);
        let mut tools = crate::meetings::overlap_separation::OverlapTools {
            separate: &mut separate,
            embed: &mut embed,
            transcribe: &mut transcribe,
        };
        crate::meetings::overlap_separation::add_overlap_lines(turns.clone(), &pcm, raw, &mut tools)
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
    turns: Vec<crate::meetings::neural_diarizer::SpeakerTurn>,
    pcm: &[f32],
    split: bool,
    expected: Option<usize>,
) -> Vec<crate::meetings::neural_diarizer::SpeakerTurn> {
    let engine = crate::meetings::speaker_embedding::get_speaker_engine();
    let neural = engine.lock().map(|e| e.uses_neural_model()).unwrap_or(false);
    let mut voiceprint = |audio: &[f32]| {
        if !neural || crate::meetings::meeting_job::check_current().is_err() {
            return None;
        }
        engine.lock().ok()?.compute_embedding(audio, 16_000).ok()
    };
    let turns = if split && neural {
        crate::meetings::neural_diarizer::split_mixed_speakers(turns, pcm, &mut voiceprint)
    } else {
        turns
    };
    crate::meetings::diar_refine::merge_voices(turns, pcm, &mut voiceprint, expected)
}

/// Builds channel-1 turn segments and one profile per speaker from neural turns.
fn turns_to_segments(
    turns: &[crate::meetings::neural_diarizer::SpeakerTurn],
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
pub type TurnTranscriber<'a> = &'a mut dyn FnMut(&[f32], u32) -> Result<String, String>;
/// An owned `TurnTranscriber`, built once per meeting.
pub type BoxedTurnTranscriber<'a> = Box<dyn FnMut(&[f32], u32) -> Result<String, String> + 'a>;

/// Decode directly into microphone/call channels without a third full buffer.
/// `room` mixes every channel into one track.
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
    let mut mic_resampler =
        crate::audio::audio_preprocess::StreamingResampler::with_target(sample_rate, target_rate, 10_240)?;
    let mut sys_resampler =
        crate::audio::audio_preprocess::StreamingResampler::with_target(sample_rate, target_rate, 10_240)?;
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
        let me = crate::meetings::commands::meetings::open_connection()
            .ok()
            .and_then(|conn| crate::meetings::commands::my_voice::my_voice_embedding(&conn));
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
    let (mic_samples, sys_samples, sample_rate) = read_capture_channels(wav_path, false)?;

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
pub fn diarize_in_person_recording_hint(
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

    let you = me.and_then(|me| find_you(&profiles, me, crate::meetings::speaker_embedding::match_threshold()));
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
    pub cached: &'a crate::meetings::meeting_transcript::TimedTranscript,
}

/// Finalize a transcript-first import using an already decoded room recording.
/// A concurrent neural run (its tidy turns and raw segments, as
/// `diarize_16k_with_raw` returns them) is reused; ambiguous text is still
/// decoded per speaker.
pub fn finish_room_import(
    room: &RoomRecording,
    transcriber: TurnTranscriber<'_>,
    expected: Option<usize>,
    neural: Option<Result<crate::meetings::neural_diarizer::TurnsAndRaw, String>>,
) -> Result<Vec<DiarizedTurn>, String> {
    let RoomRecording {
        samples, sample_rate, ..
    } = *room;
    crate::meetings::meeting_job::check_current()?;
    let memory =
        |step: &str| crate::app::memory::maybe_log_process_memory_with_sizes(&format!("room import: {step}"), &[]);
    memory("start");
    let (turns, profiles, raw) =
        if let Some(Ok((turns, raw))) = neural.filter(|r| r.as_ref().is_ok_and(|(t, _)| !t.is_empty())) {
            let pcm = crate::audio::audio_preprocess::mono_16k(samples, sample_rate)?;
            let turns = refine_with_voiceprints(turns, &pcm, true, expected);
            memory("voiceprints refined");
            let (turns, profiles) = turns_to_segments(&turns, samples, sample_rate);
            (turns, profiles, raw)
        } else {
            split_room_speakers(samples, sample_rate, expected)
        };
    let (turns, mut profiles, raw) = if expected == Some(1) {
        let (turns, profiles) = as_one_speaker(turns, profiles);
        (turns, profiles, Vec::new())
    } else {
        (turns, profiles, raw)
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
    turns: Vec<crate::meetings::neural_diarizer::SpeakerTurn>,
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
    let memory =
        |step: &str| crate::app::memory::maybe_log_process_memory_with_sizes(&format!("room import: {step}"), &[]);
    crate::meetings::meeting_job::check_current()?;
    identify_speakers(profiles, &turns, samples, &[], sample_rate, snippets_dir, stamp);
    memory("speakers identified");
    crate::meetings::meeting_job::check_current()?;
    let me = crate::meetings::commands::meetings::open_connection()
        .ok()
        .and_then(|conn| crate::meetings::commands::my_voice::my_voice_embedding(&conn));
    let you = me
        .as_deref()
        .and_then(|me| find_you(profiles, me, crate::meetings::speaker_embedding::match_threshold()));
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
    crate::app::memory::maybe_log_process_memory_with_sizes(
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
        .map(|(i, p)| {
            (
                i,
                crate::meetings::speaker_embedding::cosine_similarity(&p.embedding, me),
            )
        })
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
    let (vault_speakers, rejected) = crate::meetings::commands::meetings::open_connection()
        .map(|conn| {
            (
                crate::meetings::commands::voice_bank::load_voiceprints(&conn),
                crate::meetings::commands::voice_bank::load_rejections(&conn),
            )
        })
        .unwrap_or_default();

    // Vault person id -> (profile index, similarity): one person per meeting cluster.
    let mut vault_links: std::collections::HashMap<String, (usize, f32)> = std::collections::HashMap::new();

    // Extract candidate snippets and compute embeddings for remote profiles
    for (idx, profile) in remote_profiles.iter_mut().enumerate() {
        if crate::meetings::meeting_job::check_current().is_err() {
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
                if secs >= crate::meetings::speaker_embedding::MIN_VOICEPRINT_SECONDS {
                    if let Some(emb) =
                        crate::meetings::speaker_embedding::embedding_from_wav(&voice_path.to_string_lossy())
                    {
                        profile.embedding = emb;
                    }
                } else {
                    log::info!(
                        "[INFO] Cluster {}: {:.1}s of speech, too little for a reliable voiceprint (need {:.0}s); not voice-matched",
                        profile.speaker_id, secs, crate::meetings::speaker_embedding::MIN_VOICEPRINT_SECONDS
                    );
                }
            }
        }
        profile.candidate_snippets = cands;

        // Auto-match against enrolled speaker vault: only with a neural speaker
        // model. The acoustic fallback scores different people ~0.98 alike and
        // would merge them; without a model, people are linked by name only.
        let neural = crate::meetings::speaker_embedding::get_speaker_engine()
            .lock()
            .map(|e| e.uses_neural_model())
            .unwrap_or(false);
        if neural && !profile.embedding.is_empty() && !vault_speakers.is_empty() {
            if let Some((v_id, v_name, sim)) = crate::meetings::commands::voice_bank::best_person(
                &profile.embedding,
                &vault_speakers,
                &rejected,
                crate::meetings::speaker_embedding::match_threshold(),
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
        if crate::meetings::meeting_job::check_current().is_err() {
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
