//! What a recording is allowed to do, how it is captured, and how it is saved.
//!
//! `CapturePlan::resolve` runs once when a recording starts. The recorder keeps
//! the writer, the level meter, the live preview, and teardown. It asks this
//! plan to admit the session, to choose the capture, and to finish it.

use crate::app::lock::Recover as _;
use crate::app::types::ASREngine;
use crate::audio::mic_stream::CaptureMode;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// The Meetings platform of an in-person meeting, as the list's filter shows it.
pub const IN_PERSON_PLATFORM: &str = "In person";

const DIRECT_AUDIO_PLATFORM: &str = "Direct Audio";

fn platform_name(in_person: bool) -> &'static str {
    if in_person {
        IN_PERSON_PLATFORM
    } else {
        DIRECT_AUDIO_PLATFORM
    }
}

/// A stereo room recording must not be treated as a call: reprocessing a call
/// splits the channels into "you" and "the other people". An older marker that
/// only says the file was open still uses the channel count.
pub fn recovered_platform(kind: &str, channels: u16) -> &'static str {
    let in_person = kind == "in_person" || (kind != "call" && channels <= 1);
    platform_name(in_person)
}

/// The plan for the one recording this process has open. Stop takes it back.
static SESSION: Mutex<Option<CapturePlan>> = Mutex::new(None);

/// Decisions for one recording, fixed when it starts.
#[derive(Clone, Copy, Debug)]
pub struct CapturePlan {
    mode: CaptureMode,
    denoise: bool,
    speakers: Option<usize>,
}

/// Why a recording was not admitted.
pub enum AdmitError {
    /// A command result the shell returns as-is (missing models, a huge vocabulary).
    Rejected(crate::app::types::CommandResult<String>),
    /// A start failure. The claim and the detected meeting are already cleared.
    Failed(String),
}

/// Call capture, or the selected microphone. The recorder opens whichever this says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureRoute {
    Microphone,
    Call { channels: u16, sample_rate: u32 },
}

/// What the recorder needs to open the session. The live preview receives the flags.
#[derive(Clone, Copy, Debug)]
pub struct Capture {
    pub denoise: bool,
    #[cfg_attr(not(test), allow(dead_code))]
    pub speakers: Option<usize>,
    pub route: CaptureRoute,
    pub defer_tail: bool,
    pub keep_gpu_ready: bool,
    pub meeting_preview: bool,
    /// `in_person`, `call`, or none for a dictation. Written into the recovery marker.
    pub recovery_marker: Option<&'static str>,
    pub dual_channel: bool,
    pub in_person: bool,
}

/// Finish policy for the plan stored on the session.
#[derive(Clone, Copy, Debug)]
pub struct Finish {
    plan: CapturePlan,
}

impl CapturePlan {
    pub fn resolve(mode: CaptureMode, denoise: Option<bool>, speakers: Option<usize>) -> Self {
        let in_person = mode == CaptureMode::InPerson;
        Self {
            mode,
            // RNNoise is tuned for a voice close to the mic; in a room it strips the
            // quieter voices of people further away.
            denoise: denoise.unwrap_or(true) && !in_person,
            // The count only means something for a room recording.
            speakers: speakers.filter(|_| in_person),
        }
    }

    pub fn mode(self) -> CaptureMode {
        self.mode
    }

    pub fn is_meeting(self) -> bool {
        self.mode.is_meeting()
    }

    pub fn is_call(self) -> bool {
        self.mode.is_dual_channel()
    }

    pub fn is_in_person(self) -> bool {
        self.mode == CaptureMode::InPerson
    }

    pub fn speakers(self) -> Option<usize> {
        self.speakers
    }

