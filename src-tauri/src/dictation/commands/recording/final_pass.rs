//! The transcription of the whole saved recording, once it has stopped.

use super::*;

/// The GGUF final pass transcribes the saved recording in one go up to this
/// length, and in overlapping windows beyond it.
pub(super) const FINAL_PASS_FULL_MAX_SAMPLES: usize = 16_000 * 240; // 4 minutes
pub(super) const FINAL_PASS_CHUNK_SAMPLES: usize = 16_000 * 180; // 3 minutes
pub(super) const FINAL_PASS_OVERLAP_SAMPLES: usize = 16_000 * 2;

pub(super) fn load_recording_for_final_pass(path: &str) -> Result<Vec<f32>, String> {
    let mut mono = crate::audio::audio_decode::decode_audio_mono_16k(Path::new(path))?;

    // Give the model a clean trailing boundary without asking VAD to remove
    // anything.
    mono.extend(std::iter::repeat_n(0.0_f32, 16000 * 400 / 1000));
    audio_preprocess::preprocess_assembled_speech_16k(&mut mono);

    if mono.is_empty() {
        Err("Saved recording contained no audio samples".to_string())
    } else {
        Ok(mono)
    }
}

/// Transcribes a whole saved recording (Granite's and Cohere's final pass), in overlapping
/// windows when it is long, merging the words the windows share.
pub(super) fn transcribe_final_pass(
    manager: &Arc<std::sync::Mutex<crate::speech::gguf_asr::GgufAsrManager>>,
    audio: Vec<f32>,
    cancel: Option<&Arc<std::sync::atomic::AtomicBool>>,
) -> Result<String, String> {
    let priority = crate::speech::lanes::priority_of(manager);
    transcribe_final_pass_chunks(&audio, cancel.map(Arc::as_ref), |chunk| {
        // Locked per chunk: a meeting lets a dictation in between chunks.
        let _turn = capture_plan::meeting_turn(&priority, cancel)?;
        let mut manager = manager.lock().map_err(|_| "ASR lock poisoned".to_string())?;
        match cancel {
            Some(cancel) => manager.transcribe_chunk_cancellable(chunk, 16000, cancel),
            None => manager.transcribe_chunk(chunk, 16000, None),
        }
    })
}

/// The stretches of a saved recording that Whisper's final pass reads.
pub(super) fn final_pass_speech(
    vad_arc: &Arc<std::sync::Mutex<crate::speech::vad::VADManager>>,
    audio: &[f32],
    padding_ms: usize,
    threshold: f32,
) -> Result<Vec<(f32, f32)>, String> {
    vad_arc
        .lock_or_recover()
        .get_dictation_speech_timestamps(audio, padding_ms, threshold, threshold * 0.5)
}

/// Whisper's final pass over a saved recording: the speech VAD finds, through
/// the higher-accuracy decoder.
pub(super) fn whisper_final_pass(
    whisper_arc: &Arc<std::sync::Mutex<crate::speech::whisper::WhisperManager>>,
    vad_arc: &Arc<std::sync::Mutex<crate::speech::vad::VADManager>>,
    path: &str,
    prompt: Option<&str>,
    cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    decoding: crate::speech::whisper::Decoding,
) -> Result<String, String> {
    whisper_final_pass_with(
        whisper_arc,
        cancel.as_ref(),
        || {
            log::info!("[I/O] Loading audio file: {}", path);
            crate::audio::audio_decode::decode_audio_mono_16k(Path::new(path))
        },
        |audio_data, padding, threshold| final_pass_speech(vad_arc, audio_data, padding, threshold),
        |whisper, chunk| {
            whisper
                .transcribe_full(chunk, prompt, cancel.clone(), decoding)
                .map(|result| result.text)
        },
    )
}

