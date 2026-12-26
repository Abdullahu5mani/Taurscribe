use crate::app::state::AudioState;
use crate::app::types::ASREngine;
use crate::meetings::recording_import::{self, RecordingSource};
use crate::speech::lanes;
use std::path::Path;
use std::sync::atomic::Ordering;
use tauri::{AppHandle, Emitter, State};

// Keep the in-flight draft available when the user visits Mic/Files and returns.
static QUEUED_RECORDINGS: std::sync::Mutex<Vec<serde_json::Value>> = std::sync::Mutex::new(Vec::new());
static IMPORT_STATUS: std::sync::Mutex<Option<serde_json::Value>> = std::sync::Mutex::new(None);
#[tauri::command]
pub fn get_meeting_import_status() -> Result<Option<serde_json::Value>, String> {
    let mut status = IMPORT_STATUS.lock().map_err(|e| e.to_string())?.clone();
    let queued = QUEUED_RECORDINGS.lock().map_err(|e| e.to_string())?.clone();
    if !queued.is_empty() {
        let status = status.get_or_insert_with(|| serde_json::json!({"running":false}));
        status["queued_recordings"] = serde_json::json!(queued);
    }
    Ok(status)
}
fn update_import_status(update: impl FnOnce(&mut serde_json::Value)) {
    if let Ok(mut status) = IMPORT_STATUS.lock() {
        if let Some(status) = status.as_mut() {
            update(status);
        }
    }
}

pub(crate) fn remember_queued_recording(payload: serde_json::Value) {
    if let Ok(mut queued) = QUEUED_RECORDINGS.lock() {
        queued.push(payload);
    }
}
fn forget_queued_recording(id: &str) {
    if let Ok(mut queued) = QUEUED_RECORDINGS.lock() {
        queued.retain(|p| p["job_id"].as_str() != Some(id));
    }
}
pub(crate) fn finish_recorded_meeting_processing(id: &str, error: Option<&str>) {
    forget_queued_recording(id);
    if error.is_none() {
        crate::meetings::meeting_live::forget_draft(id);
    }
    if let Ok(mut status) = IMPORT_STATUS.lock() {
        if status.as_ref().is_some_and(|s| s["job_id"].as_str() == Some(id)) {
            if let Some(error) = error {
                if let Some(status) = status.as_mut() {
                    status["running"] = false.into();
                    status["error"] = error.into();
                }
            } else {
                *status = None;
            }
        }
    }
}
pub(crate) fn remember_meeting_processing(mut payload: serde_json::Value) {
    if let Some(id) = payload["job_id"].as_str() {
        forget_queued_recording(id);
    }
    payload["running"] = true.into();
    payload["startedAt"] = chrono::Utc::now().timestamp_millis().into();
    payload["error"] = serde_json::Value::Null;
    if let Ok(mut status) = IMPORT_STATUS.lock() {
        *status = Some(payload);
    }
}
pub(crate) fn finish_meeting_processing(error: Option<&str>) {
    if let Ok(mut status) = IMPORT_STATUS.lock() {
        if let Some(error) = error {
            if let Some(status) = status.as_mut() {
                status["running"] = false.into();
                status["error"] = error.into();
            }
        } else {
            *status = None;
        }
    }
}

#[tauri::command]
pub fn cancel_meeting_processing(app: AppHandle, job_id: Option<String>) -> Result<bool, String> {
    let stopped = crate::meetings::meeting_job::cancel(job_id.as_deref())?;
    if stopped {
        update_import_status(|status| status["stage"] = "Stopping meeting processing…".into());
        let _ = app.emit(
            crate::app::events::MEETING_PROCESSING_PROGRESS,
            serde_json::json!({"stage":"Stopping meeting processing…"}),
        );
    }
    Ok(stopped)
}

#[derive(serde::Serialize)]
pub struct RecordingInspection {
    recordings: Vec<RecordingSource>,
    errors: Vec<String>,
}

#[tauri::command]
pub async fn inspect_meeting_recordings(paths: Vec<String>) -> Result<RecordingInspection, String> {
    if paths.is_empty() {
        return Err("Choose at least one recording".into());
    }
    let missing = crate::speech::commands::model_registry::missing_meeting_speaker_models();
    if !missing.is_empty() {
        return Err(crate::speech::commands::model_registry::meeting_models_missing_message(
            &missing,
        ));
    }
    tauri::async_runtime::spawn_blocking(move || inspect_recording_paths(&paths))
        .await
        .map_err(|e| e.to_string())
}

fn inspect_recording_paths(paths: &[String]) -> RecordingInspection {
    let mut result = RecordingInspection {
        recordings: vec![],
        errors: vec![],
    };
    for path in paths {
        match recording_import::inspect(Path::new(&path)) {
            Ok(source) => result.recordings.push(source),
            Err(error) => result.errors.push(error),
        }
    }
    result
}

