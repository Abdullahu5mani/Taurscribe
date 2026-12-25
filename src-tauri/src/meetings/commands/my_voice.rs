//! "Your voice": a voiceprint of the user, recorded once by reading a passage
//! aloud. In-person meetings are one microphone, so this is how the speaker
//! who is the user gets labelled "You" (calls know it from the mic channel).

use crate::app::lock::Recover as _;
use crate::app::state::AudioState;
use crate::app::types::CommandResult;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, State};

/// Longest the setup records. The passage takes about 20 s to read; the user
/// presses Done (`stop_my_voice`) when they finish.
const RECORD_SECONDS: u64 = 40;
/// Least speech a usable voiceprint needs. More than a meeting voiceprint
/// (`MIN_VOICEPRINT_SECONDS`) because this one labels every in-person meeting.
const MIN_SPEECH_SECONDS: f32 = 8.0;
/// Loudness (RMS) above which audio counts as speech in both the live count
/// and `speech_only` (which also drops pauses properly).
const SPEECH_LEVEL: f32 = 0.015;

/// Set by `stop_my_voice` to end the recording early. Only one enrollment
/// runs at a time (`begin_voice_enrollment`).
static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);
/// One save of a waiting recording at a time.
static PENDING_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct MyVoiceStatus {
    pub enrolled: bool,
    pub active: bool,
    /// Seconds of speech the voiceprint was made from.
    pub speech_seconds: Option<f32>,
    pub created_at: Option<String>,
    /// Voiceprints need the speaker recognition model (Settings → Models).
    pub speaker_model_installed: bool,
    /// A recording is waiting for the speaker model to download; it is saved
    /// as the voiceprint as soon as the model arrives.
    pub pending: bool,
}

fn status(conn: &Connection) -> Result<MyVoiceStatus, String> {
    let row: Option<(f32, String)> = conn
        .query_row(
            "SELECT speech_seconds, created_at FROM my_voice WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    Ok(MyVoiceStatus {
        enrolled: row.is_some(),
        active: false,
        speech_seconds: row.as_ref().map(|r| r.0),
        created_at: row.map(|r| r.1),
        speaker_model_installed: super::meetings::speaker_model_installed(),
        pending: pending_path().map(|p| p.exists()).unwrap_or(false),
    })
}

/// Where a recording made before the speaker model downloaded waits (speech
/// only, mono f32 WAV).
fn pending_path() -> Result<PathBuf, String> {
    Ok(crate::library::storage::app_data_root()?.join("my-voice-pending.wav"))
}

fn write_pending(path: &std::path::Path, speech: &[f32], sample_rate: u32) -> Result<(), String> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let tmp = path.with_extension("wav.part");
    let mut writer = hound::WavWriter::create(&tmp, spec).map_err(|e| e.to_string())?;
    for &s in speech {
        writer.write_sample(s).map_err(|e| e.to_string())?;
    }
    writer.finalize().map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

fn read_pending(path: &std::path::Path) -> Result<(Vec<f32>, u32), String> {
    let mut reader = hound::WavReader::open(path).map_err(|e| e.to_string())?;
    let rate = reader.spec().sample_rate;
    let samples = reader
        .samples::<f32>()
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| e.to_string())?;
    Ok((samples, rate))
}

/// Makes and saves the voiceprint from `speech`.
fn save_voiceprint(speech: &[f32], sample_rate: u32) -> Result<MyVoiceStatus, (&'static str, String)> {
    let seconds = speech.len() as f32 / sample_rate.max(1) as f32;
    let embedding = crate::meetings::speaker_embedding::get_speaker_engine()
        .lock()
        .map_err(|e| ("voiceprint_failed", e.to_string()))?
        .compute_embedding(speech, sample_rate)
        .map_err(|e| ("voiceprint_failed", e))?;
    let conn = super::meetings::open_connection().map_err(|e| ("voiceprint_failed", e.into()))?;
    save(&conn, &embedding, seconds).map_err(|e| ("voiceprint_failed", e))?;
    if let Ok(path) = pending_path() {
        let _ = std::fs::remove_file(path);
    }
    status(&conn).map_err(|e| ("voiceprint_failed", e))
}