    /// Permissions, the Linux refusal, missing speaker models, dictation-only
    /// vocabulary, the detected meeting, the continuation claim, and `meeting_wait`.
    pub fn admit(
        &self,
        file_priority: &mut crate::speech::asr_priority::Foreground,
        state: &crate::app::state::AudioState,
        app: &tauri::AppHandle,
        vocabulary: Vec<String>,
    ) -> Result<(), AdmitError> {
        if self.is_meeting() {
            file_priority.mark_meeting();
            let missing = crate::speech::commands::model_registry::missing_meeting_speaker_models();
            if !missing.is_empty() {
                return Err(AdmitError::Rejected(crate::app::types::CommandResult::err(
                    "meeting_models_missing",
                    crate::speech::commands::model_registry::meeting_models_missing_message(&missing),
                )));
            }
        }
        if vocabulary.len() > 200 || vocabulary.iter().any(|word| word.len() > 480) {
            return Err(AdmitError::Rejected(crate::app::types::CommandResult::err(
                "invalid_profile",
                "Profile vocabulary is too large",
            )));
        }
        *state.session_vocabulary.lock_or_recover() = if self.mode == CaptureMode::Dictation {
            vocabulary
        } else {
            Vec::new()
        };

        // Only a call belongs to a detected meeting app.
        let meeting_at_start = if self.is_call() {
            state.meeting_detector.get_status().active_meetings.into_iter().next()
        } else {
            None
        };
        if let Some(key) = crate::meetings::meeting_continuation::call_key(meeting_at_start.as_ref()) {
            crate::meetings::meeting_continuation::claim_for_recording(&key);
        }
        // Auto-record on Discord or Slack keeps the call only if someone else talks (meeting_wait.rs).
        crate::meetings::meeting_wait::begin(meeting_at_start.as_ref().map(|m| m.platform.as_str()), self.is_call());
        crate::meetings::meeting_wait::emit(app);
        *state.recording_meeting.lock_or_recover() = meeting_at_start;

        if self.is_call() {
            if let Err(error) = crate::app::commands::permissions::require_meeting_permissions() {
                self.release_admission(state);
                return Err(AdmitError::Failed(error));
            }
            #[cfg(target_os = "linux")]
            {
                self.release_admission(state);
                return Err(AdmitError::Failed(
                    "Dual-channel meeting audio capture is not supported on Linux".into(),
                ));
            }
        }
        Ok(())
    }

    fn release_admission(&self, state: &crate::app::state::AudioState) {
        crate::meetings::meeting_continuation::release_recording_claim();
        *state.recording_meeting.lock_or_recover() = None;
    }

    /// Denoise, speaker count, channel count, sample rate, and the live flags.
    /// A call is `CaptureRoute::Call`; the recorder then calls `start_meeting_capture`.
    pub fn capture(self) -> Capture {
        let meeting = self.is_meeting();
        let call = self.is_call();
        Capture {
            denoise: self.denoise,
            speakers: self.speakers,
            route: if call {
                CaptureRoute::Call {
                    channels: 2,
                    sample_rate: 48_000,
                }
            } else {
                CaptureRoute::Microphone
            },
            // Meetings too: the stop held the start lock while the tail was
            // transcribed (up to 20 s of audio on a busy computer), so a
            // dictation pressed as a call ended was refused. A meeting's text
            // comes from its full pass; the tail is needed only if that fails.
            defer_tail: true,
            keep_gpu_ready: !meeting && crate::speech::gpu_ready::enabled(),
            meeting_preview: meeting,
            recovery_marker: self.recovery_marker(),
            dual_channel: call,
            in_person: self.is_in_person(),
        }
    }

    fn recovery_marker(self) -> Option<&'static str> {
        match self.mode {
            CaptureMode::Dictation => None,
            CaptureMode::InPerson => Some("in_person"),
            CaptureMode::Call => Some("call"),
        }
    }

    pub fn finish(self) -> Finish {
        Finish { plan: self }
    }

    pub fn retain_for_session(self) {
        *SESSION.lock_or_recover() = Some(self);
    }

    pub fn take_session() -> Option<Self> {
        SESSION.lock_or_recover().take()
    }

    /// The recording open now is a call (two channels: your microphone on its own).
    pub fn session_is_call() -> bool {
        SESSION.lock_or_recover().is_some_and(|plan| plan.is_call())
    }

    /// The Granite model a meeting is transcribed with instead of a small Whisper
    /// model (tiny or base): those suit live dictation but garble a whole meeting.
    /// None keeps the active model (already Granite/Cohere, a larger Whisper, or no
    /// Granite installed).
    pub fn meeting_model_upgrade(
        engine: ASREngine,
        model: Option<&str>,
        granite_installed: &[String],
    ) -> Option<String> {
        if engine != ASREngine::Whisper {
            return None;
        }
        let small = model.is_none_or(|id| {
            let id = id.to_lowercase();
            id.contains("tiny") || id.contains("base")
        });
        if !small {
            return None;
        }
        granite_installed
            .iter()
            .find(|id| id.as_str() == "granite-speech-5")
            .or_else(|| granite_installed.iter().find(|id| id.as_str() == "granite-speech-5-nc"))
            .or_else(|| granite_installed.first())
            .cloned()
    }

    /// The engine and model a meeting's final pass runs on when it differs from
    /// the live preview's: the user's choice while it is still downloaded, the
    /// default once it is deleted, otherwise the automatic Granite upgrade for a
    /// small Whisper preview.
    pub fn meeting_model_for(
        engine: ASREngine,
        model: Option<&str>,
        chosen: Option<&str>,
        installed: &[String],
        granite_installed: &[String],
    ) -> Option<(ASREngine, String)> {
        let fallback;
        let chosen = match chosen {
            Some(id) if !installed.iter().any(|m| m == id) => {
                fallback = final_model_choice(None, installed);
                fallback.as_deref()
            }
            other => other,
        };
        if let Some(id) = chosen {
            let chosen_engine = crate::meetings::commands::meeting_import::engine_for_model(Some(id), engine);
            return (chosen_engine != engine || model != Some(id)).then(|| (chosen_engine, id.to_string()));
        }
        Self::meeting_model_upgrade(engine, model, granite_installed).map(|id| (ASREngine::Granite, id))
    }
}