#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn import_meeting_recordings(
    app: AppHandle,
    state: State<'_, AudioState>,
    paths: Vec<String>,
    title: String,
    expected_speakers: Option<usize>,
    model_id: Option<String>,
    use_gpu: Option<bool>,
    job_id: Option<String>,
) -> Result<i64, String> {
    validate_speaker_hint(expected_speakers)?;
    if title.trim().is_empty() {
        return Err("Give the meeting a title".into());
    }
    if paths.is_empty() {
        return Err("Choose at least one recording".into());
    }
    if crate::library::storage::move_in_progress() {
        return Err("Wait for the storage folder move to finish".into());
    }
    let transition = state.begin_recording_transition()?;
    let models = state.begin_exclusive_model_operation()?;
    if state.engine_loading.load(Ordering::Acquire) {
        return Err("Wait for the speech model to finish loading".into());
    }
    let engine = engine_for_model(
        model_id.as_deref(),
        *state.active_engine.lock().map_err(|e| e.to_string())?,
    );
    let whisper = state.whisper.clone();
    let gguf = state.gguf_manager(engine);
    let main_model = lanes::main_model(&state, engine);
    // Fail here, before the job starts, so a missing model is one clear message
    // rather than a "processing failed" card for every file in a batch.
    if let Some(problem) = missing_import_model(engine, model_id.as_deref(), gguf.as_ref())? {
        return Err(problem);
    }
    let activity = state.last_activity_timestamp.clone();
    let job = crate::meetings::meeting_job::MeetingJob::begin(job_id)?;
    let cancel = job.cancel.clone();
    let title = title.trim().to_string();
    if let Ok(mut status) = IMPORT_STATUS.lock() {
        *status = Some(
            serde_json::json!({"title":title,"platform":"Imported recording","job_id":job.id,"running":true,"startedAt":chrono::Utc::now().timestamp_millis(),"preview":null,"error":null}),
        );
    }
    let _ = app.emit(
        crate::app::events::MEETING_PROCESSING_STARTED,
        serde_json::json!({"title": title, "platform": "Imported recording", "job_id":job.id}),
    );
    let completion_app = app.clone();
    let final_passes = state.final_passes.clone();
    // The worker owns both gates even if its caller disappears or switches views.
    let outcome = crate::app::memory::spawn_inference_worker(move || {
        let mut transition = Some(transition);
        let mut models = Some(models);
        let mut _shared_models = None;
        let mut _final_pass = None;
        let _job = job;
        let progress = |stage: &str| { update_import_status(|status|status["stage"]=stage.into()); let _ = app.emit(crate::app::events::MEETING_PROCESSING_PROGRESS, serde_json::json!({"stage": stage})); };
        let mut working_wav: Option<std::path::PathBuf> = None;
        let result = (|| {
            crate::meetings::meeting_job::check(&cancel)?;
            // No microphone here: a dictation may start while the model loads
            // (audit F5). The model gate stays exclusive until it's loaded.
            _final_pass = transition.take().map(|guard| guard.into_final_pass(&final_passes));
            progress("Loading the selected speech model");
            let lane = lanes::open(lanes::Job::FinalMeeting, engine, model_id.as_deref().or(main_model.as_deref()));
            let (whisper, gguf) = match &lane { Some(lane) => (lane.whisper(), lane.gguf(engine)), None => (whisper, gguf) };
            if lane.is_none() { load_import_engine(engine, &whisper, gguf.as_ref(), model_id.as_deref(), !use_gpu.unwrap_or(true))?; } else { _final_pass = None; }
            _shared_models = models.take().map(crate::app::state::ModelOperationGuard::into_shared);
            let actual_model = import_model_id(engine, &whisper, gguf.as_ref());
            let dir = super::meetings::get_meetings_dir()?;
            let wav = recording_import::unique_audio_path(&dir.join("audio"));
            working_wav = Some(wav.clone());
            progress("Converting and joining recordings");
            let sources = recording_import::join_cancellable(&paths, &wav, ||crate::meetings::meeting_job::check(&cancel))?;
            let retained = |error: String| format!("{error}. Your original files are unchanged.");
            let stamp = chrono::Utc::now().timestamp_millis();
            let clips = UnsavedClips::new(&dir.join("snippets"), stamp);
            let mut transcribe = crate::dictation::commands::recording::meeting_turn_transcriber(engine, &whisper, gguf.as_ref()).ok_or_else(|| retained("Speech engine is unavailable".into()))?;
            let (samples, rate) = crate::meetings::diarization::read_room_audio(&wav).map_err(retained)?;
            // read_room_audio already returns 16 kHz: borrow it rather than copy it.
            let pcm = crate::audio::audio_preprocess::mono_16k(&samples, rate).map_err(retained)?;
            let began = std::time::Instant::now();
            let names_hint = crate::meetings::known_names::KnownNames::load().prompt();
            let (cached, neural) = std::thread::scope(|scope| -> Result<_, String> {
                let mut cached = crate::meetings::meeting_transcript::TimedTranscript::default();
                let mut paragraphs = Vec::new();
                let mut worker = None;
                let overlap = use_gpu.unwrap_or(true) && crate::meetings::neural_diarizer::model_path().is_some();
                for (index, (start, end)) in crate::meetings::meeting_transcript::chunk_ranges(&pcm).into_iter().enumerate() {
                    crate::meetings::meeting_job::check(&cancel)?;
                    progress(if worker.is_some() { "Transcribing audio while GPU speaker labeling runs" } else { "Transcribing audio — text appears as it is ready" });
                    // Between chunks a dictation gets the speech model first.
                    let turn = lanes::priority_of(&whisper).meeting_chunk(|| crate::meetings::meeting_job::check(&cancel))?;
                    let part = match engine {
                        ASREngine::Whisper => whisper.lock().map_err(|e| e.to_string())?.transcribe_audio_data_timed_cancellable(&pcm[start..end], names_hint.as_deref(), Some(cancel.clone()))?,
                        _ => gguf.as_ref().ok_or("Speech engine unavailable")?.lock().map_err(|e| e.to_string())?.transcribe_timed_cancellable(&pcm[start..end], &cancel)?,
                    };
                    drop(turn);
                    let start_ms = start as u64 / 16;
                    let end_ms = end as u64 / 16;
                    if !part.text.trim().is_empty() {
                        paragraphs.push(crate::meetings::meeting_transcript::TimedText { start_ms, end_ms, text: part.text.clone() });
                    }
                    cached.append(part, start_ms);
                    let preview = serde_json::json!({"title":title,"model_id":actual_model,"paragraphs":paragraphs,"completed_ms":end_ms,"total_ms":pcm.len() as u64 / 16});
                    update_import_status(|status|status["preview"]=preview.clone());
                    let _ = app.emit(crate::app::events::MEETING_PROCESSING_PREVIEW, preview);
                    if index == 0 {
                        log::warn!("[IMPORT] First transcript chunk: {:.2}s", began.elapsed().as_secs_f64());
                        if overlap && crate::meetings::meeting_transcript::can_overlap_diarization() {
                            let audio = &pcm;
                            worker = Some(scope.spawn(move || crate::meetings::neural_diarizer::diarize_16k_with_raw(audio)));
                        }
                    }
                }
                progress("Finishing speaker labeling and aligning the transcript");
                let neural = worker.map(|worker| worker.join().unwrap_or_else(|_| Err("GPU diarization worker failed; retrying sequentially".into())));
                Ok((cached, neural))
            }).map_err(retained)?;
            let turns = crate::meetings::diarization::finish_room_import(&crate::meetings::diarization::RoomRecording { samples: &samples, sample_rate: rate, snippets_dir: &dir.join("snippets"), stamp, cached: &cached }, transcribe.as_mut(), expected_speakers, neural).map_err(retained)?;
            log::warn!("[IMPORT] Transcription and labeling: {:.2}s", began.elapsed().as_secs_f64());
            crate::meetings::meeting_job::check(&cancel)?;
            let transcript = turns.iter().map(|t| t.text.trim()).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ");
            if transcript.is_empty() { return Err(retained("No speech was transcribed; the meeting was not saved".into())); }
            let duration = hound::WavReader::open(&wav).map_err(|e| retained(e.to_string()))?.duration() as i64 * 1000 / 48_000;
            progress("Saving the meeting and preparing playback");
            let conn = super::meetings::open_connection().map_err(|e| retained(e.into()))?;
            crate::meetings::meeting_job::finish(&cancel)?;
            let id = super::meetings::insert_meeting(&conn, &super::meetings::NewMeeting { title: &title, platform: "Imported recording", app_name: "Taurscribe", duration_ms: duration, audio_path: Some(&wav.to_string_lossy()), transcript_raw: &transcript, turns: &turns, sources: &sources, ..Default::default() }).map_err(|e| retained(e.into()))?;
            clips.saved();
            super::meetings::save_transcription_model(&conn, id, actual_model.as_deref()).map_err(|e| retained(e.into()))?;
            if let Err(error) = super::meetings::convert_meeting_audio(&conn, id, &wav) { log::warn!("[IMPORT] Keeping playable WAV: {error}"); }
            Ok(id)
        })().map_err(|error|if cancel.load(Ordering::Relaxed){format!("{}; original recordings are unchanged",crate::meetings::meeting_job::STOPPED)}else{error});
        // A failed or stopped import leaves nothing that needs its working copy.
        if let (Err(_), Some(wav)) = (&result, working_wav.as_deref()) {
            match super::meetings::open_connection() {
                Ok(conn) => { if super::meetings::remove_unused_import_audio(&conn, wav) { log::warn!("[IMPORT] Removed the working copy of an unfinished import"); } }
                Err(error) => log::warn!("[IMPORT] Could not check the working copy for removal: {error}"),
            }
        }
        activity.store(chrono::Utc::now().timestamp() as u64, Ordering::Relaxed);
        let (id, error) = match &result { Ok(id) => (Some(*id), None), Err(error) => (None, Some(error.as_str())) };
        if let Ok(mut status)=IMPORT_STATUS.lock() {
            if error.is_none() { *status=None; } else if let Some(status)=status.as_mut(){status["running"]=false.into();status["error"]=serde_json::json!(error);}
        }
        let _ = app.emit(crate::app::events::MEETING_PROCESSING_FINISHED, serde_json::json!({"meeting_id": id, "error": error,"cancelled":cancel.load(Ordering::Relaxed)}));
        if let Ok(id) = result.as_ref() { let _ = app.emit(crate::app::events::MEETING_PROCESSING_COMPLETE, serde_json::json!({"meeting_id": id, "imported": true})); }
        result
    }).await.map_err(|e| {
        let error = format!("Meeting import task failed: {e}");
        update_import_status(|status|{status["running"]=false.into();status["error"]=error.clone().into();});
        let _ = completion_app.emit(crate::app::events::MEETING_PROCESSING_FINISHED, serde_json::json!({"meeting_id": null, "error": error}));
        error
    });
    after_import_model_use(&completion_app, &state);
    outcome?
}