/// Saves a recording that was waiting for the speaker model, once the model
/// is installed. Tells the windows with `my-voice-saved`. Returns whether it
/// saved one.
pub fn finish_pending_my_voice(app: &AppHandle) -> bool {
    // Waits for another save rather than skipping it, so a recording written
    // while the download hook was checking is still picked up.
    let _one = PENDING_LOCK.lock_or_recover();
    let Ok(path) = pending_path() else { return false };
    if !path.exists() || !super::meetings::speaker_model_installed() {
        return false;
    }
    let result = read_pending(&path)
        .map_err(|e| ("voiceprint_failed", e))
        .and_then(|(speech, rate)| save_voiceprint(&speech, rate));
    match result {
        Ok(status) => {
            log::info!("[MY_VOICE] Saved the voiceprint recorded before the speaker model downloaded");
            let _ = app.emit(
                crate::app::events::MY_VOICE_SAVED,
                serde_json::json!({ "ok": true, "status": status }),
            );
            true
        }
        Err((_, e)) => {
            log::warn!("[MY_VOICE] Could not save the waiting recording: {e}");
            // A recording that cannot be read never will be; don't retry it forever.
            let _ = std::fs::remove_file(&path);
            let _ = app.emit(
                crate::app::events::MY_VOICE_SAVED,
                serde_json::json!({ "ok": false, "error": e }),
            );
            false
        }
    }
}

/// The saved voiceprint, if the user set one up.
pub fn my_voice_embedding(conn: &Connection) -> Option<Vec<f32>> {
    let json: String = conn
        .query_row("SELECT embedding_json FROM my_voice WHERE id = 1", [], |r| r.get(0))
        .ok()?;
    serde_json::from_str::<Vec<f32>>(&json).ok().filter(|e| !e.is_empty())
}

fn save(conn: &Connection, embedding: &[f32], speech_seconds: f32) -> Result<(), String> {
    let json = serde_json::to_string(embedding).map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT OR REPLACE INTO my_voice (id, embedding_json, speech_seconds, created_at) VALUES (1, ?1, ?2, ?3)",
        params![json, speech_seconds, chrono::Utc::now().to_rfc3339()],
    )
    .map_err(|e| format!("Could not save your voice: {e}"))?;
    Ok(())
}

/// Only the speech in `samples` (pauses dropped), and how many seconds that is.
fn speech_only(samples: &[f32], sample_rate: u32) -> (Vec<f32>, f32) {
    let segments = crate::meetings::diarization::detect_channel_speech_segments(samples, sample_rate, 0, SPEECH_LEVEL);
    let speech: Vec<f32> = segments
        .iter()
        .flat_map(|s| {
            samples[s.start_sample.min(samples.len())..s.end_sample.min(samples.len())]
                .iter()
                .copied()
        })
        .collect();
    let seconds = speech.len() as f32 / sample_rate.max(1) as f32;
    (speech, seconds)
}

