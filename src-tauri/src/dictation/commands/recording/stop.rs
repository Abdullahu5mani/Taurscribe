//! Stopping: the final transcript, history and the saved meeting.

use super::*;
use crate::speech::lanes;

/// Length of a WAV in milliseconds (None when unreadable).
pub(super) fn wav_duration(path: &std::path::Path) -> Option<u64> {
    hound::WavReader::open(path)
        .ok()
        .map(|r| r.duration() as u64 * 1000 / r.spec().sample_rate.max(1) as u64)
}

/// The engine a finished meeting's pass loaded that should now be unloaded:
/// none while dictation uses it, or while another meeting job is running or
/// waiting (`meeting_jobs_idle` false), since that job needs it next.
pub(super) fn meeting_engine_to_unload(
    meeting_engine: Option<ASREngine>,
    dictation_engine: ASREngine,
    meeting_jobs_idle: bool,
) -> Option<ASREngine> {
    meeting_engine.filter(|engine| *engine != dictation_engine && meeting_jobs_idle)
}

/// Whether a stopped recording's capture file stays on disk. A saved meeting
/// has its own copy of the audio, so its capture goes even when there were
/// warnings (they are still reported); otherwise warnings or a dictation that
/// could not be saved keep it for the user.
pub(super) fn keeps_capture(
    kind: RecordingKind,
    has_warnings: bool,
    meeting_saved: bool,
    history_not_saved: bool,
    keep_recording: bool,
) -> bool {
    if kind == RecordingKind::Meeting && meeting_saved {
        return false;
    }
    has_warnings || history_not_saved || (keep_recording && kind == RecordingKind::Dictation)
}

/// Length of a WAV in milliseconds (0 when unreadable).
pub(super) fn wav_duration_ms(path: &std::path::Path) -> u64 {
    wav_duration(path).unwrap_or(0)
}

/// Shortest dictation that is kept: anything shorter is usually an accidental
/// tap of the hotkey.
pub(crate) const MIN_DICTATION_MS: u64 = 300;

/// A dictation with nothing to transcribe: a tap too short to keep, or no
/// speech. Never a meeting. The length is checked first: a tap released before
/// a slow microphone sent anything leaves an empty file that can't be decoded.
pub(super) fn nothing_to_transcribe(
    finish: capture_plan::Finish,
    path: &str,
    duration_ms: Option<u64>,
) -> Result<bool, String> {
    if !finish.is_meeting() && duration_ms.is_some_and(|ms| ms < MIN_DICTATION_MS) {
        return Ok(true);
    }
    finish.dictation_lacks_speech(path)
}

/// Whether a recording is a dictation or a meeting. Decided when it starts (a
/// call or in-person recording is a meeting), never guessed afterwards.
#[derive(serde::Serialize, Debug, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum RecordingKind {
    Dictation,
    Meeting,
}

/// Where a dictation's transcript was stored.
#[derive(serde::Serialize, Debug, PartialEq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum HistoryOutcome {
    /// History row `id`; the UI updates it with its final text.
    Saved { id: i64 },
    /// Saving failed; the recording is kept at `recording_path`.
    NotSaved {
        error: String,
        recording_path: Option<String>,
    },
    /// Nothing to save here: a meeting (saved in Meetings), a recording that
    /// was too short, or one with no speech.
    Skipped,
}

/// Everything the UI needs from a stopped recording.
#[derive(serde::Serialize, Debug)]
pub struct RecordingOutcome {
    pub warnings: Vec<String>,
    pub recording_path: Option<String>,
    pub transcript: String,
    pub kind: RecordingKind,
    pub meeting_id: Option<i64>,
    /// Length of the audio captured, from the samples written: it excludes the
    /// processing after Stop and includes the short tail captured after it.
    pub duration_ms: Option<u64>,
    /// A dictation shorter than MIN_DICTATION_MS: not saved, and not pasted.
    pub too_short: bool,
    pub history: HistoryOutcome,
    /// One-time grant for `type_text` to paste this dictation's text. Only
    /// set for a dictation with text to paste.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paste_token: Option<String>,
    /// The window that was in front when this dictation stopped, for
    /// `type_text`'s `only_into`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_window: Option<String>,
}

pub(super) fn engine_id(engine: ASREngine) -> &'static str {
    engine.id()
}

