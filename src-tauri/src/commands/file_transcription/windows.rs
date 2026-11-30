use super::{
    emit_progress, ensure_not_cancelled, record_chunk_timing, wait_for_background, FileEngines,
    FileProgressStatus,
};
use crate::audio_preprocess;
use crate::types::ASREngine;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::AppHandle;

/// Where to end a window: the quietest 20 ms frame in its last eighth, so the
/// cut falls in a pause rather than through a word.
pub(crate) fn quiet_cut(window: &[f32]) -> usize {
    const FRAME: usize = 320; // 20 ms at 16 kHz
    let search = window.len() / 8;
    if search < FRAME {
        return window.len();
    }
    let mut best = (f32::INFINITY, window.len());
    let mut at = window.len() - search;
    while at + FRAME <= window.len() {
        let energy: f32 = window[at..at + FRAME].iter().map(|s| s * s).sum();
        if energy < best.0 {
            best = (energy, at + FRAME / 2);
        }
        at += FRAME;
    }
    best.1
}

/// Keep only one resampled ASR window while decoding, including a final short
/// window. Windows end at a quiet point (see `quiet_cut`), so they are up to
/// `window_samples` long. The callback receives source-frame progress for the UI.
pub(crate) fn stream_file_windows<F, C>(
    path: &Path,
    window_samples: usize,
    mut check_cancelled: C,
    mut on_window: F,
) -> Result<(u64, u32), String>
where
    F: FnMut(Vec<f32>, u64, Option<u64>) -> Result<(), String>,
    C: FnMut() -> Result<(), String>,
{
    if window_samples == 0 {
        return Err("Audio window must not be empty".into());
    }
    let mut pending = Vec::<f32>::new();
    let mut resampler: Option<audio_preprocess::StreamingResampler> = None;
    let (frames, rate) = crate::audio_decode::decode_audio_mono_stream(
        path,
        |samples, source_rate, decoded_so_far, expected_frames| {
            check_cancelled()?;
            if resampler.is_none() {
                resampler = Some(audio_preprocess::StreamingResampler::new(source_rate)?);
            }
            pending.extend_from_slice(&resampler.as_mut().unwrap().push(samples)?);
            while pending.len() >= window_samples {
                check_cancelled()?;
                let cut = quiet_cut(&pending[..window_samples]);
                on_window(pending.drain(..cut).collect(), decoded_so_far, expected_frames)?;
            }
            Ok(())
        },
    )?;
    if let Some(mut resampler) = resampler {
        pending.extend_from_slice(&resampler.finish()?);
    }
    if !pending.is_empty() {
        check_cancelled()?;
        on_window(pending, frames, Some(frames))?;
    }
    Ok((frames, rate))
}

pub(crate) fn prepare_file_window_edges(mono: &mut Vec<f32>) {
    // DC bias raises the adaptive RMS floor; correct it before either gate.
    audio_preprocess::remove_dc(mono);
    audio_preprocess::trim_file_buffer_edges_16k(mono);
}