#[tauri::command]
pub async fn get_my_voice(app: AppHandle, state: State<'_, AudioState>) -> Result<MyVoiceStatus, String> {
    let active = state.voice_enrollment_active.clone();
    tauri::async_runtime::spawn_blocking(move || {
        // A recording may still be waiting if the app closed before the
        // speaker model finished downloading.
        finish_pending_my_voice(&app);
        let mut status = status(&super::meetings::open_connection()?)?;
        status.active = active.load(std::sync::atomic::Ordering::Acquire);
        Ok(status)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn delete_my_voice() -> Result<MyVoiceStatus, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let conn = super::meetings::open_connection()?;
        conn.execute("DELETE FROM my_voice", []).map_err(|e| e.to_string())?;
        if let Ok(path) = pending_path() {
            let _ = std::fs::remove_file(path);
        }
        status(&conn)
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Ends `record_my_voice` early: the user finished reading.
#[tauri::command]
pub fn stop_my_voice() {
    STOP_REQUESTED.store(true, Ordering::Release);
}

/// Records the user reading the setup passage and saves their voiceprint.
/// Emits `my-voice-progress` ({ elapsed_ms, total_ms, level, speech_ms,
/// device }) while recording; `stop_my_voice` ends it. Without the speaker
/// model the speech is kept and saved when the model downloads (`pending`).
#[tauri::command]
pub async fn record_my_voice(
    app: AppHandle,
    state: State<'_, AudioState>,
) -> Result<CommandResult<MyVoiceStatus>, String> {
    if state.recording_handle.lock_or_recover().is_some() {
        return Ok(CommandResult::err("already_recording", "Stop the recording first"));
    }
    // Reserve after validating the request; acquisition rechecks capture and
    // model activity atomically before any microphone or weights are opened.
    let guards = match state.begin_voice_enrollment() {
        Ok(guards) => guards,
        Err(e) => return Ok(CommandResult::err("audio_busy", &e)),
    };
    let state = (*state).clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        // Drop also publishes idle on errors or unwinding. These guards belong
        // to the worker, not the cancellable command future.
        struct EnrollmentEvents(AppHandle);
        impl Drop for EnrollmentEvents {
            fn drop(&mut self) {
                let _ = self.0.emit(
                    crate::app::events::VOICE_ENROLLMENT_STATE,
                    serde_json::json!({ "active": false }),
                );
            }
        }
        let events = EnrollmentEvents(app.clone());
        let _ = app.emit(
            crate::app::events::VOICE_ENROLLMENT_STATE,
            serde_json::json!({ "active": true }),
        );
        let result = record_blocking(&app, &state);
        drop(guards);
        drop(events);
        result
    })
    .await
    .map_err(|e| e.to_string())?;
    Ok(match result {
        Ok(status) => CommandResult::ok(status),
        Err((code, message)) => CommandResult::err(code, message),
    })
}

fn record_blocking(app: &AppHandle, state: &AudioState) -> Result<MyVoiceStatus, (&'static str, String)> {
    use cpal::traits::StreamTrait;
    STOP_REQUESTED.store(false, Ordering::Release);
    let mic =
        crate::dictation::commands::recording::select_input_device(app, state).map_err(|e| ("mic_unavailable", e))?;
    let device_name = {
        use cpal::traits::DeviceTrait;
        mic.device.name().unwrap_or_default()
    };
    let channels = mic.config.channels.max(1) as usize;
    let sample_rate = mic.config.sample_rate.0;
    let captured = Arc::new(Mutex::new(Vec::<f32>::with_capacity(
        sample_rate as usize * RECORD_SECONDS as usize,
    )));
    let level = Arc::new(AtomicU32::new(0));
    let speech_samples = Arc::new(AtomicU64::new(0));
    let stream = {
        let (captured, level, speech_samples) = (captured.clone(), level.clone(), speech_samples.clone());
        crate::audio::mic_stream::build_input_stream_f32(
            &mic.device,
            &mic.config,
            mic.sample_format,
            move |data: &[f32]| {
                let mono: Vec<f32> = data
                    .chunks(channels)
                    .map(|f| f.iter().sum::<f32>() / f.len() as f32)
                    .collect();
                let rms = (mono.iter().map(|s| s * s).sum::<f32>() / mono.len().max(1) as f32).sqrt();
                level.store(rms.to_bits(), Ordering::Relaxed);
                if rms > SPEECH_LEVEL {
                    speech_samples.fetch_add(mono.len() as u64, Ordering::Relaxed);
                }
                if let Ok(mut c) = captured.lock() {
                    c.extend_from_slice(&mono);
                }
            },
            |e| log::warn!("[MY_VOICE] Microphone error: {e}"),
        )
        .map_err(|e| ("mic_unavailable", format!("Could not open the microphone: {e}")))?
    };
    stream
        .play()
        .map_err(|e| ("mic_unavailable", format!("Could not start the microphone: {e}")))?;
    let total_ms = RECORD_SECONDS * 1000;
    let started = std::time::Instant::now();
    while (started.elapsed().as_millis() as u64) < total_ms && !STOP_REQUESTED.load(Ordering::Acquire) {
        std::thread::sleep(std::time::Duration::from_millis(100));
        let rms = f32::from_bits(level.load(Ordering::Relaxed));
        let speech_ms = speech_samples.load(Ordering::Relaxed) * 1000 / sample_rate.max(1) as u64;
        let _ = app.emit(
            crate::app::events::MY_VOICE_PROGRESS,
            serde_json::json!({
                "elapsed_ms": started.elapsed().as_millis() as u64,
                "total_ms": total_ms,
                "level": rms,
                "speech_ms": speech_ms,
                "device": device_name,
            }),
        );
    }
    drop(stream);

    let samples = std::mem::take(&mut *captured.lock_or_recover());
    let (speech, seconds) = speech_only(&samples, sample_rate);
    log::info!(
        "[MY_VOICE] {:.1}s recorded, {:.1}s of speech",
        samples.len() as f32 / sample_rate as f32,
        seconds
    );
    if seconds < MIN_SPEECH_SECONDS {
        return Err((
            "too_little_speech",
            format!(
                "Only {seconds:.0} s of speech was heard; it needs at least {MIN_SPEECH_SECONDS:.0} s. Read the whole passage, close to the microphone."
            ),
        ));
    }
    if !super::meetings::speaker_model_installed() {
        // Keep the speech; the download finishing saves it (finish_pending_my_voice).
        let path = pending_path().map_err(|e| ("voiceprint_failed", e))?;
        write_pending(&path, &speech, sample_rate).map_err(|e| ("voiceprint_failed", e))?;
        // The model may have finished while this was being written.
        finish_pending_my_voice(app);
        let conn = super::meetings::open_connection().map_err(|e| ("voiceprint_failed", e.into()))?;
        return status(&conn).map_err(|e| ("voiceprint_failed", e));
    }
    save_voiceprint(&speech, sample_rate)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        crate::app::test_support::meetings_db()
    }

    #[test]
    fn the_voiceprint_is_saved_once_and_replaced() {
        let conn = db();
        assert!(!status(&conn).unwrap().enrolled);
        assert!(my_voice_embedding(&conn).is_none());
        save(&conn, &[0.1, 0.2, 0.3], 12.5).unwrap();
        save(&conn, &[0.4, 0.5, 0.6], 15.0).unwrap();
        let st = status(&conn).unwrap();
        assert!(st.enrolled);
        assert_eq!(st.speech_seconds, Some(15.0));
        assert_eq!(my_voice_embedding(&conn), Some(vec![0.4, 0.5, 0.6]));
        let rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM my_voice", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 1);
        // Never mixed into the speaker vault.
        let vault_rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM speaker_vault", [], |r| r.get(0))
            .unwrap();
        assert_eq!(vault_rows, 0);
    }

    #[test]
    fn a_waiting_recording_reads_back_unchanged() {
        let dir = std::env::temp_dir().join(format!("taurscribe-my-voice-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("my-voice-pending.wav");
        let speech: Vec<f32> = (0..16_000).map(|i| 0.25 * (i as f32 * 0.03).sin()).collect();
        write_pending(&path, &speech, 16_000).unwrap();
        assert!(!path.with_extension("wav.part").exists());
        let (read, rate) = read_pending(&path).unwrap();
        assert_eq!(rate, 16_000);
        assert_eq!(read, speech);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn pauses_do_not_count_as_speech() {
        let rate = 16_000;
        let tone = |secs: f32| {
            (0..(secs * rate as f32) as usize)
                .map(|i| 0.3 * (i as f32 * 0.07).sin())
                .collect::<Vec<_>>()
        };
        let mut samples = tone(3.0);
        samples.extend(vec![0.0; rate as usize * 4]);
        samples.extend(tone(2.0));
        let (speech, seconds) = speech_only(&samples, rate);
        assert!((4.5..=5.5).contains(&seconds), "{seconds}");
        assert_eq!(speech.len() as f32 / rate as f32, seconds);
    }
}