pub(super) fn save_recording_warnings(path: &str, warnings: &[String]) -> Result<(), String> {
    use std::io::Write;
    let target = Path::new(path).with_extension("warnings.json");
    let temporary = target.with_extension(format!("tmp-{}", rand::random::<u64>()));
    let result = (|| {
        let bytes = serde_json::to_vec(&serde_json::json!({
            "recording_path": path, "warnings": warnings,
        }))
        .map_err(|e| e.to_string())?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|e| e.to_string())?;
        file.write_all(&bytes).map_err(|e| e.to_string())?;
        file.sync_all().map_err(|e| e.to_string())?;
        std::fs::rename(&temporary, &target).map_err(|e| e.to_string())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

/// What a stop needs to store its result.
pub(super) struct Finishing<'a> {
    pub(super) warnings: Vec<String>,
    pub(super) kind: RecordingKind,
    pub(super) finish: capture_plan::Finish,
    pub(super) meeting_info: Option<crate::meetings::meeting_detector::MeetingInfo>,
    pub(super) path: Option<&'a str>,
    pub(super) active_engine: ASREngine,
    pub(super) whisper_arc: &'a Arc<std::sync::Mutex<crate::speech::whisper::WhisperManager>>,
    pub(super) gguf: Option<&'a Arc<std::sync::Mutex<crate::speech::gguf_asr::GgufAsrManager>>>,
    pub(super) model_id: Option<String>,
    pub(super) duration_ms: Option<u64>,
    pub(super) started: std::time::Instant,
}

impl Finishing<'_> {
    /// Stores the result (a meeting in Meetings, a dictation in history) and
    /// only then deletes the temporary recording. A dictation that could not
    /// be stored keeps its recording, as does one whose final pass failed
    /// (`keep_recording`).
    pub(super) fn conclude(self, transcript: String, keep_recording: bool) -> Result<RecordingOutcome, String> {
        let path = self.path;
        self.conclude_with(
            transcript,
            keep_recording,
            |text, engine, duration, processing, model| {
                crate::library::commands::history::record_dictation_with_audio(
                    text, engine, duration, processing, model, path,
                )
                .map_err(String::from)
            },
        )
    }

    /// `conclude`, with the history store passed in (tests use a fake one).
    pub(super) fn conclude_with(
        mut self,
        transcript: String,
        keep_recording: bool,
        save_dictation: impl FnOnce(&str, &str, Option<i64>, Option<i64>, Option<&str>) -> Result<i64, String>,
    ) -> Result<RecordingOutcome, String> {
        if !self.warnings.is_empty() {
            if let Some(path) = self.path {
                if let Err(error) = save_recording_warnings(path, &self.warnings) {
                    self.warnings
                        .push(format!("Could not store recording diagnostics: {error}"));
                }
            }
        }
        let too_short = self.kind == RecordingKind::Dictation && self.duration_ms.is_some_and(|d| d < MIN_DICTATION_MS);
        let (meeting_id, history) = match self.kind {
            RecordingKind::Meeting => {
                let id = self.finish.save(capture_plan::RecordedMeeting {
                    in_person: self.finish.is_in_person(),
                    speakers: self.finish.speakers(),
                    recording_path: self.path,
                    final_text: &transcript,
                    meeting_info: self.meeting_info,
                    active_engine: self.active_engine,
                    whisper_arc: self.whisper_arc,
                    gguf: self.gguf,
                    transcription_model: self.model_id.as_deref(),
                })?;
                (id, HistoryOutcome::Skipped)
            }
            // Nothing heard is skipped; a transcription that failed (empty text
            // with warnings) is kept with its audio so it can be re-transcribed.
            RecordingKind::Dictation if too_short || (transcript.trim().is_empty() && self.warnings.is_empty()) => {
                (None, HistoryOutcome::Skipped)
            }
            RecordingKind::Dictation => {
                match save_dictation(
                    &transcript,
                    engine_id(self.active_engine),
                    self.duration_ms.map(|d| d as i64),
                    Some(self.started.elapsed().as_millis() as i64),
                    self.model_id.as_deref(),
                ) {
                    Ok(id) => (None, HistoryOutcome::Saved { id }),
                    Err(error) => {
                        log::warn!("[HISTORY] Could not save the dictation; keeping its recording: {error}");
                        let recording_path = self.path.map(str::to_string);
                        (None, HistoryOutcome::NotSaved { error, recording_path })
                    }
                }
            }
        };
        let keep = keeps_capture(
            self.kind,
            !self.warnings.is_empty(),
            meeting_id.is_some(),
            matches!(history, HistoryOutcome::NotSaved { .. }),
            keep_recording,
        );
        if !keep {
            if let Some(path) = self.path {
                let _ = std::fs::remove_file(path);
                // The diagnostics written beside it describe a file now gone;
                // the warnings themselves are in the outcome and the log.
                if self.kind == RecordingKind::Meeting {
                    let _ = std::fs::remove_file(Path::new(path).with_extension("warnings.json"));
                }
            }
        }
        Ok(RecordingOutcome {
            warnings: self.warnings,
            recording_path: if keep { self.path.map(str::to_string) } else { None },
            transcript,
            kind: self.kind,
            meeting_id,
            duration_ms: self.duration_ms,
            too_short,
            history,
            paste_token: None,
            target_window: None,
        })
    }
}

pub(super) fn session_vocabulary(state: &AudioState) -> (Vec<String>, bool) {
    let (mut words, bias) = crate::dictation::context::load_custom_vocabulary_from_settings();
    words.extend(
        state
            .session_vocabulary
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned(),
    );
    words.sort();
    words.dedup();
    (words, bias)
}

pub(super) struct RecordedMeetingProcessing {
    pub(super) queued: Option<crate::meetings::meeting_job::QueuedMeetingJob>,
    pub(super) active: Option<crate::meetings::meeting_job::MeetingJob>,
    pub(super) payload: serde_json::Value,
}
impl RecordedMeetingProcessing {
    pub(super) fn start(&mut self, app: &AppHandle) -> Result<(), String> {
        crate::meetings::commands::meeting_import::remember_queued_recording(self.payload.clone());
        let _ = app.emit(crate::app::events::MEETING_PROCESSING_QUEUED, self.payload.clone());
        self.active = Some(self.queued.take().ok_or("Meeting job already started")?.wait()?);
        crate::meetings::commands::meeting_import::remember_meeting_processing(self.payload.clone());
        let _ = app.emit(crate::app::events::MEETING_PROCESSING_STARTED, self.payload.clone());
        Ok(())
    }
}