/// The speaker clips of a transcript that isn't saved yet. Dropping this
/// removes them again, so a stopped or failed job leaves no voices behind.
struct UnsavedClips {
    dir: std::path::PathBuf,
    prefix: String,
    keep: bool,
}
impl UnsavedClips {
    fn new(dir: &Path, stamp: i64) -> Self {
        Self {
            dir: dir.to_path_buf(),
            prefix: format!("snippet_{stamp}_"),
            keep: false,
        }
    }
    /// A meeting uses the clips now.
    fn saved(mut self) {
        self.keep = true;
    }
}
impl Drop for UnsavedClips {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        for entry in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            if entry.file_name().to_string_lossy().starts_with(&self.prefix) {
                if let Err(e) = std::fs::remove_file(entry.path()) {
                    log::warn!("[IMPORT] Could not remove an unused speaker clip: {e}");
                }
            }
        }
    }
}

/// An import or re-separation may have loaded a speech model. Keep the
/// "model loaded" flag (which the auto-unload watchdog checks) and the tray in
/// step, and honour "unload immediately", as file transcription does. Runs
/// after the job's exclusive model gate is released.
pub(crate) fn after_import_model_use(app: &AppHandle, state: &AudioState) {
    crate::app::tray::reconcile_model_loaded_tray(app, state);
    crate::files::commands::file_transcription::maybe_unload_after_file_batch(app, state);
}

pub(crate) fn validate_speaker_hint(count: Option<usize>) -> Result<(), String> {
    if count.is_some_and(|n| !(1..=32).contains(&n)) {
        return Err("Choose about 1–32 people, or leave the hint blank".into());
    }
    Ok(())
}

fn import_model_id(
    engine: ASREngine,
    whisper: &std::sync::Arc<std::sync::Mutex<crate::speech::whisper::WhisperManager>>,
    gguf: Option<&std::sync::Arc<std::sync::Mutex<crate::speech::gguf_asr::GgufAsrManager>>>,
) -> Option<String> {
    match engine {
        ASREngine::Whisper => whisper.lock().ok().and_then(|m| m.get_current_model().cloned()),
        _ => gguf.and_then(|g| g.lock().ok().and_then(|m| m.get_status().model_id)),
    }
}