pub(crate) fn transcribe_file_window(
    app: &AppHandle,
    path: &str,
    active_engine: ASREngine,
    engines: &FileEngines,
    cancel: &Arc<AtomicBool>,
    mut mono: Vec<f32>,
) -> Result<String, String> {
    let whisper = &engines.whisper;
    emit_progress(app, path, 20, FileProgressStatus::DetectingSpeech, None);
    prepare_file_window_edges(&mut mono);

    ensure_not_cancelled(app, path, cancel)?;

    emit_progress(app, path, 30, FileProgressStatus::DetectingSpeech, None);

    // ── Energy VAD: only feed detected speech to ASR (file drop) ───────────────
    // Adaptive RMS thresholding finds speech regions; silent gaps are dropped.
    let mono_samples = mono.len();
    let mut speech_audio = crate::vad::assemble_speech_audio(&mono, Some(cancel)).map_err(|e| {
        if e == "Transcription cancelled" {
            emit_progress(app, path, 0, FileProgressStatus::Cancelled, Some("Cancelled by user".to_string()));
        }
        e
    })?;
    drop(mono);

    // Universal chain on speech-only buffer (HPF / RNNoise if noisy / level assist / clamp).
    audio_preprocess::preprocess_assembled_speech_16k(&mut speech_audio);

    if speech_audio.is_empty() {
        log::info!(
            "[FILE_TRANSCRIBE] No speech detected after VAD — skipping ASR ({}s audio)",
            mono_samples as f32 / 16000.0
        );
        return Ok(String::new());
    }

    log::info!(
        "[FILE_TRANSCRIBE] Assembled {:.1}s of speech from {:.1}s of audio ({} silence dropped)",
        speech_audio.len() as f32 / 16000.0,
        mono_samples as f32 / 16000.0,
        if mono_samples > speech_audio.len() {
            format!("{:.1}s", (mono_samples - speech_audio.len()) as f32 / 16000.0)
        } else {
            "none".to_string()
        }
    );

    emit_progress(app, path, 50, FileProgressStatus::Transcribing, None);

    let (custom_vocab, context_bias_enabled) = crate::context::load_custom_vocabulary_from_settings();
    emit_progress(app, path, 51, FileProgressStatus::Transcribing, None);
    // File jobs run on a worker thread. On macOS, active-window context uses
    // the Accessibility API and must not be queried from this thread. Custom
    // vocabulary remains safe and still provides the intended decoder bias.
    let dynamic_prompt = crate::context::build_dynamic_prompt(&custom_vocab, None);
    if context_bias_enabled {
        log::info!("[FILE_TRANSCRIBE] Active-window context bias skipped for worker-thread file transcription");
    }
    emit_progress(app, path, 52, FileProgressStatus::Transcribing, None);

    let text = match active_engine {
        // Whisper: chunked so the user can cancel between segments (long files).
        ASREngine::Whisper => {
            const WHISPER_CHUNK_SAMPLES: usize = 16000 * 180; // 3 minutes
            let total_w = (speech_audio.len() + WHISPER_CHUNK_SAMPLES - 1).max(1) / WHISPER_CHUNK_SAMPLES;
            let mut parts: Vec<String> = Vec::new();

            for (i, raw_chunk) in speech_audio.chunks(WHISPER_CHUNK_SAMPLES).enumerate() {
                ensure_not_cancelled(app, path, cancel)?;

                let percent = 50 + ((i as f32 / total_w as f32) * 45.0) as u8;
                emit_progress(app, path, percent, FileProgressStatus::Transcribing, None);

                crate::memory::maybe_log_process_memory_with_sizes(
                    "file transcription whisper chunk",
                    &[
                        ("chunk_index", i + 1),
                        ("total_chunks", total_w),
                        ("chunk_samples", raw_chunk.len()),
                        ("chunk_audio_bytes", std::mem::size_of_val(raw_chunk)),
                    ],
                );
                let _priority = wait_for_background(app, path, cancel)?;
                let mut w = whisper
                    .try_lock()
                    .map_err(|_| "Whisper engine is busy loading or processing another request".to_string())?;
                emit_progress(app, path, 53, FileProgressStatus::Transcribing, None);
                let started = std::time::Instant::now();
                let t = w.transcribe_audio_data(raw_chunk, dynamic_prompt.as_deref())?;
                let elapsed = started.elapsed();
                drop(w);
                ensure_not_cancelled(app, path, cancel)?;
                record_chunk_timing(app, path, raw_chunk.len(), elapsed);
                if !t.trim().is_empty() {
                    parts.push(t.trim().to_string());
                }
            }

            parts.join(" ")
        }

        // Chunk-based engines use bounded windows so cancellation stays responsive.
        ASREngine::Granite | ASREngine::Cohere => {
            // transcribe.cpp checks a cancel between its internal windows, so
            // these windows bound how long a cancel can take.
            const CHUNK_SAMPLES: usize = 16000 * 60;
            let chunk_samples = CHUNK_SAMPLES;
            let ranges = super::super::recording::overlapping_audio_ranges(speech_audio.len(), chunk_samples);
            let total_chunks = ranges.len().max(1);
            let mut merged = String::new();

            for (i, (start, end)) in ranges.into_iter().enumerate() {
                let raw_chunk = &speech_audio[start..end];
                ensure_not_cancelled(app, path, cancel)?;

                let percent = 50 + ((i as f32 / total_chunks as f32) * 45.0) as u8;
                emit_progress(app, path, percent, FileProgressStatus::Transcribing, None);

                crate::memory::maybe_log_process_memory_with_sizes(
                    "file transcription chunk",
                    &[
                        ("chunk_index", i + 1),
                        ("total_chunks", total_chunks),
                        ("chunk_samples", raw_chunk.len()),
                        ("chunk_audio_bytes", std::mem::size_of_val(raw_chunk)),
                    ],
                );

                let _priority = wait_for_background(app, path, cancel)?;
                emit_progress(app, path, percent, FileProgressStatus::Transcribing, None);
                let started = std::time::Instant::now();
                let t = {
                    let mut model = engines.gguf(active_engine)?.try_lock().map_err(|_| {
                        format!(
                            "{} engine is busy loading or processing another request",
                            active_engine.label()
                        )
                    })?;
                    model.transcribe_chunk_cancellable(raw_chunk, 16000, cancel)
                };
                let elapsed = started.elapsed();
                // A cancel that aborted the run mid-chunk reports "cancelled" like
                // one caught between chunks.
                let t = match t {
                    Err(e) if cancel.load(Ordering::Relaxed) => {
                        ensure_not_cancelled(app, path, cancel)?;
                        return Err(e);
                    }
                    other => other?,
                };
                // A cancel that arrived during the run still wins: discard the chunk
                // rather than finishing the file.
                ensure_not_cancelled(app, path, cancel)?;

                record_chunk_timing(app, path, raw_chunk.len(), elapsed);

                super::super::recording::append_transcript_with_word_overlap(&mut merged, &t);
            }

            merged
        }
    };

    Ok(text)
}