/// What `stop_recording_blocking` finishes: the closed capture and everything
/// needed to transcribe, save and (for a meeting) process it.
pub(super) struct StopRequest {
    pub(super) recording: crate::audio::mic_stream::RecordingHandle,
    pub(super) active_engine: ASREngine,
    pub(super) session_transcript: Arc<std::sync::Mutex<String>>,
    pub(super) last_recording_path: Option<String>,
    pub(super) whisper_arc: Arc<std::sync::Mutex<crate::speech::whisper::WhisperManager>>,
    pub(super) gguf: Option<Arc<std::sync::Mutex<crate::speech::gguf_asr::GgufAsrManager>>>,
    pub(super) vad_arc: Arc<std::sync::Mutex<crate::speech::vad::VADManager>>,
    pub(super) kind: RecordingKind,
    pub(super) finish: capture_plan::Finish,
    pub(super) meeting_info: Option<crate::meetings::meeting_detector::MeetingInfo>,
    pub(super) model_id: Option<String>,
    pub(super) started: std::time::Instant,
    pub(super) app: AppHandle,
    pub(super) vocabulary: (Vec<String>, bool),
    /// A meeting's final model, loaded once the microphone is closed and the
    /// recording transition is released. Loading it first (5 s for Cohere on
    /// a MacBook Air) kept the microphone open and refused the dictation
    /// pressed right after the call ended.
    pub(super) prepare_engine: Option<PrepareEngine>,
}

/// The engine, its manager and model id that a stop's final pass uses.
pub(super) type PreparedEngine = (
    ASREngine,
    Arc<std::sync::Mutex<crate::speech::whisper::WhisperManager>>,
    Option<Arc<std::sync::Mutex<crate::speech::gguf_asr::GgufAsrManager>>>,
    Option<String>,
);
pub(super) type PrepareEngine = Box<dyn FnOnce() -> PreparedEngine + Send>;