/// Why an import can't start: the speech model it would use isn't downloaded,
/// or checking the installed models failed.
fn missing_import_model(
    engine: ASREngine,
    model_id: Option<&str>,
    gguf: Option<&std::sync::Arc<std::sync::Mutex<crate::speech::gguf_asr::GgufAsrManager>>>,
) -> Result<Option<String>, String> {
    let (label, installed): (&str, Vec<String>) = match engine {
        ASREngine::Whisper => (
            "Whisper",
            crate::speech::whisper::WhisperManager::list_available_models()?
                .into_iter()
                .map(|m| m.id)
                .collect(),
        ),
        _ => {
            // The files on disk, without the engine lock: a transcription
            // holding it kept this command waiting on an async worker (audit F22).
            // A poisoned engine is still an error; a busy one isn't waited for.
            if let Err(std::sync::TryLockError::Poisoned(e)) = gguf.ok_or("Speech engine unavailable")?.try_lock() {
                return Err(e.to_string());
            }
            let specs = if engine == ASREngine::Cohere {
                crate::speech::gguf_asr::COHERE_MODELS
            } else {
                crate::speech::gguf_asr::GRANITE_MODELS
            };
            let models = crate::speech::gguf_asr::list_available(specs)?;
            (engine.label(), models.into_iter().map(|m| m.id).collect())
        }
    };
    Ok(missing_model_message(label, model_id, &installed))
}

fn missing_model_message(label: &str, model_id: Option<&str>, installed: &[String]) -> Option<String> {
    if installed.is_empty() {
        return Some(format!(
            "No {label} speech model is downloaded. Download one in Settings → Models, then import again."
        ));
    }
    let id = model_id?;
    (!installed.iter().any(|m| m == id)).then(|| {
        format!("The {label} model \"{id}\" isn't downloaded. Download it or pick another in Settings → Models.")
    })
}

/// The engine that runs a model, from its id; `fallback` when no model is named.
pub(crate) fn engine_for_model(model_id: Option<&str>, fallback: ASREngine) -> ASREngine {
    match model_id {
        Some(id) if id.starts_with("granite-") => ASREngine::Granite,
        Some(id) if id.starts_with("cohere-transcribe-") => ASREngine::Cohere,
        // Qwen3-ASR and Parakeet were replaced by Cohere.
        Some(id) if id.starts_with("qwen3-") || id.starts_with("parakeet-") => ASREngine::Cohere,
        Some(_) => ASREngine::Whisper,
        None => fallback,
    }
}

fn import_model_needs_load(requested: Option<&str>, loaded: Option<&str>) -> bool {
    loaded.is_none() || requested.is_some_and(|id| Some(id) != loaded)
}

pub(crate) fn load_import_engine(
    engine: ASREngine,
    whisper: &std::sync::Arc<std::sync::Mutex<crate::speech::whisper::WhisperManager>>,
    gguf: Option<&std::sync::Arc<std::sync::Mutex<crate::speech::gguf_asr::GgufAsrManager>>>,
    model_id: Option<&str>,
    force_cpu: bool,
) -> Result<(), String> {
    match engine {
        ASREngine::Whisper => {
            let mut model = whisper.lock().map_err(|e| e.to_string())?;
            if import_model_needs_load(model_id, model.get_current_model().map(String::as_str))
                || model.device_key() != model.target(force_cpu).key()
            {
                model.initialize(model_id, force_cpu)?;
            }
        }
        _ => {
            let mut model = gguf
                .ok_or("Speech engine unavailable")?
                .lock()
                .map_err(|e| e.to_string())?;
            if import_model_needs_load(model_id, model.get_status().model_id.as_deref())
                || model.device_key() != model.target(force_cpu).key()
            {
                model.initialize(model_id, force_cpu)?;
            }
        }
    }
    Ok(())
}