pub(super) fn whisper_final_pass_with<W>(
    whisper_arc: &Arc<std::sync::Mutex<W>>,
    cancel: Option<&Arc<std::sync::atomic::AtomicBool>>,
    load_audio: impl FnOnce() -> Result<Vec<f32>, String>,
    find_speech: impl FnOnce(&[f32], usize, f32) -> Result<Vec<(f32, f32)>, String>,
    mut transcribe_chunk: impl FnMut(&mut W, &[f32]) -> Result<String, String>,
) -> Result<String, String> {
    if let Some(cancel) = cancel {
        crate::meetings::meeting_job::check(cancel.as_ref())?;
    }
    let mut audio_data = load_audio()?;

    // Pad 400ms of silence so trailing words aren't clipped by VAD or Whisper
    audio_data.extend(std::iter::repeat_n(0.0_f32, 16000 * 400 / 1000));

    // Universal preprocess on the saved 16 kHz WAV (same chain as file speech assembly).
    audio_preprocess::preprocess_assembled_speech_16k(&mut audio_data);

    log::info!("[PROCESSING] Applying VAD filtering for Whisper...");
    // For short recordings (< 4s, likely a single word or phrase), use a
    // more permissive VAD threshold and wider padding so short utterances
    // aren't accidentally filtered out.
    let audio_duration_s = audio_data.len() as f32 / 16000.0;
    let (vad_padding, vad_threshold) = if audio_duration_s < 4.0 {
        log::info!(
            "[VAD] Short recording ({:.1}s) — using permissive threshold",
            audio_duration_s
        );
        (800_usize, 0.2_f32)
    } else {
        (500_usize, 0.35_f32)
    };
    let finding_speech = std::time::Instant::now();
    let timestamps = find_speech(&audio_data, vad_padding, vad_threshold)?;
    log::info!(
        "[TIMING] Whisper speech detection {}ms",
        finding_speech.elapsed().as_millis()
    );

    let clean = if timestamps.is_empty() {
        log::info!("[VAD] No speech segments found, passing full audio to Whisper as fallback");
        audio_data
    } else {
        let mut clean = Vec::new();
        for (start, end) in timestamps {
            let s = (start * 16000.0) as usize;
            let e = (end * 16000.0) as usize;
            clean.extend_from_slice(&audio_data[s.min(audio_data.len())..e.min(audio_data.len())]);
        }
        // Do not retain both the original meeting and its speech-only copy
        // while the decoder allocates its own working buffers.
        drop(audio_data);
        clean
    };

    let priority = crate::speech::lanes::priority_of(whisper_arc);
    transcribe_final_pass_chunks(&clean, cancel.map(Arc::as_ref), |chunk| {
        let _turn = capture_plan::meeting_turn(&priority, cancel)?;
        let mut whisper = whisper_arc.lock_or_recover();
        transcribe_chunk(&mut whisper, chunk)
    })
}

pub(super) fn transcribe_final_pass_chunks(
    audio: &[f32],
    cancel: Option<&std::sync::atomic::AtomicBool>,
    mut transcribe: impl FnMut(&[f32]) -> Result<String, String>,
) -> Result<String, String> {
    if let Some(cancel) = cancel {
        crate::meetings::meeting_job::check(cancel)?;
    }
    if audio.len() <= FINAL_PASS_FULL_MAX_SAMPLES {
        let text = transcribe(audio)?;
        if let Some(cancel) = cancel {
            crate::meetings::meeting_job::check(cancel)?;
        }
        return Ok(text);
    }

    let mut merged = String::new();
    for (start, end) in overlapping_audio_ranges(audio.len(), FINAL_PASS_CHUNK_SAMPLES) {
        if let Some(cancel) = cancel {
            crate::meetings::meeting_job::check(cancel)?;
        }
        let text = transcribe(&audio[start..end])?;
        append_transcript_with_word_overlap(&mut merged, &text);
    }
    if let Some(cancel) = cancel {
        crate::meetings::meeting_job::check(cancel)?;
    }
    Ok(merged)
}

pub(crate) fn overlapping_audio_ranges(length: usize, chunk_samples: usize) -> Vec<(usize, usize)> {
    assert!(chunk_samples > FINAL_PASS_OVERLAP_SAMPLES);
    let mut ranges = Vec::new();
    let mut start = 0;
    while start < length {
        let end = (start + chunk_samples).min(length);
        ranges.push((start, end));
        if end == length {
            break;
        }
        start = end - FINAL_PASS_OVERLAP_SAMPLES;
    }
    ranges
}