/// macOS fix: Extracted the heavy blocking core of stop_recording into a
/// separate function so it can be dispatched via spawn_blocking. This keeps
/// the macOS AppKit main thread free during thread joins, VAD processing,
/// and Whisper inference which would otherwise freeze the window.
pub(super) fn stop_recording_blocking(
    request: StopRequest,
    (transition, final_passes): (
        &mut Option<crate::app::state::RecordingTransitionGuard>,
        &Arc<std::sync::atomic::AtomicUsize>,
    ),
    meeting_processing: &mut Option<RecordedMeetingProcessing>,
) -> Result<RecordingOutcome, String> {
    let StopRequest {
        recording,
        active_engine,
        session_transcript,
        last_recording_path,
        whisper_arc,
        gguf,
        vad_arc,
        kind,
        finish,
        meeting_info,
        model_id,
        started,
        app,
        vocabulary,
        prepare_engine,
    } = request;
    // Brief tail capture for OS audio scheduling; silence padding in the
    // transcriber thread handles the actual word-boundary safety margin.
    let capture_loss = recording.capture_loss.clone();
    log_stop_step(started, "stop accepted");
    let (teardown, mut tail) = close_recording(recording, 80);
    log_stop_step(started, "microphone closed");
    if finish.is_meeting() {
        crate::meetings::meeting_live::end(&app);
    }
    // Auto-record on Discord waited for someone else to talk and nobody did:
    // there is nothing to keep (meeting_wait.rs).
    let nobody_joined = crate::meetings::meeting_wait::finish();
    crate::meetings::meeting_wait::emit(&app);
    if finish.discard_abandoned_call(nobody_joined, last_recording_path.as_deref()) {
        log::info!("[MEETING] Nobody else talked on the call; nothing saved");
        return Ok(RecordingOutcome {
            warnings: vec!["Nobody else talked on the call, so nothing was saved.".into()],
            recording_path: None,
            transcript: String::new(),
            kind,
            meeting_id: None,
            duration_ms: None,
            too_short: false,
            history: HistoryOutcome::Skipped,
            paste_token: None,
            target_window: None,
        });
    }
    // The microphone is closed and the live transcriber has stopped: a
    // dictation's remaining work only reads its own WAV and text, so the next
    // dictation may start while it finishes.
    let session_transcript = Arc::new(std::sync::Mutex::new(session_transcript.lock_or_recover().clone()));
    // Live text stands in for the final pass only when that pass can't run; it
    // then needs the tail the preview hadn't reached.
    let mut complete_live_text = || {
        if let Some(flush) = tail.take() {
            flush(&session_transcript);
        }
    };
    let mut final_pass = transition.take().map(|t| t.into_final_pass(final_passes));
    // A meeting waits for its turn before its model loads: an earlier meeting
    // (or an import) still processing keeps the engine it is using.
    if let Some(processing) = meeting_processing {
        processing.start(&app)?;
    }
    // The next recording may start from here, so the meeting's model loads now.
    let (active_engine, whisper_arc, gguf, model_id) = match prepare_engine {
        Some(prepare) => {
            let prepared = prepare();
            log_stop_step(started, "meeting model ready");
            prepared
        }
        None => (active_engine, whisper_arc, gguf, model_id),
    };
    if lanes::is_lane(&whisper_arc) {
        // Nothing here touches dictation's model: its live text can carry on.
        drop(final_pass.take());
    }
    let mut finishing = Finishing {
        warnings: capture_loss.warnings(),
        kind,
        finish,
        meeting_info,
        path: last_recording_path.as_deref(),
        active_engine,
        whisper_arc: &whisper_arc,
        gguf: gguf.as_ref(),
        model_id,
        duration_ms: last_recording_path
            .as_deref()
            .and_then(|p| wav_duration(std::path::Path::new(p))),
        started,
    };
    if let Err(write_error) = teardown {
        finishing.warnings.push(write_error.clone());
        // The WAV is incomplete (e.g. a full disk), but the live transcriber
        // already has the text: keep it rather than losing the dictation.
        complete_live_text();
        let live = session_transcript.lock_or_recover().clone();
        if live.trim().is_empty() {
            return Err(write_error);
        }
        log::error!("[ERROR] {write_error}; using the live transcript");
        let (custom_vocab, _) = vocabulary.clone();
        let text = crate::dictation::context::apply_custom_vocabulary_casing(&clean_transcript(&live), &custom_vocab);
        // A meeting is saved from the partial WAV where possible. Its text lives
        // only in the meeting, so a failed save is an error (the WAV is kept),
        // never reported as saved.
        return finishing
            .conclude(text, true)
            .map_err(|e| format!("{write_error}; the meeting could not be saved: {e}"));
    }

    // Every dictation engine must admit speech from the original saved capture.
    // In particular, Granite/Cohere's final pass and Whisper's no-segment fallback
    // must never turn a quiet recording into a guessed phrase or reuse live text.
    if let Some(path) = last_recording_path.as_deref() {
        if nothing_to_transcribe(finish, path, finishing.duration_ms)? {
            log::info!("[DICTATION] Too short or no sustained speech; skipping inference, history and paste");
            return finishing.conclude(String::new(), false);
        }
        if !finish.is_meeting() {
            log_stop_step(started, "speech check");
        }
    }

    // Ensure final inference pass runs on P-cores with elevated priority on Windows
    crate::app::platform_tuning::apply_thread_performance_affinity();

    // A meeting is transcribed turn by turn when it is saved (diarization in
    // `process_meeting_at`), which threw away a whole-file pass made here.
    // Its live transcript goes along only as the fallback for a recording
    // where no turn gets text. With no live text at all (the live transcript
    // was paused throughout) the whole-file pass still runs, as that fallback;
    // its failing no longer stops the meeting being saved.
    if finish.is_meeting() {
        complete_live_text();
        let live = session_transcript.lock_or_recover().clone();
        let (custom_vocab, _) = vocabulary.clone();
        let mut fallback = live;
        if fallback.trim().is_empty() {
            if let Some(path) = last_recording_path.as_deref() {
                match meeting_whole_file_text(
                    active_engine,
                    &whisper_arc,
                    gguf.as_ref(),
                    &vad_arc,
                    path,
                    &custom_vocab,
                    finish,
                ) {
                    Ok(text) => {
                        log_stop_step(started, "whole-file fallback transcription");
                        fallback = text;
                    }
                    Err(e) => {
                        crate::meetings::meeting_job::check_current()?;
                        log::warn!("[MEETING] No live transcript and the whole-file pass failed; saving from the speaker turns: {e}");
                    }
                }
            }
        }
        let final_text = if fallback.trim().is_empty() {
            String::new()
        } else {
            crate::dictation::context::apply_custom_vocabulary_casing(&clean_transcript(&fallback), &custom_vocab)
        };
        log::info!(
            "[FINAL_TRANSCRIPT] (meeting fallback)\n{}",
            crate::app::log_file::spoken(&final_text)
        );
        return finishing.conclude(final_text, false);
    }

    // Final dictation text must not inherit word cuts from the live preview.
    // Fixed-length preview chunks can split a word even without queue loss.
    if finish.runs_whole_file_pass(active_engine) {
        match (gguf.as_ref(), last_recording_path.as_ref()) {
            (Some(granite), Some(path)) => {
                let cancel = finish.final_pass_cancel();
                if let Some(cancel) = &cancel {
                    crate::meetings::meeting_job::check(cancel)?;
                }
                match load_recording_for_final_pass(path)
                    .inspect(|_| log_stop_step(started, "recording read"))
                    .and_then(|audio| transcribe_final_pass(granite, audio, cancel.as_ref()))
                {
                    Ok(raw_text) => {
                        log_stop_step(started, "final transcription");
                        let cleaned = clean_transcript(&raw_text);
                        let (custom_vocab, _) = vocabulary.clone();
                        let final_text =
                            crate::dictation::context::apply_custom_vocabulary_casing(&cleaned, &custom_vocab);
                        log::info!(
                            "[FINAL_TRANSCRIPT] ({} final)\n{}",
                            engine_label(active_engine),
                            crate::app::log_file::spoken(&final_text)
                        );
                        let outcome = finishing.conclude(final_text, false);
                        log_stop_step(started, "saved to history");
                        return outcome;
                    }
                    Err(e) => {
                        if let Some(cancel) = &cancel {
                            crate::meetings::meeting_job::check(cancel)?;
                        }
                        finishing
                            .warnings
                            .push(format!("Final transcription failed; live text may be incomplete: {e}"));
                        log::error!("[ERROR] Final pass failed; using the live transcript: {e}");
                    }
                }
            }
            _ => {
                finishing.warnings.push("Final transcription could not run because the saved recording or model is unavailable; live text may be incomplete.".into());
                log::error!("[ERROR] Final pass skipped: no saved recording or model");
            }
        }
    }

    // Engines that transcribe while recording (their tail is flushed into the
    // session transcript at teardown) need no final pass. The final pass below is
    // Whisper's: running it for a GGUF engine fails with "Whisper context not initialized".
    if finish.live_transcript_is_enough(active_engine) {
        complete_live_text();
        let engine_name = engine_label(active_engine);
        log::info!(
            "[PROCESSING] Skipping final pass ({} streaming is sufficient)",
            engine_name
        );
        let transcript = session_transcript.lock_or_recover().clone();
        let (custom_vocab, _) = vocabulary.clone();
        let final_text = if transcript.trim().is_empty() {
            String::new()
        } else {
            let cleaned = clean_transcript(&transcript);
            crate::dictation::context::apply_custom_vocabulary_casing(&cleaned, &custom_vocab)
        };
        log::info!(
            "[FINAL_TRANSCRIPT] (Raw)\n{}",
            crate::app::log_file::spoken(&final_text)
        );
        return finishing.conclude(final_text, false);
    }

    if let Some(path) = last_recording_path.as_deref() {
        log::info!(
            "[PROCESSING] Running final high-quality transcription with VAD on: {}",
            path
        );

        // Build dynamic decoder prompt combining user custom vocabulary and active window context
        let (custom_vocab, context_bias_enabled) = vocabulary.clone();
        // The window title needs the Accessibility API on macOS, which must be
        // called on the main thread; this runs on a worker thread.
        let active_window = if context_bias_enabled {
            crate::dictation::context::active_window_title(&app)
        } else {
            None
        };
        let prompt = crate::dictation::context::build_dynamic_prompt(&custom_vocab, active_window.as_deref());
        if let Some(ref p) = prompt {
            log::info!(
                "[CONTEXT] Dynamic decoder prompt ({} chars): \"{}\"",
                p.len(),
                crate::app::log_file::spoken(p)
            );
        }

        let cancel = finish.final_pass_cancel();
        // A dictation decodes one greedy path, as macOS always has: beam search
        // gave the same text on the speech fixtures and was ~120 ms slower on a
        // laptop GPU. Meetings keep beam search.
        let decoding = finish.whisper_decoding();
        let result = whisper_final_pass(&whisper_arc, &vad_arc, path, prompt.as_deref(), cancel, decoding);

        match result {
            Ok(raw_text) => {
                log::info!("[FINAL_TRANSCRIPT] (Raw)\n{}", crate::app::log_file::spoken(&raw_text));
                let cleaned = clean_transcript(&raw_text);
                let final_text = crate::dictation::context::apply_custom_vocabulary_casing(&cleaned, &custom_vocab);
                finishing.conclude(final_text, false)
            }
            Err(e) => {
                if finish.is_meeting() {
                    crate::meetings::meeting_job::check_current()?;
                }
                finishing
                    .warnings
                    .push(format!("Final transcription failed; live text may be incomplete: {e}"));
                log::error!("[ERROR] Final transcription failed: {}", e);
                complete_live_text();
                // With no live text either, the dictation is saved with its audio
                // and no text: History offers to transcribe it again.
                let live = session_transcript.lock_or_recover().clone();
                let fallback = clean_transcript(&live);
                let (custom_vocab, _) = vocabulary.clone();
                let fallback = crate::dictation::context::apply_custom_vocabulary_casing(&fallback, &custom_vocab);
                // The final pass failed: a dictation keeps its audio.
                finishing.conclude(fallback, true)
            }
        }
    } else {
        Err("The recording file is missing".to_string())
    }
}