#[tauri::command]
pub async fn reseparate_meeting_speakers(
    app: AppHandle,
    state: State<'_, AudioState>,
    meeting_id: i64,
    expected_speakers: Option<usize>,
    model_id: Option<String>,
    use_gpu: Option<bool>,
    clean_audio: Option<bool>,
) -> Result<(), String> {
    validate_speaker_hint(expected_speakers)?;
    if crate::library::storage::move_in_progress() {
        return Err("Wait for the storage folder move to finish".into());
    }
    let transition = state.begin_recording_transition()?;
    let models = state.begin_exclusive_model_operation()?;
    // Re-transcribing can use a different (bigger) model than dictation does.
    let engine = engine_for_model(
        model_id.as_deref(),
        *state.active_engine.lock().map_err(|e| e.to_string())?,
    );
    let whisper = state.whisper.clone();
    let gguf = state.gguf_manager(engine);
    let main_model = lanes::main_model(&state, engine);
    if let Some(problem) = missing_import_model(engine, model_id.as_deref(), gguf.as_ref())? {
        return Err(problem.replace("import again", "re-transcribe"));
    }
    let activity = state.last_activity_timestamp.clone();
    let job = crate::meetings::meeting_job::MeetingJob::begin(None)?;
    let cancel = job.cancel.clone();
    let payload = serde_json::json!({"title":"Re-separating speakers", "platform":"Saved meeting","job_id":job.id});
    remember_meeting_processing(payload.clone());
    let _ = app.emit(crate::app::events::MEETING_PROCESSING_STARTED, payload);
    let completion_app = app.clone();
    let final_passes = state.final_passes.clone();
    let outcome = crate::app::memory::spawn_inference_worker(move || {
        let mut transition = Some(transition); let mut models = Some(models);
        let mut _shared_models = None; let mut _final_pass = None; let _job=job;
        let result = (|| {
            // No microphone here: a dictation may start while the model loads
            // (audit F5). The model gate stays exclusive until it's loaded.
            _final_pass = transition.take().map(|guard| guard.into_final_pass(&final_passes));
            let conn = super::meetings::open_connection()?;
            crate::meetings::meeting_job::check(&cancel)?;
            let revision = super::meetings::turn_revision(&conn, meeting_id)?;
            let (audio, platform): (Option<String>, String) = conn.query_row("SELECT audio_path, platform FROM meetings WHERE id=?1", rusqlite::params![meeting_id], |r| Ok((r.get(0)?,r.get(1)?))).map_err(|e| e.to_string())?;
            let audio = audio.filter(|p| Path::new(p).exists()).ok_or("Meeting recording is missing; existing transcript is unchanged")?;
            let lane = lanes::open(lanes::Job::FinalMeeting, engine, model_id.as_deref().or(main_model.as_deref()));
            let (whisper, gguf) = match &lane { Some(lane) => (lane.whisper(), lane.gguf(engine)), None => (whisper, gguf) };
            if lane.is_none() { load_import_engine(engine, &whisper, gguf.as_ref(), model_id.as_deref(), !use_gpu.unwrap_or(true))?; } else { _final_pass = None; }
            _shared_models = models.take().map(crate::app::state::ModelOperationGuard::into_shared);
            let dir = super::meetings::get_meetings_dir()?;
            let wav = recording_import::unique_audio_path(&dir.join("audio"));
            struct TemporaryWav(std::path::PathBuf);
            impl Drop for TemporaryWav { fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); } }
            let _wav = TemporaryWav(wav.clone());
            // Preserve call channel identity; never downmix mic and remote audio.
            let _ = app.emit(crate::app::events::MEETING_PROCESSING_PROGRESS, serde_json::json!({"stage":"Decoding the original recording"}));
            let (samples, rate, channels) = crate::audio::audio_decode::decode_audio_interleaved_strict(Path::new(&audio))?;
            // Playback copies store one mix in both channels; that is not a
            // microphone + caller pair.
            let (samples, channels) = crate::meetings::meeting_audio::collapse_duplicated_stereo(samples, channels);
            // Older playback copies are mono mixes and no longer contain a
            // distinct microphone/caller reference. Reprocess those as mixed
            // speech; never interpret the whole meeting as the user's mic.
            let room = platform == "In person" || platform == "Imported recording" || channels == 1;
            let (samples, rate, channels) = if clean_audio.unwrap_or(false) {
                let _ = app.emit(crate::app::events::MEETING_PROCESSING_PROGRESS, serde_json::json!({"stage": if room {"Cleaning noise and preparing 16 kHz speech"} else {"Reducing microphone echo using the caller channel"}}));
                clean_pipeline_audio(&samples, rate, channels, room)?
            } else { (samples, rate, channels) };
            if channels == 0 || channels > u16::MAX as u32 { return Err("Invalid meeting audio channel count".into()); }
            let spec = hound::WavSpec { channels: channels as u16, sample_rate: rate, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
            crate::audio::mic_stream::ensure_wav_fits(&spec, samples.len() as u64, "This meeting's recording")?;
            let mut writer = hound::WavWriter::create(&wav, spec).map_err(|e| e.to_string())?;
            for (index, sample) in samples.into_iter().enumerate() { if index % 48000 == 0 { crate::meetings::meeting_job::check(&cancel)?; } writer.write_sample(sample).map_err(|e| e.to_string())?; }
            writer.finalize().map_err(|e| e.to_string())?;
            let mut transcribe = crate::dictation::commands::recording::meeting_turn_transcriber(engine, &whisper, gguf.as_ref()).ok_or("Speech engine unavailable")?;
            let stamp = chrono::Utc::now().timestamp_millis();
            let clips = UnsavedClips::new(&dir.join("snippets"), stamp);
            let _ = app.emit(crate::app::events::MEETING_PROCESSING_PROGRESS, serde_json::json!({"stage":"Re-identifying speakers and transcribing speech"}));
            let turns = crate::meetings::diarization::diarize_meeting_recording_with_hint(&wav, "", &dir.join("snippets"), stamp, Some(transcribe.as_mut()), room, expected_speakers)?;
            if turns.is_empty() || turns.iter().all(|t| t.text.trim().is_empty()) { return Err("No speech was recovered; existing transcript is unchanged".into()); }
            let _ = app.emit(crate::app::events::MEETING_PROCESSING_PROGRESS, serde_json::json!({"stage":"Saving the rebuilt transcript"}));
            crate::meetings::meeting_job::finish(&cancel)?;
            super::meetings::replace_separated_turns(&conn, meeting_id, &turns, &revision)?;
            clips.saved();
            Ok(super::meetings::save_transcription_model(&conn, meeting_id, import_model_id(engine, &whisper, gguf.as_ref()).as_deref())?)
        })();
        activity.store(chrono::Utc::now().timestamp() as u64, Ordering::Relaxed);
        finish_meeting_processing(result.as_ref().err().map(String::as_str));
        let _ = app.emit(crate::app::events::MEETING_PROCESSING_FINISHED, serde_json::json!({"meeting_id":meeting_id,"error":result.as_ref().err(),"cancelled":cancel.load(Ordering::Relaxed)}));
        result
    }).await.map_err(|e| e.to_string());
    after_import_model_use(&completion_app, &state);
    outcome?
}

#[tauri::command]
pub async fn reprocess_meeting(
    app: AppHandle,
    state: State<'_, AudioState>,
    meeting_id: i64,
    expected_speakers: Option<usize>,
    model_id: Option<String>,
    use_gpu: Option<bool>,
) -> Result<(), String> {
    reseparate_meeting_speakers(app, state, meeting_id, expected_speakers, model_id, use_gpu, Some(true)).await
}