fn is_gguf_engine(engine: ASREngine) -> bool {
    matches!(engine, ASREngine::Granite | ASREngine::Cohere)
}

impl Finish {
    pub fn is_meeting(self) -> bool {
        self.plan.is_meeting()
    }

    pub fn is_in_person(self) -> bool {
        self.plan.is_in_person()
    }

    pub fn speakers(self) -> Option<usize> {
        self.plan.speakers()
    }

    /// The meeting a stopped recording belongs to: the one detected when it started,
    /// even if the call has since ended or another call is now detected. A meeting
    /// recording started before any call was detected takes the call detected now.
    /// Only two-channel recordings are meetings; a microphone dictation made during
    /// a call is not (the UI pastes it and keeps it in dictation history).
    pub fn meeting_for_saving<M>(self, at_start: Option<M>, at_stop: Option<M>) -> Option<M> {
        if self.plan.is_call() {
            at_start.or(at_stop)
        } else {
            None
        }
    }

    /// Granite and Cohere read a dictation's saved file once more for its
    /// final text. A meeting doesn't: it is transcribed turn by turn when it
    /// is saved, which would throw a whole-file transcript away (see
    /// `stop_recording_blocking` for its fallback).
    pub fn runs_whole_file_pass(self, engine: ASREngine) -> bool {
        is_gguf_engine(engine) && !self.plan.is_meeting()
    }

    /// Fallback when the GGUF whole-file pass cannot run: keep the live
    /// transcript instead of falling through to Whisper's final pass.
    pub fn live_transcript_is_enough(self, engine: ASREngine) -> bool {
        is_gguf_engine(engine)
    }

    /// A dictation decodes one greedy path. Meetings keep beam search.
    pub fn whisper_decoding(self) -> crate::speech::whisper::Decoding {
        if self.plan.is_meeting() {
            crate::speech::whisper::Decoding::Accurate
        } else {
            crate::speech::whisper::Decoding::Fast
        }
    }

    /// A meeting's pass can be cancelled and yields to a dictation between chunks.
    /// A dictation's pass has no cancel flag, so it never waits.
    pub fn final_pass_cancel(self) -> Option<Arc<std::sync::atomic::AtomicBool>> {
        if self.plan.is_meeting() {
            crate::meetings::meeting_job::current_cancel()
        } else {
            None
        }
    }

    /// Dictation with no sustained speech is not transcribed. A meeting is never skipped here.
    pub fn dictation_lacks_speech(self, path: &str) -> Result<bool, String> {
        if self.plan.is_meeting() {
            return Ok(false);
        }
        let (audio, rate) = crate::audio::audio_decode::decode_audio_mono_f32(Path::new(path))?;
        Ok(!crate::dictation::dictation_speech::has_speech(&audio, rate)?)
    }

    /// Nobody else talked on an auto-recorded call: delete the capture and skip the save.
    pub fn discard_abandoned_call(self, nobody_joined: bool, path: Option<&str>) -> bool {
        if !(nobody_joined && self.plan.is_meeting()) {
            return false;
        }
        if let Some(path) = path {
            crate::library::recording_recovery::discard_recording_files(Path::new(path));
        }
        true
    }

    pub fn processing_identity(
        self,
        meeting: Option<&crate::meetings::meeting_detector::MeetingInfo>,
    ) -> serde_json::Value {
        match meeting {
            Some(m) => serde_json::json!({ "title": m.title, "platform": m.platform, "app_name": m.app_name }),
            None if self.plan.is_in_person() => {
                serde_json::json!({ "title": "In-person meeting", "platform": platform_name(true), "app_name": "Taurscribe" })
            }
            None => {
                serde_json::json!({ "title": "Direct Audio recording", "platform": platform_name(false), "app_name": "Taurscribe" })
            }
        }
    }