/// A meeting's whole recording as one transcript, for a meeting with no live
/// text (see `stop_recording_blocking`). Cancelled with the meeting's job.
pub(super) fn meeting_whole_file_text(
    engine: ASREngine,
    whisper_arc: &Arc<std::sync::Mutex<crate::speech::whisper::WhisperManager>>,
    gguf: Option<&Arc<std::sync::Mutex<crate::speech::gguf_asr::GgufAsrManager>>>,
    vad_arc: &Arc<std::sync::Mutex<crate::speech::vad::VADManager>>,
    path: &str,
    custom_vocab: &[String],
    finish: capture_plan::Finish,
) -> Result<String, String> {
    let cancel = finish.final_pass_cancel();
    match (engine, gguf) {
        (ASREngine::Whisper, _) => {
            let prompt = crate::dictation::context::build_dynamic_prompt(custom_vocab, None);
            whisper_final_pass(
                whisper_arc,
                vad_arc,
                path,
                prompt.as_deref(),
                cancel,
                finish.whisper_decoding(),
            )
        }
        (_, Some(gguf)) => {
            let audio = load_recording_for_final_pass(path)?;
            transcribe_final_pass(gguf, audio, cancel.as_ref())
        }
        (_, None) => Err("The meeting's speech model is unavailable".into()),
    }
}

pub(super) fn meeting_finished_payload(outcome: &Result<RecordingOutcome, String>) -> serde_json::Value {
    match outcome {
        Ok(outcome) => {
            let warning = if outcome.warnings.is_empty() {
                None
            } else if outcome.meeting_id.is_none() && outcome.recording_path.is_none() {
                // Nothing was kept on purpose (nobody else talked): say why, plainly.
                Some(outcome.warnings.join(" "))
            } else {
                let recovery = outcome
                    .recording_path
                    .as_ref()
                    .map(|path| format!(" Recording retained at {path}."))
                    .unwrap_or_default();
                Some(format!(
                    "Meeting saved with incomplete audio: {}{recovery}",
                    outcome.warnings.join(" ")
                ))
            };
            serde_json::json!({ "meeting_id": outcome.meeting_id, "error": warning })
        }
        Err(message) => serde_json::json!({ "meeting_id": null, "error": message }),
    }
}