/// Echo cancellation requires the app's known mic/caller channel layout. A
/// stereo import is a room mix, so it must never be treated as that reference.
fn clean_pipeline_audio(samples: &[f32], rate: u32, channels: u32, room: bool) -> Result<(Vec<f32>, u32, u32), String> {
    if channels == 0 || !samples.len().is_multiple_of(channels as usize) {
        return Err("Invalid audio channel alignment".into());
    }
    if !room && channels != 2 {
        return Err("Echo cleanup needs the meeting's microphone and caller channels".into());
    }
    if room {
        let mono: Vec<_> = samples
            .chunks_exact(channels as usize)
            .map(|frame| frame.iter().sum::<f32>() / channels as f32)
            .collect();
        let mut cleaned = crate::audio::audio_preprocess::resample_mono_to_16k(&mono, rate)?;
        crate::audio::audio_preprocess::preprocess_assembled_speech_16k(&mut cleaned);
        return Ok((cleaned, 16000, 1));
    }
    let mut mic = Vec::with_capacity(samples.len() / 2);
    let mut callers = Vec::with_capacity(samples.len() / 2);
    for frame in samples.chunks_exact(2) {
        mic.push(frame[0]);
        callers.push(frame[1]);
    }
    let mic = crate::audio::audio_preprocess::resample_mono_ratio(&mic, rate, 48000)?;
    let callers = crate::audio::audio_preprocess::resample_mono_ratio(&callers, rate, 48000)?;
    if mic.len() != callers.len() {
        return Err("Resampled meeting channels lost alignment".into());
    }
    let mut echo = crate::audio::echo_cancel::EchoCanceller::new();
    let mut cleaned = Vec::with_capacity(mic.len());
    let mut reference = Vec::with_capacity(callers.len());
    for (m, r) in mic.chunks(48000).zip(callers.chunks(48000)) {
        let (m, r) = echo.push(m, r);
        cleaned.extend(m);
        reference.extend(r);
    }
    let (m, r) = echo.flush();
    cleaned.extend(m);
    reference.extend(r);
    let mut mic = crate::audio::audio_preprocess::resample_mono_to_16k(&cleaned, 48000)?;
    let mut callers = crate::audio::audio_preprocess::resample_mono_to_16k(&reference, 48000)?;
    crate::audio::audio_preprocess::preprocess_assembled_speech_16k(&mut mic);
    crate::audio::audio_preprocess::preprocess_assembled_speech_16k(&mut callers);
    if mic.len() != callers.len() {
        return Err("Cleaned meeting channels lost alignment".into());
    }
    let interleaved = mic.into_iter().zip(callers).flat_map(|(m, r)| [m, r]).collect();
    Ok((interleaved, 16000, 2))
}