    /// Saves the meeting. The speaker count is the one `resolve` kept for in-person,
    /// passed through to diarization without being filtered again.
    pub fn save<'a>(self, meeting: RecordedMeeting<'a>) -> Result<Option<i64>, String> {
        let RecordedMeeting {
            recording_path,
            final_text,
            meeting_info,
            active_engine,
            whisper_arc,
            gguf,
            transcription_model,
            ..
        } = meeting;
        process_and_save_meeting(RecordedMeeting {
            in_person: self.plan.is_in_person(),
            speakers: self.plan.speakers(),
            recording_path,
            final_text,
            meeting_info,
            active_engine,
            whisper_arc,
            gguf,
            transcription_model,
        })
    }
}

/// The final transcript model the user picked in Settings → Meetings (None =
/// the default, `KEEP_LIVE_TRANSCRIPT` = no second pass). Applied by the
/// frontend at startup.
static MEETING_MODEL: Mutex<Option<String>> = Mutex::new(None);

/// Stored as the meeting model when the user keeps the live transcript as the
/// final one (meetings/meetingModel.ts, KEEP_LIVE_TRANSCRIPT).
pub const KEEP_LIVE_TRANSCRIPT: &str = "live";

/// The final pass when the user hasn't chosen one: Cohere Transcribe 2, then
/// Nano, then Granite (as Settings shows it). A default that is also the live
/// model keeps the live transcript. Mirrored in meetings/meetingModel.ts.
pub const DEFAULT_FINAL_MODELS: [&str; 4] = [
    "cohere-transcribe-2.0",
    "cohere-transcribe-2.0-nano",
    "granite-speech-5",
    "granite-speech-5-nc",
];

/// The model a meeting's final pass is asked to use: the stored setting, or the
/// first default that is installed. None keeps the live transcript.
pub fn final_model_choice(setting: Option<&str>, installed: &[String]) -> Option<String> {
    match setting {
        Some(KEEP_LIVE_TRANSCRIPT) => None,
        Some(id) => Some(id.to_string()),
        None => DEFAULT_FINAL_MODELS
            .iter()
            .find(|id| installed.iter().any(|m| m == *id))
            .map(|id| id.to_string()),
    }
}

pub fn meeting_model_setting() -> Option<String> {
    MEETING_MODEL.lock_or_recover().clone()
}

pub fn set_meeting_model(model_id: Option<String>) {
    let model_id = model_id
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
        // Setup saved Whisper choices by catalog id ("whisper-tiny-en"); the
        // downloaded models are listed, and loaded, by their list id.
        .map(|id| crate::speech::commands::model_registry::whisper_list_id(&id).unwrap_or(id));
    *MEETING_MODEL.lock_or_recover() = model_id;
}

/// A meeting's next chunk waits while a dictation records or finishes, so a
/// meeting transcribed in the background never keeps the speech model from
/// it. Only a meeting's pass has a cancel flag; a dictation's never waits.
pub fn meeting_turn(
    priority: &Arc<crate::speech::asr_priority::Priority>,
    cancel: Option<&Arc<std::sync::atomic::AtomicBool>>,
) -> Result<Option<crate::speech::asr_priority::Background>, String> {
    match cancel {
        Some(cancel) => priority
            .meeting_chunk(|| crate::meetings::meeting_job::check(cancel))
            .map(Some),
        None => Ok(None),
    }
}

/// Builds the per-turn transcriber for meeting diarization from the loaded engine.
/// Each turn is transcribed on its own, without the streaming context of the live
/// session, so earlier speech cannot bias it. Names the app already knows (see
/// `known_names`) are Whisper's hint, and each turn's text spells them right.
pub fn meeting_turn_transcriber<'a>(
    active_engine: ASREngine,
    whisper_arc: &'a Arc<std::sync::Mutex<crate::speech::whisper::WhisperManager>>,
    gguf: Option<&'a Arc<std::sync::Mutex<crate::speech::gguf_asr::GgufAsrManager>>>,
) -> Option<crate::meetings::diarization::BoxedTurnTranscriber<'a>> {
    let known = crate::meetings::known_names::KnownNames::load();
    if !known.is_empty() {
        log::info!("[MEETING] Listening for {} known names", known.names.len());
    }
    let prompt = known.prompt();
    let mut inner = meeting_turn_transcriber_with(active_engine, whisper_arc, gguf, prompt);
    Some(Box::new(move |samples: &[f32], rate: u32| {
        inner(samples, rate).map(|text| known.correct(&text))
    }))
}