/// COMMAND: STOP RECORDING
///
/// On macOS this must be async because Tauri 2 runs synchronous commands on the
/// main (AppKit) thread — blocking it with thread joins + Whisper inference
/// freezes the entire window. Async commands are dispatched to the tokio runtime
/// instead, keeping the UI responsive.
///
/// On Windows/Linux synchronous commands already run on a thread pool so the
/// original blocking behaviour is fine, but async is harmless there too.
#[tauri::command]
pub async fn stop_recording(
    state: State<'_, AudioState>,
    app: AppHandle,
    reason: Option<String>,
) -> Result<CommandResult<RecordingOutcome>, String> {
    let started = std::time::Instant::now();
    if let Some(reason) = reason.as_deref().filter(|r| !r.trim().is_empty()) {
        log::info!("[RECORDING] Stopping by itself: {reason}");
    }
    let recording_transition = state.begin_recording_session_transition()?;
    let final_passes = state.final_passes.clone();
    let model_operation = Arc::new(state.begin_recording_end_operation()?);
    // --- Quick state access (non-blocking, just mutex snapshots) ---
    state.recording_paused.store(false, Ordering::Relaxed);

    let Some(recording) = state.recording_handle.lock_or_recover().take() else {
        return Ok(CommandResult::err("not_recording", "Not recording"));
    };
    let file_priority = state.recording_file_priority.lock_or_recover().take();
    let continuation_claim = crate::meetings::meeting_continuation::detach_recording_claim();
    emit_recording_state(&app, &state);

    let active_engine = *state.active_engine.lock_or_recover();
    let session_transcript = state.session_transcript.clone();
    let last_recording_path = state.last_recording_path.lock_or_recover().clone();
    let whisper_arc = state.whisper.clone();
    let gguf = state.gguf_manager(active_engine);
    let vad_arc = state.vad.clone();

    let plan = capture_plan::CapturePlan::take_session()
        .unwrap_or_else(|| capture_plan::CapturePlan::resolve(recording.mode, None, recording.speakers));
    let finish = plan.finish();
    let active_meeting = finish.meeting_for_saving(
        state.recording_meeting.lock_or_recover().take(),
        state.meeting_detector.get_status().active_meetings.into_iter().next(),
    );
    // A call recording is a meeting recording even when no meeting app was
    // detected: it is saved to the meetings area (as "Direct Audio") instead of
    // being treated as dictation. So is an in-person one (as "In person").
    let kind = if finish.is_meeting() {
        RecordingKind::Meeting
    } else {
        RecordingKind::Dictation
    };
    let is_meeting = kind == RecordingKind::Meeting;
    // Off the async worker: on macOS this waits for the main thread.
    let target_window = (!is_meeting).then(|| {
        let app = app.clone();
        tauri::async_runtime::spawn_blocking(move || crate::dictation::context::front_window_key(&app))
    });
    let model_id = match active_engine {
        ASREngine::Whisper => state.whisper_snapshot().model,
        other => state.gguf_snapshot(other).and_then(|s| s.model_id),
    };
    // A meeting is transcribed again in full once it ends, with the final model
    // from Settings → Meetings (Cohere Transcribe 2 by default). With none,
    // a small Whisper preview is still redone with Granite. The preview's
    // model keeps serving dictation. "Keep live transcript" means no other
    // model at all, not even that automatic Granite upgrade.
    let meeting_setting = capture_plan::meeting_model_setting();
    let keep_live_model = meeting_setting.as_deref() == Some(capture_plan::KEEP_LIVE_TRANSCRIPT);
    let meeting_upgrade = if is_meeting && !keep_live_model {
        // Read from disk, not the managers: the live preview can still hold
        // an engine's lock here, and a busy lock read as "nothing installed".
        let gguf_ids = |models: &[crate::speech::gguf_asr::GgufModelSpec]| -> Vec<String> {
            crate::speech::gguf_asr::list_available(models)
                .map(|models| models.into_iter().map(|m| m.id).collect())
                .unwrap_or_default()
        };
        let granite_installed = gguf_ids(crate::speech::gguf_asr::GRANITE_MODELS);
        let cohere_installed = gguf_ids(crate::speech::gguf_asr::COHERE_MODELS);
        let defaults_installed: Vec<String> = cohere_installed.iter().chain(&granite_installed).cloned().collect();
        let chosen = capture_plan::final_model_choice(meeting_setting.as_deref(), &defaults_installed);
        let installed: Vec<String> = if chosen.is_some() {
            let mut all = granite_installed.clone();
            all.extend(cohere_installed);
            all.extend(
                crate::speech::whisper::WhisperManager::list_available_models()
                    .map(|m| m.into_iter().map(|m| m.id).collect::<Vec<_>>())
                    .unwrap_or_default(),
            );
            all
        } else {
            Vec::new()
        };
        capture_plan::CapturePlan::meeting_model_for(
            active_engine,
            model_id.as_deref(),
            chosen.as_deref(),
            &installed,
            &granite_installed,
        )
    } else {
        None
    };
    let (active_engine, gguf, model_id) = match &meeting_upgrade {
        Some((engine, id)) => (*engine, state.gguf_manager(*engine), Some(id.clone())),
        None => (active_engine, gguf, model_id),
    };
    let meeting_engine = meeting_upgrade.as_ref().map(|(engine, _)| *engine);
    let preview_engine = *state.active_engine.lock_or_recover();
    let preview_gguf = state.gguf_manager(preview_engine);
    let preview_model = match preview_engine {
        ASREngine::Whisper => state.whisper_snapshot().model,
        other => state.gguf_snapshot(other).and_then(|s| s.model_id),
    };

    let mut meeting_processing = None;
    // Transcription + diarization can take a while; let the meetings view show it.
    if is_meeting {
        let mut payload = finish.processing_identity(active_meeting.as_ref());
        let queued = crate::meetings::meeting_job::QueuedMeetingJob::enqueue();
        payload["job_id"] = serde_json::json!(queued.id);
        crate::meetings::meeting_live::assign_job(&queued.id);
        meeting_processing = Some(RecordedMeetingProcessing {
            queued: Some(queued),
            active: None,
            payload,
        });
    }

    // --- Heavy work: dispatched off the main thread via spawn_blocking so the
    //     macOS AppKit event loop stays responsive (thread joins, VAD, Whisper). ---
    let app_for_final = app.clone();
    let vocabulary = session_vocabulary(&state);
    // Moved, not cloned: the worker drops the last hold before its unload.
    let worker_operation = model_operation;
    let worker_state = (*state).clone();
    let task = crate::app::memory::spawn_inference_worker(move || {
        let _operation = worker_operation;
        let _continuation_claim = continuation_claim;
        // Capture teardown hands over to a background final-pass guard for both modes.
        let mut transition = Some(recording_transition);
        // A stopped meeting is background work now: its transcription waits
        // for dictations (asr_priority::meeting_chunk), so it must not also
        // hold the reservation of a live recording.
        let _file_priority = file_priority.filter(|_| meeting_processing.is_none());
        let mut meeting_processing = meeting_processing;
        let processing_id = meeting_processing
            .as_ref()
            .and_then(|p| p.payload["job_id"].as_str())
            .map(str::to_owned);
        let bookmark_path = last_recording_path.clone();
        let unprocessed_title = active_meeting.as_ref().map(|meeting| meeting.title.clone());
        // Load the meeting's model; if it can't load, the preview's model does the pass.
        let restore_whisper = whisper_arc.clone();
        // A final transcript set to another device runs there, beside dictation.
        let separate = is_meeting && !keep_live_model && lanes::is_separate(lanes::Job::FinalMeeting);
        let own_lane: Arc<std::sync::OnceLock<Arc<lanes::LaneUse>>> = Arc::default();
        let upgrade = meeting_upgrade.is_some();
        let wanted = meeting_upgrade.clone().or_else(|| {
            separate
                .then(|| model_id.clone().map(|id| (active_engine, id)))
                .flatten()
        });
        let prepare_engine: Option<PrepareEngine> = wanted.map(|(engine, id)| {
            let own_lane = own_lane.clone();
            let (whisper_arc, gguf) = (whisper_arc.clone(), gguf.clone());
            let model_id = model_id.clone();
            let (preview_gguf, preview_model) = (preview_gguf.clone(), preview_model.clone());
            Box::new(move || {
                if let Some(lane) = separate
                    .then(|| lanes::open(lanes::Job::FinalMeeting, engine, Some(&id)))
                    .flatten()
                {
                    let prepared = (engine, lane.whisper(), lane.gguf(engine), Some(id));
                    let _ = own_lane.set(lane);
                    return prepared;
                }
                if !upgrade {
                    return (active_engine, whisper_arc, gguf, model_id);
                }
                // Runs once this meeting owns its turn. The device the dictation
                // model runs on (the user's GPU setting) applies to this load too.
                let force_cpu = loaded_on_cpu(preview_engine, &whisper_arc, preview_gguf.as_ref());
                // Same engine as the preview: its model is replaced until the
                // last meeting job out puts it back.
                if engine == preview_engine {
                    remember_dictation_model(preview_engine, preview_model.clone(), force_cpu);
                }
                match crate::meetings::commands::meeting_import::load_import_engine(
                    engine,
                    &whisper_arc,
                    gguf.as_ref(),
                    Some(&id),
                    force_cpu,
                ) {
                    Ok(()) => (active_engine, whisper_arc, gguf, model_id),
                    Err(error) => {
                        log::warn!(
                            "[MEETING] Could not load {id} for the meeting; using {}: {error}",
                            preview_model.as_deref().unwrap_or("the active model")
                        );
                        // A failed load on the preview's engine may have unloaded
                        // the preview's model: load it again for the pass.
                        if let Err(error) = crate::meetings::commands::meeting_import::load_import_engine(
                            preview_engine,
                            &whisper_arc,
                            preview_gguf.as_ref(),
                            preview_model.as_deref(),
                            force_cpu,
                        ) {
                            log::warn!("[MEETING] Could not reload the dictation model: {error}");
                        }
                        (preview_engine, whisper_arc, preview_gguf, preview_model)
                    }
                }
            }) as PrepareEngine
        });
        let mut result = stop_recording_blocking(
            StopRequest {
                recording,
                active_engine,
                session_transcript,
                last_recording_path,
                whisper_arc,
                gguf,
                vad_arc,
                kind,
                finish,
                meeting_info: active_meeting,
                model_id,
                started,
                app: app_for_final.clone(),
                vocabulary,
                prepare_engine,
            },
            (&mut transition, &final_passes),
            &mut meeting_processing,
        );
        if let (Ok(outcome), Some(path)) = (&mut result, bookmark_path.as_deref()) {
            if let Some(id) = outcome.meeting_id {
                if let Err(error) = crate::meetings::commands::meetings::open_connection().and_then(|conn| {
                    crate::library::commands::library::attach_recording_bookmarks(
                        &conn,
                        path,
                        id,
                        outcome.duration_ms.unwrap_or(0) as i64,
                    )
                }) {
                    log::warn!("[BOOKMARKS] Could not attach recording marks: {error}");
                    outcome.warnings.push(format!(
                        "The meeting was saved, but its bookmarks could not be attached: {error}"
                    ));
                }
            }
        }
        drop(own_lane);
        // Processing was stopped or failed: put the recording in the library now.
        // It used to come back only when the app next started.
        let kept_as = match (&result, bookmark_path.as_deref()) {
            (Err(_), Some(path)) if is_meeting => crate::library::recording_recovery::keep_unprocessed(
                std::path::Path::new(path),
                unprocessed_title.as_deref(),
            ),
            _ => None,
        };
        // Publish from the worker even when its command future was cancelled.
        if is_meeting {
            let id = processing_id.as_deref().unwrap_or_default();
            crate::meetings::commands::meeting_import::finish_recorded_meeting_processing(
                id,
                result.as_ref().err().map(String::as_str),
            );
            let mut finished = meeting_finished_payload(&result);
            finished["job_id"] = serde_json::json!(id);
            finished["kept_recording_id"] = serde_json::json!(kept_as);
            let _ = app_for_final.emit(crate::app::events::MEETING_PROCESSING_FINISHED, finished);
            if let Ok(outcome) = &result {
                if let Some(meeting_id) = outcome.meeting_id {
                    let _ = app_for_final.emit(
                        crate::app::events::MEETING_PROCESSING_COMPLETE,
                        serde_json::json!({
                            "meeting_id": meeting_id, "transcript": outcome.transcript,
                        }),
                    );
                }
            }
        }
        // Put the dictation model back once the meeting is saved, unless another
        // stopped meeting is waiting to process: it loaded (or kept) the meeting
        // model already, and restoring now would swap it out from under that
        // job. The last job out restores, whether or not it swapped itself (a
        // chained meeting finds the meeting model already loaded).
        if let Some(processing) = meeting_processing.as_mut() {
            // Never got its turn (cancelled while waiting): leave the queue first.
            drop(processing.queued.take());
        }
        let owns_turn =
            meeting_processing.as_ref().is_some_and(|p| p.active.is_some()) || crate::meetings::meeting_job::idle();
        if is_meeting && owns_turn {
            if let Some((engine, model, force_cpu)) = take_dictation_model_to_restore() {
                if let Err(error) = crate::meetings::commands::meeting_import::load_import_engine(
                    engine,
                    &restore_whisper,
                    worker_state.gguf_manager(engine).as_ref(),
                    model.as_deref(),
                    force_cpu,
                ) {
                    log::warn!("[MEETING] Could not reload the dictation model: {error}");
                }
            }
        }
        // The unload waits for no model operation, transition or meeting job
        // to be active, so this stop lets go of its own first.
        drop((_operation, transition, meeting_processing));
        release_models_after_stop(&worker_state, &app_for_final, meeting_engine);
        result
    })
    .await;
    let outcome = task.unwrap_or_else(|e| Err(format!("stop_recording task failed: {}", e)));
    log_stop_step(started, "returned to the app");

    match outcome {
        Ok(mut outcome) => {
            // A dictation with text is what the UI pastes next: allow one paste.
            if outcome.kind == RecordingKind::Dictation && !outcome.too_short && !outcome.transcript.trim().is_empty() {
                outcome.paste_token = Some(mint_paste_grant());
                if let Some(window) = target_window {
                    outcome.target_window = window.await.ok().flatten();
                }
            }
            Ok(CommandResult::ok(outcome))
        }
        Err(message) => Ok(CommandResult::err("recording_stop_failed", message)),
    }
}

