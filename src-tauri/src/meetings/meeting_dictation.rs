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
use crate::app::lock::Recover as _;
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

/// `is_call`: the meeting recording is a call, whose capture feeds your
/// microphone's own channel here (`feed_stereo`). An in-person meeting has one
/// microphone for the whole room and nothing feeds it here, so a dictation
/// would silently come back empty: it is refused instead.
fn start(is_call: bool) -> Result<(), String> {
    if !crate::meetings::meeting_live::snapshot().active {
        return Err("No meeting is recording.".into());
    }
    if !is_call {
        return Err(
            "Dictation isn't available during an in-person meeting: the room's microphone is recording it.".into(),
        );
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
    start(crate::dictation::commands::recording::capture_plan::CapturePlan::session_is_call())
}

/// The words heard ("" when nothing was said) and the history row holding
/// them, which the UI updates with the finished text.
#[derive(Debug, Default, serde::Serialize)]
pub struct HeardText {
    pub text: String,
    pub history_id: Option<i64>,
}

/// Transcribes the dictation and saves it to your dictations. The UI then
/// applies replacements, clean-up and snippets, and pastes the result.
/// `vocabulary`: the words of the app profile it is dictated into.
#[tauri::command]
pub async fn stop_meeting_dictation(app: AppHandle, vocabulary: Option<Vec<String>>) -> Result<HeardText, String> {
    let audio = take();
    let extra = vocabulary.unwrap_or_default();
    let heard = tauri::async_runtime::spawn_blocking(move || transcribe_and_save(&app, audio, extra))
        .await
        .map_err(|e| e.to_string())??;
    // The UI pastes this text next: allow one `type_text` for it.
    if !heard.text.trim().is_empty() {
        crate::dictation::commands::recording::mint_paste_grant();
    }
    Ok(heard)
}

/// Drops a dictation without transcribing it (Escape, or the meeting ended).
#[tauri::command]
pub fn cancel_meeting_dictation() {
    let _ = take();
}

fn transcribe_and_save(app: &AppHandle, audio: Vec<f32>, profile_vocabulary: Vec<String>) -> Result<HeardText, String> {
    // Under half a second is a stray tap of the hotkey.
    if audio.len() < RATE as usize / 2 || !crate::dictation::dictation_speech::has_speech(&audio, RATE)? {
        return Ok(HeardText::default());
    }
    let started = std::time::Instant::now();
    let state = app.state::<crate::app::state::AudioState>();
    // Keeps the engine loaded while transcribing: the meeting may stop or be
    // cancelled meanwhile, and an unload or model switch then must wait.
    let _model_operation = state.begin_model_operation()?;
    let engine = *state.active_engine.lock_or_recover();
    let audio16 = crate::audio::audio_preprocess::resample_mono_to_16k(&audio, RATE)?;
    // Counts as a dictation, so the meeting's catch-up and processing wait.
    let _first = crate::speech::asr_priority::shared().foreground();
    let (mut vocabulary, _) = crate::dictation::context::load_custom_vocabulary_from_settings();
    vocabulary.extend(profile_vocabulary);
    let prompt = crate::dictation::context::build_dynamic_prompt(&vocabulary, None);
    let text = hear(&audio16, |piece| match state.gguf_manager(engine) {
        Some(gguf) => gguf.lock_or_recover().transcribe_chunk(piece, 16_000, None),
        None => state
            .whisper
            .lock_or_recover()
            .transcribe_audio_data(piece, prompt.as_deref()),
    })?;
    if text.trim().is_empty() {
        return Ok(HeardText::default());
    }
    let text = crate::dictation::context::apply_custom_vocabulary_casing(&text, &vocabulary);
    let created_at = chrono::Utc::now().to_rfc3339();
    let history_id = crate::library::commands::history::ensure_history_db()
        .ok()
        .and_then(|conn| {
            crate::library::commands::history::insert_history(
                &conn,
                &crate::library::commands::history::NewHistoryRow {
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
            )
            .ok()
        });
    Ok(HeardText { text, history_id })
}

/// What the speech engine hears in `audio` (16 kHz), asked a piece at a time,
/// each a length it handles well, cut at a pause. A piece nobody speaks in (a
/// pause to think) isn't sent: asked about silence, Whisper answers "Thank you".
fn hear(audio: &[f32], mut engine: impl FnMut(&[f32]) -> Result<String, String>) -> Result<String, String> {
    let mut text = String::new();
    let mut offset = 0usize;
    while offset < audio.len() {
        let rest = &audio[offset..];
        let len = crate::speech::live_chunks::piece_end(rest, 16_000)
            .unwrap_or(rest.len())
            .clamp(1, rest.len());
        let piece = &rest[..len];
        offset += len;
        // Speech was found in the whole recording, so a lone piece has it.
        if len < audio.len() && !crate::dictation::dictation_speech::has_speech(piece, 16_000)? {
            continue;
        }
        let words = crate::app::utils::clean_transcript(&engine(piece)?);
        if !words.trim().is_empty() {
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(words.trim());
        }
    }
    Ok(text)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Barrier};

    /// Every test that reads or flips the switch holds this, in any module.
    pub(crate) static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn jfk() -> Vec<f32> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../taurscribe-runtime/samples/jfk.wav");
        crate::audio::audio_decode::decode_audio_mono_f32(&path).unwrap().0
    }

    /// The noise of a quiet room: nobody speaking.
    fn room(seconds: f32) -> Vec<f32> {
        let mut seed = 12345_u32;
        (0..(seconds * 16000.0) as usize)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                ((seed >> 8) as f32 / 16777216.0 * 2.0 - 1.0) * 0.001
            })
            .collect()
    }

    /// Stands in for Whisper, which answers "Thank you." to a quiet room.
    fn words_or_thank_you(piece: &[f32]) -> Result<String, String> {
        let loud = piece.iter().any(|s| s.abs() > 0.01);
        Ok(if loud { "words" } else { "Thank you." }.to_string())
    }

    #[test]
    fn a_pause_to_think_types_no_words_nobody_said() {
        for audio in [
            [jfk(), room(12.0), jfk()].concat(),
            [jfk(), vec![0.0; 16_000 * 12], jfk()].concat(),
            [jfk(), room(3.0)].concat(),
        ] {
            let text = hear(&audio, words_or_thank_you).unwrap();
            assert!(text.starts_with("Words") && !text.contains("Thank"), "{text}");
        }
    }

    #[test]
    fn a_short_quiet_word_after_a_long_pause_is_still_heard() {
        let speech = jfk();
        let word: Vec<f32> = speech[16_000 * 3 / 10..16_000 * 8 / 10]
            .iter()
            .map(|s| s * 0.1)
            .collect();
        let audio = [speech, room(12.0), word.clone(), room(1.0)].concat();
        let mut heard_the_word = false;
        hear(&audio, |piece| {
            heard_the_word |= piece.windows(word.len()).any(|w| w == word);
            Ok("words".to_string())
        })
        .unwrap();
        assert!(heard_the_word);
    }

    /// The whole recording was checked for speech before it is cut: a short
    /// one that is a single piece is not judged again on its 16 kHz copy.
    #[test]
    fn a_recording_of_one_piece_is_always_heard() {
        assert_eq!(hear(&room(1.0), |_| Ok("Yes.".to_string())).unwrap(), "Yes.");
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "Requires the installed Whisper small.en model; runs native inference."]
    fn whisper_types_no_words_nobody_said_in_a_pause() {
        let models = std::env::var("TAURSCRIBE_TEST_MODELS").expect("--models");
        let root = crate::library::storage::app_data_root().unwrap();
        std::fs::create_dir_all(&root).unwrap();
        let _ = std::os::unix::fs::symlink(models, root.join("models"));
        let mut whisper = crate::speech::whisper::WhisperManager::new();
        whisper.initialize(Some("small.en-q5_1"), false).unwrap();
        for audio in [jfk(), [jfk(), room(12.0), jfk()].concat()] {
            let text = hear(&audio, |piece| whisper.transcribe_audio_data(piece, None)).unwrap();
            println!("{text}");
            for made_up in ["thank you", "yeah", "you you"] {
                assert!(!text.to_lowercase().contains(made_up), "{text}");
            }
        }
    }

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
        assert!(start(true).is_err());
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
