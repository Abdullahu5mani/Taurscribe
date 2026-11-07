//! Dictating while a meeting records.
//!
//! Only one recording runs at a time, so the dictation hotkey can't start its
//! own while a call is being recorded. It doesn't need to: the call's capture
//! already has your microphone on its own channel (echo-cancelled, so the
//! call's audio isn't in it). While a dictation is on, that channel is copied
//! here as well; at the end it's transcribed ahead of the meeting's own work
//! (a dictation goes first, see `asr_priority`), saved to your dictations and
//! returned for the app to paste. The meeting recording carries on throughout
//! and keeps your words, as it would anyway.
use crate::lock::Recover as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use tauri::{AppHandle, Manager};

/// The capture's rate (audio_dual_channel records at 48 kHz).
const RATE: u32 = 48_000;
/// Long enough for any dictation; a forgotten one stops growing here.
const MAX_SECONDS: usize = 300;

static ON: AtomicBool = AtomicBool::new(false);
static AUDIO: Mutex<Vec<f32>> = Mutex::new(Vec::new());

/// Called by the meeting capture with each interleaved [mic, call] chunk.
pub fn feed_stereo(interleaved: &[f32]) {
    if !ON.load(Ordering::Relaxed) {
        return;
    }
    let mut audio = AUDIO.lock_or_recover();
    if audio.len() < MAX_SECONDS * RATE as usize {
        audio.extend(interleaved.iter().step_by(2));
    }
}

pub fn is_on() -> bool {
    ON.load(Ordering::Relaxed)
}

fn start() -> Result<(), String> {
    if !crate::meeting_live::snapshot().active {
        return Err("No meeting is recording.".into());
    }
    AUDIO.lock_or_recover().clear();
    ON.store(true, Ordering::Relaxed);
    Ok(())
}

/// Ends the dictation and hands back its audio (mono, `RATE`).
fn take() -> Vec<f32> {
    ON.store(false, Ordering::Relaxed);
    std::mem::take(&mut *AUDIO.lock_or_recover())
}

#[tauri::command]
pub fn start_meeting_dictation() -> Result<(), String> {
    start()
}

/// Transcribes the dictation and saves it to your dictations; returns the
/// text to paste ("" when nothing was said).
#[tauri::command]
pub async fn stop_meeting_dictation(app: AppHandle) -> Result<String, String> {
    let audio = take();
    tauri::async_runtime::spawn_blocking(move || transcribe_and_save(&app, audio))
        .await
        .map_err(|e| e.to_string())?
}

/// Drops a dictation without transcribing it (Escape, or the meeting ended).
#[tauri::command]
pub fn cancel_meeting_dictation() {
    let _ = take();
}

fn transcribe_and_save(app: &AppHandle, audio: Vec<f32>) -> Result<String, String> {
    // Under half a second is a stray tap of the hotkey.
    if audio.len() < RATE as usize / 2 || !crate::dictation_speech::has_speech(&audio, RATE).unwrap_or(true) {
        return Ok(String::new());
    }
    let started = std::time::Instant::now();
    let state = app.state::<crate::state::AudioState>();
    let engine = *state.active_engine.lock_or_recover();
    let audio16 = crate::audio_preprocess::resample_mono_to_16k(&audio, RATE)?;
    // Counts as a dictation, so the meeting's catch-up and processing wait.
    let _first = crate::asr_priority::shared().foreground();
    let mut text = String::new();
    // Pieces the engine handles well, cut at pauses.
    let mut offset = 0usize;
    while offset < audio16.len() {
        let rest = &audio16[offset..];
        let len = crate::live_chunks::piece_end(rest, 16_000)
            .unwrap_or(rest.len())
            .clamp(1, rest.len());
        let piece = &rest[..len];
        let words = match state.gguf_manager(engine) {
            Some(gguf) => gguf.lock_or_recover().transcribe_chunk(piece, 16_000, None)?,
            None => state.whisper.lock_or_recover().transcribe_audio_data(piece, None)?,
        };
        let words = crate::utils::clean_transcript(&words);
        if !words.trim().is_empty() {
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(words.trim());
        }
        offset += len;
    }
    if text.trim().is_empty() {
        return Ok(String::new());
    }
    let created_at = chrono::Utc::now().to_rfc3339();
    if let Ok(conn) = crate::commands::history::ensure_history_db() {
        let _ = crate::commands::history::insert_history(
            &conn,
            &crate::commands::history::NewHistoryRow {
                created_at: &created_at,
                transcript: &text,
                engine: engine.id(),
                duration_ms: Some((audio.len() as u64 * 1000 / RATE as u64) as i64),
                grammar_llm_used: false,
                processing_time_ms: Some(started.elapsed().as_millis() as i64),
                model_id: None,
                audio_source: Some("microphone"),
                source_path: None,
                import_method: None,
                job_id: None,
            },
        );
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_mic_channel_is_kept_and_only_while_dictating() {
        let _ = take();
        feed_stereo(&[0.1, 0.9, 0.2, 0.9]);
        assert!(take().is_empty());
        ON.store(true, Ordering::Relaxed);
        feed_stereo(&[0.1, 0.9, 0.2, 0.9, 0.3, 0.9]);
        assert_eq!(take(), [0.1, 0.2, 0.3]);
        assert!(!is_on());
        // No meeting recording: nothing to dictate into.
        assert!(start().is_err());
    }
}