/// The dictation model (engine, model, on the CPU) a meeting's model replaced
/// on the same engine. Shared, not per stop: a second meeting stopped while
/// the first processes finds the meeting model already loaded, and it is the
/// last of them that puts the dictation model back.
pub(super) static DICTATION_MODEL_TO_RESTORE: std::sync::Mutex<Option<(ASREngine, Option<String>, bool)>> =
    std::sync::Mutex::new(None);

/// Notes the dictation model a meeting is about to replace. The first note
/// stands: a later meeting's "preview" may already be the meeting model.
pub(crate) fn remember_dictation_model(engine: ASREngine, model: Option<String>, force_cpu: bool) {
    DICTATION_MODEL_TO_RESTORE
        .lock_or_recover()
        .get_or_insert((engine, model, force_cpu));
}

/// The dictation model to put back, once no other stopped meeting waits to process.
pub(crate) fn take_dictation_model_to_restore() -> Option<(ASREngine, Option<String>, bool)> {
    if crate::meetings::meeting_job::recorded_jobs_waiting() {
        return None;
    }
    DICTATION_MODEL_TO_RESTORE.lock_or_recover().take()
}

/// Whether `engine`'s loaded model runs on the CPU (the user turned the GPU off).
pub(super) fn loaded_on_cpu(
    engine: ASREngine,
    whisper: &Arc<std::sync::Mutex<crate::speech::whisper::WhisperManager>>,
    gguf: Option<&Arc<std::sync::Mutex<crate::speech::gguf_asr::GgufAsrManager>>>,
) -> bool {
    match engine {
        ASREngine::Whisper => whisper.lock_or_recover().device_key() == crate::speech::gpu::CPU_DEVICE,
        _ => gguf.is_some_and(|g| g.lock_or_recover().device_key() == crate::speech::gpu::CPU_DEVICE),
    }
}