/// Transcribes the pieces a live transcript catches up on (meeting_live.rs):
/// like a meeting turn, at background priority so a dictation goes first, but
/// it stops when `keep_going` says the recording ended or paused, not when an
/// earlier meeting's processing job is cancelled.
pub fn live_catch_up_transcriber<'a>(
    active_engine: ASREngine,
    whisper_arc: &'a Arc<std::sync::Mutex<crate::speech::whisper::WhisperManager>>,
    gguf: Option<&'a Arc<std::sync::Mutex<crate::speech::gguf_asr::GgufAsrManager>>>,
    keep_going: impl Fn() -> bool + 'a,
) -> crate::meetings::diarization::BoxedTurnTranscriber<'a> {
    let known = crate::meetings::known_names::KnownNames::load();
    let prompt = known.prompt();
    let priority = crate::speech::lanes::priority_of(whisper_arc);
    Box::new(move |samples: &[f32], rate: u32| {
        let check = || {
            if keep_going() {
                Ok(())
            } else {
                Err("Live catch-up stopped".to_string())
            }
        };
        check()?;
        let audio = crate::audio::audio_preprocess::resample_mono_to_16k(samples, rate)?;
        let _turn = priority.meeting_chunk(check)?;
        let text = match active_engine {
            ASREngine::Whisper => whisper_arc
                .lock()
                .map_err(|e| e.to_string())?
                .transcribe_audio_data(&audio, prompt.as_deref())?,
            ASREngine::Granite | ASREngine::Cohere => gguf
                .ok_or("Meeting's ASR engine is unavailable")?
                .lock()
                .map_err(|e| e.to_string())?
                .transcribe_chunk(&audio, 16000, None)?,
        };
        Ok(known.correct(&crate::app::utils::clean_transcript(&text)))
    })
}

fn meeting_turn_transcriber_with<'a>(
    active_engine: ASREngine,
    whisper_arc: &'a Arc<std::sync::Mutex<crate::speech::whisper::WhisperManager>>,
    gguf: Option<&'a Arc<std::sync::Mutex<crate::speech::gguf_asr::GgufAsrManager>>>,
    prompt: Option<String>,
) -> crate::meetings::diarization::BoxedTurnTranscriber<'a> {
    let priority = crate::speech::lanes::priority_of(whisper_arc);
    Box::new(move |samples: &[f32], rate: u32| {
        let prompt = prompt.as_deref();
        crate::meetings::meeting_job::check_current()?;
        let audio = crate::audio::audio_preprocess::resample_mono_to_16k(samples, rate)?;
        if let Some(cancel) = crate::meetings::meeting_job::current_cancel() {
            let _turn = meeting_turn(&priority, Some(&cancel))?;
            let text = match active_engine {
                ASREngine::Whisper => {
                    whisper_arc
                        .lock()
                        .map_err(|e| e.to_string())?
                        .transcribe_audio_data_timed_cancellable(&audio, prompt, Some(cancel))?
                        .text
                }
                _ => gguf
                    .ok_or("Meeting's ASR engine is unavailable")?
                    .lock()
                    .map_err(|e| e.to_string())?
                    .transcribe_chunk_cancellable(&audio, 16000, &cancel)?,
            };
            crate::meetings::meeting_job::check_current()?;
            return Ok(crate::app::utils::clean_transcript(&text));
        }
        let _turn = priority.meeting_chunk(crate::meetings::meeting_job::check_current)?;
        let text = match active_engine {
            ASREngine::Whisper => whisper_arc
                .lock()
                .map_err(|e| e.to_string())?
                .transcribe_audio_data(&audio, prompt)?,
            ASREngine::Granite | ASREngine::Cohere => gguf
                .ok_or("Meeting's ASR engine is unavailable")?
                .lock()
                .map_err(|e| e.to_string())?
                .transcribe_chunk(&audio, 16000, None)?,
        };
        Ok(crate::app::utils::clean_transcript(&text))
    })
}