#[cfg(test)]
mod pipeline_audio_tests {
    use super::*;
    #[test]
    #[ignore = "Requires installed Granite and optional diarization models"]
    fn native_clean_pipeline_preserves_public_speech() {
        let fixture = std::env::var("TAURSCRIBE_CLEAN_PIPELINE_FIXTURE")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| {
                std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../taurscribe-runtime/samples/jfk.wav")
            });
        struct Fixture(std::path::PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let tmp = Fixture(std::env::temp_dir().join(format!(
                "taurscribe-clean-quality-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            )));
        std::fs::create_dir(&tmp.0).unwrap();
        let wav = tmp.0.join("cleaned.wav");
        let copy = tmp.0.join("source.wav");
        std::fs::copy(&fixture, &copy).unwrap();
        let playback = crate::meetings::meeting_audio::compress_for_playback(&copy).unwrap();
        let (samples, rate, channels) = crate::audio::audio_decode::decode_audio_interleaved_strict(&playback).unwrap();
        let (cleaned, rate, channels) = clean_pipeline_audio(&samples, rate, channels, true).unwrap();
        assert_eq!(channels, 1);
        let mut model = crate::speech::gguf_asr::GgufAsrManager::granite();
        model.initialize(Some("granite-speech-5-nc"), false).unwrap();
        let direct = model.transcribe_chunk(&cleaned, rate, None).unwrap();
        assert!(direct.to_lowercase().contains("country"), "cleaned ASR: {direct}");

        let mut writer = hound::WavWriter::create(
            &wav,
            hound::WavSpec {
                channels: 1,
                sample_rate: rate,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            },
        )
        .unwrap();
        for sample in cleaned {
            writer.write_sample(sample).unwrap();
        }
        writer.finalize().unwrap();
        let mut transcribe = |samples: &[f32], rate: u32| model.transcribe_chunk(samples, rate, None);
        let turns = crate::meetings::diarization::diarize_meeting_recording_with_hint(
            &wav,
            "",
            &tmp.0.join("snippets"),
            0,
            Some(&mut transcribe),
            true,
            Some(1),
        )
        .unwrap();
        let text = turns
            .iter()
            .map(|turn| turn.text.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(text.to_lowercase().contains("country"), "diarized cleaned ASR: {text}");
        println!("NATIVE_CLEAN_PIPELINE text={text}");
    }

    /// Runs the import pipeline (join, read, transcribe in chunks, neural
    /// speaker labeling, finish) several times on one long recording and prints
    /// memory after each step, to tell a per-meeting peak from growth across a
    /// batch. TAURSCRIBE_MEMPROBE_WAV=recording.wav TAURSCRIBE_MEMPROBE_RUNS=3
    #[test]
    #[ignore = "Requires installed Granite and diarization models and TAURSCRIBE_MEMPROBE_WAV"]
    fn import_memory_probe() {
        let source = std::env::var("TAURSCRIBE_MEMPROBE_WAV").expect("Set TAURSCRIBE_MEMPROBE_WAV");
        let runs: usize = std::env::var("TAURSCRIBE_MEMPROBE_RUNS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(3);
        let mb = || crate::app::memory::process_memory_stats().working_set_bytes / (1024 * 1024);
        let tmp = std::env::temp_dir().join(format!("taurscribe-memprobe-{}", std::process::id()));
        std::fs::create_dir_all(tmp.join("snippets")).unwrap();
        println!("MEMPROBE start footprint_mb={}", mb());
        let whisper = std::sync::Arc::new(std::sync::Mutex::new(crate::speech::whisper::WhisperManager::new()));
        let mut granite = crate::speech::gguf_asr::GgufAsrManager::granite();
        granite.initialize(Some("granite-speech-5-nc"), false).unwrap();
        let gguf = Some(std::sync::Arc::new(std::sync::Mutex::new(granite)));
        println!("MEMPROBE model_loaded footprint_mb={}", mb());
        // One long turn through the speech model on its own, as the turn
        // re-transcription does: TAURSCRIBE_MEMPROBE_LONG_SECS=30,90,180
        if let Ok(lengths) = std::env::var("TAURSCRIBE_MEMPROBE_LONG_SECS") {
            let (audio, rate) = crate::meetings::diarization::read_room_audio(std::path::Path::new(&source)).unwrap();
            let pcm = crate::audio::audio_preprocess::resample_mono_to_16k(&audio, rate).unwrap();
            for secs in lengths.split(',').map(|v| v.trim().parse::<usize>().unwrap()) {
                let slice = &pcm[..(secs * 16_000).min(pcm.len())];
                let t = std::time::Instant::now();
                let _ = gguf
                    .as_ref()
                    .unwrap()
                    .lock()
                    .unwrap()
                    .transcribe_chunk(slice, 16_000, None)
                    .unwrap();
                crate::app::memory::trim_process_memory();
                println!(
                    "MEMPROBE long_turn secs={secs} footprint_mb={} took_ms={}",
                    mb(),
                    t.elapsed().as_millis()
                );
            }
            return;
        }
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        for run in 0..runs {
            let wav = tmp.join(format!("joined-{run}.wav"));
            let started = std::time::Instant::now();
            recording_import::join_cancellable(std::slice::from_ref(&source), &wav, || Ok(())).unwrap();
            let (samples, rate) = crate::meetings::diarization::read_room_audio(&wav).unwrap();
            let pcm = crate::audio::audio_preprocess::resample_mono_to_16k(&samples, rate).unwrap();
            println!(
                "MEMPROBE run={run} read footprint_mb={} samples_mb={} rate={rate}",
                mb(),
                samples.len() * 4 / (1024 * 1024)
            );
            let mut cached = crate::meetings::meeting_transcript::TimedTranscript::default();
            let neural = std::thread::scope(|scope| {
                let mut worker = None;
                for (index, (start, end)) in crate::meetings::meeting_transcript::chunk_ranges(&pcm)
                    .into_iter()
                    .enumerate()
                {
                    let part = gguf
                        .as_ref()
                        .unwrap()
                        .lock()
                        .unwrap()
                        .transcribe_timed_cancellable(&pcm[start..end], &cancel)
                        .unwrap();
                    cached.append(part, start as u64 / 16);
                    if index == 0
                        && crate::meetings::neural_diarizer::model_path().is_some()
                        && crate::meetings::meeting_transcript::can_overlap_diarization()
                    {
                        let audio = &pcm;
                        worker = Some(scope.spawn(move || {
                            crate::meetings::neural_diarizer::diarize_16k_with_raw(audio).map(|(turns, _)| turns)
                        }));
                    }
                }
                worker.map(|w| w.join().unwrap()).or_else(|| {
                    (std::env::var("TAURSCRIBE_MEMPROBE_NEURAL").as_deref() == Ok("1"))
                        .then(|| crate::meetings::neural_diarizer::diarize_16k_with_raw(&pcm).map(|(turns, _)| turns))
                })
            });
            // As the app on Apple Silicon: diarize and refine in its worker process.
            // TAURSCRIBE_MEMPROBE_WORKER_EXE=.../Taurscribe.app/Contents/MacOS/taurscribe
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            let neural = match std::env::var("TAURSCRIBE_MEMPROBE_WORKER_EXE") {
                Ok(exe) => Some(crate::meetings::neural_diarizer::diarize_and_refine_with_worker(
                    std::path::Path::new(&exe),
                    &pcm,
                    true,
                    None,
                )),
                Err(_) => neural,
            };
            let refined_by_worker = std::env::var("TAURSCRIBE_MEMPROBE_WORKER_EXE").is_ok();
            println!("MEMPROBE run={run} transcribed footprint_mb={}", mb());
            let mut transcribe = crate::dictation::commands::recording::meeting_turn_transcriber(
                ASREngine::Granite,
                &whisper,
                gguf.as_ref(),
            )
            .unwrap();
            let turns = if refined_by_worker {
                crate::meetings::diarization::finish_room_import_refined(
                    &crate::meetings::diarization::RoomRecording {
                        samples: &samples,
                        sample_rate: rate,
                        snippets_dir: &tmp.join("snippets"),
                        stamp: run as i64,
                        cached: &cached,
                    },
                    transcribe.as_mut(),
                    neural.unwrap().unwrap(),
                )
                .unwrap()
            } else {
                crate::meetings::diarization::finish_room_import(
                    &crate::meetings::diarization::RoomRecording {
                        samples: &samples,
                        sample_rate: rate,
                        snippets_dir: &tmp.join("snippets"),
                        stamp: run as i64,
                        cached: &cached,
                    },
                    transcribe.as_mut(),
                    None,
                    // The probe measures labelling without overlap separation.
                    neural.map(|r| r.map(|turns| (turns, Vec::new()))),
                )
                .unwrap()
            };
            println!("MEMPROBE run={run} labeled footprint_mb={} turns={}", mb(), turns.len());
            drop((samples, pcm, cached, turns, transcribe));
            let _ = std::fs::remove_file(&wav);
            crate::app::memory::trim_process_memory();
            println!(
                "MEMPROBE run={run} done footprint_mb={} seconds={:.1}",
                mb(),
                started.elapsed().as_secs_f32()
            );
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn room_import_is_mixed_without_treating_stereo_as_an_echo_reference() {
        let samples: Vec<f32> = (0..48000)
            .flat_map(|i| [(i as f32 * 0.05).sin() * 0.15, (i as f32 * 0.07).sin() * 0.1])
            .collect();
        let (cleaned, rate, channels) = clean_pipeline_audio(&samples, 48000, 2, true).unwrap();
        assert_eq!(rate, 16000);
        assert_eq!(channels, 1);
        assert_eq!(cleaned.len(), 16000);
        assert!(cleaned.iter().all(|v| v.is_finite()));
        assert!(cleaned.iter().any(|v| v.abs() > 0.001));
        assert!(clean_pipeline_audio(&[0.1; 9], 48000, 2, false).is_err());
        assert!(clean_pipeline_audio(&[0.1; 10], 48000, 1, false).is_err());
    }
    #[test]
    fn call_pipeline_preserves_channel_alignment_and_duration() {
        let samples: Vec<f32> = (0..48000 * 3)
            .flat_map(|i| [(i as f32 * 0.04).sin() * 0.1, (i as f32 * 0.065).sin() * 0.1])
            .collect();
        let (cleaned, rate, channels) = clean_pipeline_audio(&samples, 48000, 2, false).unwrap();
        assert_eq!(rate, 16000);
        assert_eq!(channels, 2);
        assert_eq!(cleaned.len(), 16000 * 3 * 2);
        assert!(cleaned.iter().all(|v| v.is_finite()));
    }
}

#[cfg(test)]
mod import_batch_tests {
    #[test]
    fn inspects_every_path_above_the_old_hundred_file_limit() {
        // Invalid entries must be reported individually, not reject the whole batch.
        let paths: Vec<String> = (0..151).map(|n| format!("/missing/recording-{n}.wav")).collect();
        let result = super::inspect_recording_paths(&paths);
        assert!(result.recordings.is_empty());
        assert_eq!(result.errors.len(), paths.len());
    }
}

#[cfg(test)]
mod explicit_model_selection_tests {
    use super::*;
    #[test]
    fn explicit_import_switches_models_but_default_reuses_the_loaded_one() {
        assert!(import_model_needs_load(Some("whisper-tiny"), Some("whisper-base")));
        assert!(import_model_needs_load(Some("whisper-tiny"), None));
        assert!(import_model_needs_load(None, None));
        assert!(!import_model_needs_load(None, Some("whisper-base")));
        assert!(!import_model_needs_load(Some("whisper-base"), Some("whisper-base")));
        // Keep the queue guard strict: its request is an identity promise.
        assert!(crate::files::commands::file_transcription::file_model_needs_load(
            Some("whisper-tiny"),
            Some("whisper-base")
        )
        .is_err());
    }
}

#[cfg(test)]
mod missing_model_tests {
    #[test]
    fn a_named_model_picks_its_engine() {
        use super::{engine_for_model, ASREngine};
        assert_eq!(
            engine_for_model(Some("granite-speech-5-nc"), ASREngine::Whisper),
            ASREngine::Granite
        );
        assert_eq!(
            engine_for_model(Some("cohere-transcribe-2.0-nano"), ASREngine::Whisper),
            ASREngine::Cohere
        );
        assert_eq!(
            engine_for_model(Some("cohere-transcribe-2.0"), ASREngine::Whisper),
            ASREngine::Cohere
        );
        // Old Qwen3-ASR and Parakeet ids run on Cohere.
        assert_eq!(
            engine_for_model(Some("qwen3-asr-1.7b"), ASREngine::Whisper),
            ASREngine::Cohere
        );
        assert_eq!(
            engine_for_model(Some("parakeet-tdt-0.6b-v3"), ASREngine::Whisper),
            ASREngine::Cohere
        );
        assert_eq!(
            engine_for_model(Some("small.en-q5_1"), ASREngine::Granite),
            ASREngine::Whisper
        );
        assert_eq!(engine_for_model(None, ASREngine::Cohere), ASREngine::Cohere);
    }

    use super::missing_model_message;

    #[test]
    fn an_import_needs_a_downloaded_model_of_its_engine() {
        let none: Vec<String> = Vec::new();
        assert!(missing_model_message("Whisper", None, &none)
            .unwrap()
            .starts_with("No Whisper speech model is downloaded"));
        let installed = vec!["granite-speech-5-nc".to_string()];
        assert_eq!(missing_model_message("Granite", None, &installed), None);
        assert_eq!(
            missing_model_message("Granite", Some("granite-speech-5-nc"), &installed),
            None
        );
        assert!(missing_model_message("Granite", Some("granite-other"), &installed)
            .unwrap()
            .contains("\"granite-other\" isn't downloaded"));
    }

    #[test]
    fn engine_unavailable_or_poisoned_is_an_error_not_missing_models() {
        use super::{missing_import_model, ASREngine};
        let missing_engine = missing_import_model(ASREngine::Granite, None, None).unwrap_err();
        assert!(!missing_engine.contains("is downloaded"), "{missing_engine}");

        let poisoned = std::sync::Arc::new(std::sync::Mutex::new(crate::speech::gguf_asr::GgufAsrManager::granite()));
        let clone = poisoned.clone();
        let _ = std::thread::spawn(move || {
            let _guard = clone.lock().unwrap();
            panic!("poison");
        })
        .join();
        let lock_err = missing_import_model(ASREngine::Granite, None, Some(&poisoned)).unwrap_err();
        assert!(!lock_err.contains("is downloaded"), "{lock_err}");
    }
}

#[cfg(test)]
mod unsaved_clip_tests {
    use super::UnsavedClips;

    fn names(dir: &std::path::Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn a_stopped_import_leaves_no_speaker_voice_clips() {
        let _db = crate::app::test_profile::app_db_lock()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let snippets = std::env::temp_dir().join(format!("taurscribe-clips-{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&snippets).unwrap();
        std::fs::write(snippets.join("snippet_770011_remote_1.wav"), b"another meeting").unwrap();
        // Three 4 s stretches of tone with silence between, as speech.
        let mut samples = vec![0.0f32; 16_000 * 18];
        for (n, start) in [0usize, 6, 12].into_iter().enumerate() {
            let tone = samples.iter_mut().enumerate().skip(start * 16_000).take(4 * 16_000);
            for (i, sample) in tone {
                *sample = 0.3 * (i as f32 * (0.05 + 0.04 * n as f32)).sin();
            }
        }
        let cached = crate::meetings::meeting_transcript::TimedTranscript::default();
        let stamp = 77_001;
        let clips = UnsavedClips::new(&snippets, stamp);
        let mut transcribe =
            |_: &[f32], _: u32| -> Result<String, String> { Err(crate::meetings::meeting_job::STOPPED.to_string()) };
        let result = crate::meetings::diarization::finish_room_import(
            &crate::meetings::diarization::RoomRecording {
                samples: &samples,
                sample_rate: 16_000,
                snippets_dir: &snippets,
                stamp,
                cached: &cached,
            },
            &mut transcribe,
            None,
            None,
        );
        assert!(result.is_err(), "the stopped import must fail");
        assert!(
            names(&snippets).len() > 1,
            "no clips were written, so this checks nothing"
        );
        drop(clips);
        assert_eq!(names(&snippets), ["snippet_770011_remote_1.wav"]);

        // A meeting that was saved keeps its clips.
        std::fs::write(snippets.join("snippet_77001_remote_1.wav"), b"clip").unwrap();
        UnsavedClips::new(&snippets, stamp).saved();
        assert_eq!(names(&snippets).len(), 2);
        std::fs::remove_dir_all(snippets).unwrap();
    }
}
