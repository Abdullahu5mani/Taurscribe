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

/// Whether a meeting dictation is active. Mutated only while holding `AUDIO`
/// so `feed_stereo` can never append after `take` clears it.
static ON: AtomicBool = AtomicBool::new(false);
static AUDIO: Mutex<Vec<f32>> = Mutex::new(Vec::new());

/// Called by the meeting capture with each interleaved [mic, call] chunk.
pub fn feed_stereo(interleaved: &[f32]) {
    if !ON.load(Ordering::Acquire) {
        return;
    }
    let mut audio = AUDIO.lock_or_recover();
    if !ON.load(Ordering::Relaxed) {
        return;
    }
    if audio.len() < MAX_SECONDS * RATE as usize {
        audio.extend(interleaved.iter().step_by(2));
    }
}

pub fn is_on() -> bool {
    ON.load(Ordering::Acquire)
}

fn enable() {
    let mut audio = AUDIO.lock_or_recover();
    audio.clear();
    ON.store(true, Ordering::Release);
}

fn start() -> Result<(), String> {
    if !crate::meeting_live::snapshot().active {
        return Err("No meeting is recording.".into());
    }
    enable();
    Ok(())
}

/// Ends the dictation and hands back its audio (mono, `RATE`).
fn take() -> Vec<f32> {
    let mut audio = AUDIO.lock_or_recover();
    ON.store(false, Ordering::Release);
    std::mem::take(&mut *audio)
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
    if audio.len() < RATE as usize / 2 || !crate::dictation_speech::has_speech(&audio, RATE)? {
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
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Barrier};

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn only_the_mic_channel_is_kept_and_only_while_dictating() {
        let _guard = TEST_LOCK.lock_or_recover();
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

    #[test]
    fn concurrent_feed_and_take_never_orphans_or_drops_completed_samples() {
        let _guard = TEST_LOCK.lock_or_recover();
        let _ = take();

        const ROUNDS: usize = 200;
        const CHUNKS_PER_ROUND: usize = 128;
        let round_start = Arc::new(Barrier::new(2));
        let round_end = Arc::new(Barrier::new(2));
        let started_chunks = Arc::new(AtomicUsize::new(0));
        let completed_chunks = Arc::new(AtomicUsize::new(0));

        let start_b = round_start.clone();
        let end_b = round_end.clone();
        let started = started_chunks.clone();
        let completed = completed_chunks.clone();
        let feeder = std::thread::spawn(move || {
            for round in 0..ROUNDS {
                start_b.wait();
                let base = (round * CHUNKS_PER_ROUND) as f32;
                for i in 0..CHUNKS_PER_ROUND {
                    started.store(i + 1, Ordering::Release);
                    feed_stereo(&[base + i as f32, -1.0]);
                    completed.store(i + 1, Ordering::Release);
                }
                end_b.wait();
            }
        });

        for round in 0..ROUNDS {
            started_chunks.store(0, Ordering::Release);
            completed_chunks.store(0, Ordering::Release);
            enable();
            round_start.wait();
            // Collide `take()` with different points inside the feeder's loop.
            let target = round % 32;
            while started_chunks.load(Ordering::Acquire) < target {
                std::hint::spin_loop();
            }
            let min_expected = completed_chunks.load(Ordering::Acquire);
            let taken = take();
            round_end.wait();

            assert!(!is_on());
            // An in-flight `feed_stereo` must either land in `taken` or observe
            // `ON == false` under `AUDIO` — never leave orphaned samples behind.
            assert!(
                take().is_empty(),
                "round {round}: feed_stereo orphaned samples after take()"
            );
            assert!(
                taken.len() >= min_expected && taken.len() <= CHUNKS_PER_ROUND,
                "round {round}: got {} samples (expected {}..={})",
                taken.len(),
                min_expected,
                CHUNKS_PER_ROUND
            );
            let base = (round * CHUNKS_PER_ROUND) as f32;
            let expected: Vec<f32> = (0..taken.len()).map(|i| base + i as f32).collect();
            assert_eq!(taken, expected, "round {round}: unexpected sample sequence");
        }

        feeder.join().unwrap();
    }
}