/// A stopped call recording and what to transcribe it with.
pub struct RecordedMeeting<'a> {
    pub in_person: bool,
    /// The number of people the user said were in the room. Already limited to
    /// in-person by `CapturePlan::resolve`.
    pub speakers: Option<usize>,
    pub recording_path: Option<&'a str>,
    /// The live preview's text, used when the final pass can't run.
    pub final_text: &'a str,
    /// None for a dual-channel recording with no detected meeting: it is saved
    /// under the "Direct Audio" label.
    pub meeting_info: Option<crate::meetings::meeting_detector::MeetingInfo>,
    pub active_engine: ASREngine,
    pub whisper_arc: &'a Arc<Mutex<crate::speech::whisper::WhisperManager>>,
    pub gguf: Option<&'a Arc<Mutex<crate::speech::gguf_asr::GgufAsrManager>>>,
    pub transcription_model: Option<&'a str>,
}

fn process_and_save_meeting(meeting: RecordedMeeting) -> Result<Option<i64>, String> {
    let meetings_dir = crate::meetings::commands::meetings::get_meetings_dir()?;
    let conn = crate::meetings::commands::meetings::open_connection()?;
    process_meeting_at(&meetings_dir, &conn, meeting)
}

/// What a processed recording was saved as.
pub struct SavedRecording {
    pub id: i64,
    /// The audio the meeting now owns.
    pub audio: std::path::PathBuf,
    pub duration_ms: i64,
}

// Until the database owns this copy, the original capture remains the one
// recovery file. Failed/cancelled processing must not orphan another full WAV.
struct UncommittedMeetingAudio(Option<std::path::PathBuf>);

impl Drop for UncommittedMeetingAudio {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Saves a recording that continues meeting `p` (both parts joined in
/// `joined`). If that meeting was deleted while this recording processed, the
/// recording is saved alone as a new meeting instead of being lost: a copy of
/// its own audio (`src`) in `audio_dir`, its own turns, and its own text
/// (`part_text`, the live text, unless per-turn text exists). `new_meeting`
/// gives that meeting's title, platform and start.
#[allow(clippy::too_many_arguments)]
pub fn save_continued_meeting(
    conn: &rusqlite::Connection,
    audio_dir: &Path,
    p: &crate::meetings::meeting_continuation::Pending,
    joined: &Path,
    joined_ms: i64,
    joined_text: &str,
    turns: &[crate::meetings::diarization::DiarizedTurn],
    src: &Path,
    part_text: &str,
    per_turn: bool,
    new_meeting: crate::meetings::commands::meetings::NewMeeting<'_>,
) -> Result<SavedRecording, String> {
    let error = match crate::meetings::commands::meetings::replace_meeting_content(
        conn,
        p.meeting_id,
        joined_ms,
        Some(&joined.to_string_lossy()),
        joined_text,
        turns,
    ) {
        Ok(()) => {
            return Ok(SavedRecording {
                id: p.meeting_id,
                audio: joined.to_path_buf(),
                duration_ms: joined_ms,
            })
        }
        Err(error) => error,
    };
    let exists: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM meetings WHERE id = ?1)",
            [p.meeting_id],
            |r| r.get(0),
        )
        .map_err(|e| format!("{error}; could not check the meeting: {e}"))?;
    if exists {
        return Err(error.to_string());
    }
    log::warn!(
        "[MEETING] Meeting #{} was deleted while its continuation processed; saving the new recording as its own meeting",
        p.meeting_id
    );
    let part_turns = crate::meetings::meeting_continuation::second_part_turns(turns, p.duration_ms);
    let part_turns_text = part_turns
        .iter()
        .map(|t| t.text.trim())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let transcript = if per_turn && !part_turns_text.is_empty() {
        part_turns_text
    } else {
        part_text.trim().to_string()
    };
    let audio = audio_dir.join(format!(
        "meeting_{}_{:032x}.wav",
        chrono::Utc::now().timestamp_millis(),
        rand::random::<u128>()
    ));
    std::fs::copy(src, &audio).map_err(|e| format!("Failed to preserve meeting audio to {}: {e}", audio.display()))?;
    let duration_ms = super::wav_duration(&audio)
        .map(|ms| ms as i64)
        .unwrap_or_else(|| part_turns.last().map(|t| t.end_ms as i64).unwrap_or(0));
    let audio_text = audio.to_string_lossy().into_owned();
    match crate::meetings::commands::meetings::insert_meeting(
        conn,
        &crate::meetings::commands::meetings::NewMeeting {
            duration_ms,
            audio_path: Some(&audio_text),
            transcript_raw: &transcript,
            turns: &part_turns,
            ..new_meeting
        },
    ) {
        Ok(id) => Ok(SavedRecording { id, audio, duration_ms }),
        Err(e) => {
            let _ = std::fs::remove_file(&audio);
            Err(e.to_string())
        }
    }
}