/// After a stop: unload what only this meeting needed, and everything when set
/// to unload right after each transcription. Runs on the stop's worker, so a
/// cancelled command (the control-server client went away) still does it.
pub(super) fn release_models_after_stop(state: &AudioState, app: &AppHandle, meeting_engine: Option<ASREngine>) {
    state.touch_activity();
    // An engine loaded only for this meeting's pass isn't kept in memory beside
    // the dictation model, unless dictation now uses that engine itself or
    // another meeting is still processing or waiting (the last one unloads).
    // Read the engine first: a lock taken inside an `if let` condition stays
    // held for the whole block, and the tray update below locks it again
    // (this hung the app on the MacBook Air).
    let dictation_engine = *state.active_engine.lock_or_recover();
    if let Some(engine) =
        meeting_engine_to_unload(meeting_engine, dictation_engine, crate::meetings::meeting_job::idle())
    {
        if state.unload_engine_if_idle(engine) {
            crate::app::tray::reconcile_model_loaded_tray(app, state);
        } else {
            log::info!("[MEETING] Kept {engine:?} loaded: a recording or model operation started meanwhile");
        }
    }

    // If configured to unload immediately after each transcription, free VRAM
    // now, unless the next dictation is already recording with it or another
    // meeting is still processing or waiting for it.
    if state.auto_unload_seconds.load(Ordering::Relaxed) == 1
        && state.recording_handle.lock_or_recover().is_none()
        && crate::meetings::meeting_job::idle()
    {
        if let Ok(unloaded) = state.unload_all_loaded_asr() {
            if !unloaded.is_empty() {
                crate::app::memory::trim_process_memory();
                crate::app::tray::reconcile_model_loaded_tray(app, state);
                let _ = app.emit(crate::app::events::MODEL_UNLOADED, ());
                let _ = app.emit(
                    crate::app::events::MODEL_AUTO_UNLOADED,
                    serde_json::json!({
                        "timeout_seconds": 1,
                        "unloaded_engines": unloaded,
                    }),
                );
                let _ = crate::app::tray::update_tray_icon(app, crate::app::types::AppState::Ready);
            }
        }
    }
}