pub fn process_meeting_at(
    meetings_dir: &Path,
    conn: &rusqlite::Connection,
    meeting: RecordedMeeting,
) -> Result<Option<i64>, String> {
    let RecordedMeeting {
        in_person,
        speakers,
        recording_path: last_recording_path,
        final_text,
        meeting_info,
        active_engine,
        whisper_arc,
        gguf,
        transcription_model,
    } = meeting;
    crate::meetings::meeting_job::check_current()?;
    let src_path_str = last_recording_path.ok_or("Meeting recording path is missing")?;
    let src_path = Path::new(src_path_str);
    if !src_path.exists() {
        return Err(format!("Meeting recording is missing: {}", src_path.display()));
    }

    let meeting_timestamp = chrono::Utc::now().timestamp_millis();
    let dest_filename = format!("meeting_{}_{:032x}.wav", meeting_timestamp, rand::random::<u128>());
    let dest_path = meetings_dir.join("audio").join(dest_filename);
    let mut uncommitted_audio = UncommittedMeetingAudio(Some(dest_path.clone()));

    // Recording the same call again soon after stopping continues that meeting:
    // join the kept recording and this one, and re-process the whole call.
    let call_key = crate::meetings::meeting_continuation::call_key(meeting_info.as_ref());
    let src_ms = super::wav_duration_ms(src_path);
    // The capture was last written as the recording ended; the continuation
    // window is measured from there, not from when processing got to it.
    let recording_ended_at = crate::meetings::meeting_continuation::ended_at_of(src_path);
    let mut continued = None;
    if let Some(p) = call_key
        .as_deref()
        .and_then(|k| crate::meetings::meeting_continuation::take_match(k, src_ms, recording_ended_at))
    {
        match crate::meetings::meeting_continuation::join_wavs(&p.wav, src_path, &dest_path) {
            Ok(()) => {
                log::info!(
                    "[MEETING] Continuing meeting #{} ({} ms + {} ms)",
                    p.meeting_id,
                    p.duration_ms,
                    src_ms
                );
                continued = Some(p);
            }
            Err(e) => log::warn!(
                "[WARN] Could not continue meeting #{}: {e}; saving a new one",
                p.meeting_id
            ),
        }
    }
    if continued.is_none() {
        if let Err(e) = std::fs::copy(src_path, &dest_path) {
            return Err(format!(
                "Failed to preserve meeting audio to {}: {}",
                dest_path.display(),
                e
            ));
        }
    }

    let snippets_dir = meetings_dir.join("snippets");
    let mut turn_transcriber = meeting_turn_transcriber(active_engine, whisper_arc, gguf);
    let per_turn = turn_transcriber.is_some();
    let mut turns = crate::meetings::diarization::diarize_meeting_recording_with_hint(
        &dest_path,
        final_text,
        &snippets_dir,
        meeting_timestamp,
        turn_transcriber
            .as_mut()
            .map(|t| t.as_mut() as crate::meetings::diarization::TurnTranscriber<'_>),
        in_person,
        speakers,
    )
    .map_err(|e| {
        format!(
            "Meeting processing is incomplete ({e}); stereo recording retained at {}",
            src_path.display()
        )
    })?;
    // With per-turn transcription the turns are the complete record (the live
    // transcript can have gaps where its queue overflowed), so save their text.
    let turns_text = turns
        .iter()
        .map(|t| t.text.trim())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    // This recording's own live text, kept in case its continuation has to be
    // saved as a meeting of its own.
    let live_text = final_text;
    // A continued meeting: names from the first part carry over, and without
    // per-turn text the transcripts of both parts are joined.
    let joined_text;
    let final_text: &str = match &continued {
        Some(p) => {
            let earlier_turns = crate::meetings::commands::meetings::stored_turns(conn, p.meeting_id)
                .map_err(|e| format!("Could not read the earlier part of meeting {}: {e}", p.meeting_id))?;
            crate::meetings::meeting_continuation::carry_names(&mut turns, &earlier_turns, p.duration_ms);
            let old_text: String = conn
                .query_row(
                    "SELECT transcript_raw FROM meetings WHERE id = ?1",
                    [p.meeting_id],
                    |r| r.get(0),
                )
                .unwrap_or_default();
            joined_text = if per_turn && !turns_text.is_empty() {
                turns_text.clone()
            } else {
                format!("{} {}", old_text.trim(), final_text.trim()).trim().to_string()
            };
            &joined_text
        }
        None if per_turn && !turns_text.is_empty() => &turns_text,
        None => final_text,
    };
    let duration_ms = if let Ok(reader) = hound::WavReader::open(&dest_path) {
        let spec = reader.spec();
        let total_samples = reader.duration();
        ((total_samples as f64 / spec.sample_rate as f64) * 1000.0) as i64
    } else {
        turns.last().map(|t| t.end_ms as i64).unwrap_or(1000)
    };

    // The raw recording was last written as the call ended; the copy was made just now.
    let started_at = crate::meetings::commands::meetings::recording_started(src_path, duration_ms);
    let started: chrono::DateTime<chrono::Local> = started_at.into();
    let (title, platform, app_name, url) = if let Some(info) = meeting_info {
        let title = crate::meetings::meeting_summary::saved_meeting_title(
            &info.title,
            &info.platform,
            &info.app_name,
            &turns,
            started,
        );
        (title, info.platform, info.app_name, info.url)
    } else if in_person {
        (
            format!("In-person meeting on {}", started.format("%b %-d, %Y")),
            platform_name(true).to_string(),
            "Taurscribe".to_string(),
            String::new(),
        )
    } else {
        (
            format!("Meeting on {}", started.format("%b %-d, %Y")),
            platform_name(false).to_string(),
            "Taurscribe".to_string(),
            String::new(),
        )
    };

    if let Some(cancel) = crate::meetings::meeting_job::current_cancel() {
        crate::meetings::meeting_job::finish(&cancel)?;
    }
    let dest_text = dest_path.to_string_lossy().into_owned();
    let new_meeting = crate::meetings::commands::meetings::NewMeeting {
        title: &title,
        platform: &platform,
        app_name: &app_name,
        url: &url,
        duration_ms,
        audio_path: Some(&dest_text),
        transcript_raw: final_text,
        turns: &turns,
        started_at: Some(started_at),
        ..Default::default()
    };
    let saved = match &continued {
        Some(p) => save_continued_meeting(
            conn,
            &meetings_dir.join("audio"),
            p,
            &dest_path,
            duration_ms,
            final_text,
            &turns,
            src_path,
            live_text,
            per_turn,
            crate::meetings::commands::meetings::NewMeeting {
                started_at: Some(crate::meetings::commands::meetings::recording_started(
                    src_path,
                    src_ms as i64,
                )),
                ..new_meeting
            },
        ),
        None => crate::meetings::commands::meetings::insert_meeting(conn, &new_meeting)
            .map(|id| SavedRecording {
                id,
                audio: dest_path.clone(),
                duration_ms,
            })
            .map_err(|e| e.to_string()),
    };
    match saved {
        Ok(SavedRecording { id, audio, duration_ms }) => {
            // The joined file is the meeting's audio unless the continued
            // meeting was gone and this part was saved alone; then the guard
            // deletes the unused joined file.
            if audio == dest_path {
                uncommitted_audio.0 = None;
            }
            crate::library::recording_recovery::clear_recording_open(src_path);
            // The meeting is saved; a missing model name must not report it as
            // failed (or keep its capture as if it were unsaved).
            if let Err(e) = crate::meetings::commands::meetings::save_transcription_model(conn, id, transcription_model)
            {
                log::warn!("[WARN] Could not record meeting #{id}'s transcription model: {e}");
            }
            // Keep the full stereo recording for a while so recording this call
            // again continues this meeting (before the WAV is swapped for playback).
            if let Some(key) = call_key.as_deref() {
                crate::meetings::meeting_continuation::remember(
                    id,
                    key,
                    &audio,
                    duration_ms.max(0) as u64,
                    recording_ended_at,
                );
            }
            // The meeting points at the WAV until the compressed copy is fully
            // written and the path update succeeds.
            if let Err(e) = crate::meetings::commands::meetings::convert_meeting_audio(conn, id, &audio) {
                log::warn!("[WARN] Keeping raw meeting WAV for playback: {}", e);
            }
            log::info!(
                "[MEETING] Successfully persisted meeting #{}: '{}' (duration: {}ms, {} turns)",
                id,
                title,
                duration_ms,
                turns.len()
            );
            Ok(Some(id))
        }
        Err(e) => Err(format!(
            "Could not save meeting; recording retained at {}: {}",
            src_path.display(),
            e
        )),
    }
}
