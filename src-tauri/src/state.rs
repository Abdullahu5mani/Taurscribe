use crate::audio::RecordingHandle;
use crate::gguf_asr::{GgufAsrManager, GRANITE_MODELS, QWEN3_MODELS};
use crate::types::{ASREngine, HotkeyBinding};
use crate::vad::VADManager;
use crate::whisper::WhisperManager;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    Arc, Mutex, RwLock,
};

#[derive(Default)]
struct ModelActivity {
    active_operations: usize,
    exclusive: bool,
}

/// Keeps model weights resident while a recording or transcription uses them.
pub struct ModelOperationGuard {
    activity: Arc<Mutex<ModelActivity>>,
    exclusive: bool,
}

/// Serializes recording setup and teardown, including the final transcription.
pub struct RecordingTransitionGuard(Arc<AtomicBool>);

/// Owned by the blocking enrollment worker, even if its caller disconnects.
pub struct VoiceEnrollmentGuard {
    _transition: RecordingTransitionGuard,
    _models: ModelOperationGuard,
    active: Arc<AtomicBool>,
}

impl Drop for VoiceEnrollmentGuard {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
    }
}

impl Drop for RecordingTransitionGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// A dictation's final transcription, still running after its microphone has
/// been closed. The next recording may start meanwhile; anything that needs
/// the recorder fully idle (moving storage, deleting models, resetting) waits.
pub struct FinalPassGuard(Arc<AtomicUsize>);

impl Drop for FinalPassGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl RecordingTransitionGuard {
    /// Ends this stop's transition so another recording can start, while the
    /// stopped dictation's final pass carries on under the returned guard.
    pub fn into_final_pass(self, passes: &Arc<AtomicUsize>) -> FinalPassGuard {
        // Counted before the transition ends: never a moment with neither held.
        passes.fetch_add(1, Ordering::AcqRel);
        drop(self);
        FinalPassGuard(passes.clone())
    }
}

impl ModelOperationGuard {
    /// Loading needs exclusivity; inference can share residency with capture.
    pub fn into_shared(mut self) -> Self {
        if self.exclusive {
            let mut activity = self.activity.lock().unwrap_or_else(|e| e.into_inner());
            activity.exclusive = false;
            activity.active_operations += 1;
            self.exclusive = false;
        }
        self
    }
}

impl Drop for ModelOperationGuard {
    fn drop(&mut self) {
        if let Ok(mut activity) = self.activity.lock() {
            if self.exclusive {
                activity.exclusive = false;
            } else {
                activity.active_operations -= 1;
            }
        }
    }
}

/// The Global "Brain" of the application.
/// This struct holds all the data that needs to live as long as the app runs.
///
/// Every field is an `Arc<…>`, so `Clone` is derived and is free (just bumps
/// ref-counts). This lets `start_recording` (and similar async commands) pass
/// a single `state.clone()` into `spawn_blocking` instead of cloning every
/// field individually before the closure.
#[derive(Clone)]
pub struct AudioState {
    // macOS fix: Arc-wrapped so it can be cloned into spawn_blocking closures
    // in start_recording / stop_recording async commands.
    pub recording_handle: Arc<Mutex<Option<RecordingHandle>>>,
    pub(crate) recording_file_priority: Arc<Mutex<Option<crate::asr_priority::Foreground>>>,
    recording_transition: Arc<AtomicBool>,
    /// Dictation final passes running after their capture stopped.
    pub(crate) final_passes: Arc<AtomicUsize>,
    pub voice_enrollment_active: Arc<AtomicBool>,

    // The Whisper AI engine. Wrapped in Arc<Mutex<>> so it can be shared and used by multiple threads.
    pub whisper: Arc<Mutex<WhisperManager>>,

    // Granite Speech 5 (GGUF through transcribe.cpp). Also shared across threads.
    pub granite: Arc<Mutex<GgufAsrManager>>,

    // Status snapshots published by the engine managers on load/unload. Status
    // commands read these instead of the engine locks, which a transcription
    // holds for seconds (sync commands run on the macOS UI thread).
    pub whisper_status: Arc<Mutex<crate::whisper::WhisperStatus>>,
    pub granite_status: Arc<Mutex<crate::gguf_asr::GgufStatus>>,
    pub qwen3_status: Arc<Mutex<crate::gguf_asr::GgufStatus>>,
    pub parakeet_status: Arc<Mutex<crate::gguf_asr::GgufStatus>>,

    // The Voice Activity Detector. Also shared.
    pub vad: Arc<Mutex<VADManager>>,

    // macOS fix: Arc-wrapped so async commands can clone it into spawn_blocking.
    pub last_recording_path: Arc<Mutex<Option<String>>>,

    // macOS fix: Arc-wrapped for async command access.
    pub active_engine: Arc<Mutex<ASREngine>>,

    // Accumulates the live transcript during a recording session
    pub session_transcript: Arc<Mutex<String>>,
    pub session_vocabulary: Arc<Mutex<Vec<String>>>,

    // The Gemma LLM engine (optional, loaded on demand)
    pub llm: Arc<Mutex<Option<crate::llm::LLMEngine>>>,

    // The user-configured global hotkey binding (keyboard combo or mouse button).
    // Shared with the hotkey listener thread so changes take effect immediately.
    // RwLock: the listener reads on every key event; writes are rare (user reconfigures hotkey).
    pub hotkey_config: Arc<RwLock<HotkeyBinding>>,

    // macOS fix: Arc-wrapped for async command access.
    pub selected_input_device: Arc<Mutex<Option<String>>>,

    // What happens when the user clicks the window close button.
    // "tray"  → hide to system tray (default)
    // "quit"  → exit the process
    pub close_behavior: Arc<Mutex<crate::types::CloseBehavior>>,

    // Qwen3-ASR (GGUF through transcribe.cpp), loaded on demand.
    pub qwen3: Arc<Mutex<GgufAsrManager>>,
    // Parakeet TDT (GGUF through transcribe.cpp), loaded on demand.
    pub parakeet: Arc<Mutex<GgufAsrManager>>,

    // When true the global hotkey listener ignores all key events.
    // Used to prevent accidental recording while the user is re-binding
    // the hotkey inside the Settings modal.
    pub hotkey_suppressed: Arc<AtomicBool>,

    // Tracks whether the current recording stream is temporarily paused.
    pub recording_paused: Arc<AtomicBool>,

    // True when an ASR model is fully loaded and ready.
    // Used by the tray menu to show "Load Model" vs "Unload Model".
    pub model_loaded: Arc<AtomicBool>,

    // True while an ASR engine is actively loading (blocks unload attempts).
    pub engine_loading: Arc<AtomicBool>,
    model_activity: Arc<Mutex<ModelActivity>>,

    // Inactivity timeout in seconds before loaded ASR models are automatically unloaded.
    // 0 = never / disabled
    // 1 = immediate (unload after every transcription)
    // >1 = seconds of inactivity (e.g. 300 = 5m, 1800 = 30m)
    pub auto_unload_seconds: Arc<AtomicU64>,

    // UNIX epoch seconds of the last user transcription or model load activity.
    pub last_activity_timestamp: Arc<AtomicU64>,

    // Meeting Detection manager
    pub meeting_detector: Arc<crate::meeting_detector::MeetingDetectorManager>,

    // Active audio recording mode: "mic" or "dual_channel"
    pub audio_source_mode: Arc<Mutex<crate::types::CallAudioSource>>,

    // Auto-record calls when a meeting is detected
    pub auto_record_meetings: Arc<AtomicBool>,

    // Tracks if the most recent recording was in dual-channel mode
    pub last_recording_is_dual_channel: Arc<AtomicBool>,
    // Tracks if the most recent recording was an in-person meeting (one mic)
    pub last_recording_is_in_person: Arc<AtomicBool>,

    // The meeting detected when the current recording started. Stopping saves
    // the recording under this meeting even if the call has ended (or another
    // call is detected) by the time the user presses Stop.
    pub recording_meeting: Arc<Mutex<Option<crate::meeting_detector::MeetingInfo>>>,
}

impl AudioState {
    pub fn begin_voice_enrollment(&self) -> Result<VoiceEnrollmentGuard, String> {
        let transition = self.begin_recording_transition()?;
        let models = self.begin_exclusive_model_operation()?;
        self.voice_enrollment_active.store(true, Ordering::Release);
        Ok(VoiceEnrollmentGuard {
            _transition: transition,
            _models: models,
            active: self.voice_enrollment_active.clone(),
        })
    }

    /// For work that needs the recorder idle: no recording starting or
    /// stopping, and no stopped dictation still being transcribed.
    pub fn begin_recording_transition(&self) -> Result<RecordingTransitionGuard, String> {
        if self.final_passes.load(Ordering::Acquire) > 0 {
            return Err("A recording is starting or finishing; try again in a moment".to_string());
        }
        let guard = self.begin_recording_session_transition()?;
        // A stop may have handed over to a final pass between the two checks.
        if self.final_passes.load(Ordering::Acquire) > 0 {
            return Err("A recording is starting or finishing; try again in a moment".to_string());
        }
        Ok(guard)
    }

    /// For starting and stopping a recording: these only exclude each other,
    /// so a new dictation can start while the last one is still transcribed.
    pub fn begin_recording_session_transition(&self) -> Result<RecordingTransitionGuard, String> {
        self.recording_transition
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| "A recording is starting or finishing; try again in a moment".to_string())?;
        Ok(RecordingTransitionGuard(self.recording_transition.clone()))
    }

    pub fn recording_session_transition_active(&self) -> bool {
        self.recording_transition.load(Ordering::Acquire)
    }

    /// True while a recording is starting or stopping (including its final pass).
    pub fn recording_transition_active(&self) -> bool {
        self.recording_transition.load(Ordering::Acquire) || self.final_pass_active()
    }

    /// True while stopped recordings are still being transcribed.
    pub fn final_pass_active(&self) -> bool {
        self.final_passes.load(Ordering::Acquire) > 0
    }

    pub fn begin_model_operation(&self) -> Result<ModelOperationGuard, String> {
        let mut activity = self.model_activity.lock().map_err(|e| e.to_string())?;
        if activity.exclusive {
            return Err("A model switch is in progress".into());
        }
        activity.active_operations += 1;
        Ok(ModelOperationGuard {
            activity: self.model_activity.clone(),
            exclusive: false,
        })
    }

    pub fn begin_exclusive_model_operation(&self) -> Result<ModelOperationGuard, String> {
        let mut activity = self.model_activity.lock().map_err(|e| e.to_string())?;
        if activity.exclusive
            || activity.active_operations > 0
            || self.recording_handle.lock().map_err(|e| e.to_string())?.is_some()
        {
            return Err("An audio or model operation is in progress".into());
        }
        activity.exclusive = true;
        Ok(ModelOperationGuard {
            activity: self.model_activity.clone(),
            exclusive: true,
        })
    }

    pub fn new(whisper: WhisperManager, granite: GgufAsrManager, vad: VADManager, qwen3: GgufAsrManager) -> Self {
        let parakeet = GgufAsrManager::parakeet();
        Self {
            recording_handle: Arc::new(Mutex::new(None)),
            recording_file_priority: Arc::new(Mutex::new(None)),
            recording_transition: Arc::new(AtomicBool::new(false)),
            final_passes: Arc::new(AtomicUsize::new(0)),
            voice_enrollment_active: Arc::new(AtomicBool::new(false)),
            whisper_status: whisper.status_handle(),
            granite_status: granite.status_handle(),
            qwen3_status: qwen3.status_handle(),
            parakeet_status: parakeet.status_handle(),
            whisper: Arc::new(Mutex::new(whisper)),
            granite: Arc::new(Mutex::new(granite)),
            vad: Arc::new(Mutex::new(vad)),
            last_recording_path: Arc::new(Mutex::new(None)),
            active_engine: Arc::new(Mutex::new(ASREngine::Whisper)),
            session_vocabulary: Arc::new(Mutex::new(Vec::new())),
            session_transcript: Arc::new(Mutex::new(String::new())),
            llm: Arc::new(Mutex::new(None)),
            hotkey_config: Arc::new(RwLock::new(HotkeyBinding::default())),
            selected_input_device: Arc::new(Mutex::new(None)),
            close_behavior: Arc::new(Mutex::new(crate::types::CloseBehavior::Tray)),
            qwen3: Arc::new(Mutex::new(qwen3)),
            parakeet: Arc::new(Mutex::new(parakeet)),
            hotkey_suppressed: Arc::new(AtomicBool::new(false)),
            recording_paused: Arc::new(AtomicBool::new(false)),
            model_loaded: Arc::new(AtomicBool::new(false)),
            engine_loading: Arc::new(AtomicBool::new(false)),
            model_activity: Arc::new(Mutex::new(ModelActivity::default())),
            auto_unload_seconds: Arc::new(AtomicU64::new(1800)),
            last_activity_timestamp: Arc::new(AtomicU64::new(0)),
            meeting_detector: Arc::new(crate::meeting_detector::MeetingDetectorManager::new()),
            audio_source_mode: Arc::new(Mutex::new(crate::types::CallAudioSource::Mic)),
            auto_record_meetings: Arc::new(AtomicBool::new(false)),
            last_recording_is_dual_channel: Arc::new(AtomicBool::new(false)),
            last_recording_is_in_person: Arc::new(AtomicBool::new(false)),
            recording_meeting: Arc::new(Mutex::new(None)),
        }
    }

    /// Record activity timestamp (called whenever audio is transcribed or a model is loaded)
    pub fn touch_activity(&self) {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.last_activity_timestamp
            .store(now, std::sync::atomic::Ordering::Relaxed);
    }

    /// True when at least one ASR bundle exists on disk for the currently selected engine.
    /// Used by the tray menu to distinguish "Load Model" from "No model found".
    pub fn active_engine_has_downloaded_model(&self) -> bool {
        let engine = match self.active_engine.lock() {
            Ok(g) => *g,
            Err(_) => ASREngine::Whisper,
        };
        match engine {
            ASREngine::Whisper => crate::whisper::WhisperManager::list_available_models()
                .map(|v| !v.is_empty())
                .unwrap_or(false),
            ASREngine::Granite => crate::gguf_asr::list_available(GRANITE_MODELS)
                .map(|v| !v.is_empty())
                .unwrap_or(false),
            ASREngine::Qwen3 => crate::gguf_asr::list_available(QWEN3_MODELS)
                .map(|v| !v.is_empty())
                .unwrap_or(false),
            ASREngine::Parakeet => crate::gguf_asr::list_available(crate::gguf_asr::PARAKEET_MODELS)
                .map(|v| !v.is_empty())
                .unwrap_or(false),
        }
    }

    /// The GGUF manager behind `engine` (Granite, Qwen3 or Parakeet); None for Whisper.
    pub fn gguf_manager(&self, engine: ASREngine) -> Option<Arc<Mutex<GgufAsrManager>>> {
        match engine {
            ASREngine::Granite => Some(self.granite.clone()),
            ASREngine::Qwen3 => Some(self.qwen3.clone()),
            ASREngine::Parakeet => Some(self.parakeet.clone()),
            ASREngine::Whisper => None,
        }
    }

    /// Whisper status without touching the engine lock.
    pub fn whisper_snapshot(&self) -> crate::whisper::WhisperStatus {
        self.whisper_status.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Granite / Qwen3 status without touching the engine lock (None for Whisper).
    pub fn gguf_snapshot(&self, engine: ASREngine) -> Option<crate::gguf_asr::GgufStatus> {
        let handle = match engine {
            ASREngine::Granite => &self.granite_status,
            ASREngine::Qwen3 => &self.qwen3_status,
            ASREngine::Parakeet => &self.parakeet_status,
            ASREngine::Whisper => return None,
        };
        Some(handle.lock().unwrap_or_else(|e| e.into_inner()).clone())
    }

    /// True when any ASR engine has a model loaded (from the snapshots).
    pub fn any_asr_loaded(&self) -> bool {
        self.whisper_snapshot().model.is_some()
            || [ASREngine::Granite, ASREngine::Qwen3, ASREngine::Parakeet]
                .into_iter()
                .any(|e| self.gguf_snapshot(e).is_some_and(|s| s.loaded))
    }

    /// Drops weights for every ASR engine that still has a model in memory.
    /// Used by unload UI / tray so we never rely on `active_engine` alone (it can desync).
    pub fn unload_all_loaded_asr(&self) -> Result<Vec<&'static str>, String> {
        // Keep this gate locked through the entire unload. New operations cannot
        // start between the idle check and dropping the weights.
        let activity = self.model_activity.lock().map_err(|e| e.to_string())?;
        if activity.active_operations > 0
            || activity.exclusive
            || self.recording_session_transition_active()
            || self.recording_handle.lock().map_err(|e| e.to_string())?.is_some()
            || self.engine_loading.load(std::sync::atomic::Ordering::Acquire)
        {
            return Err("An audio or model operation is in progress".into());
        }
        self.unload_asr_managers()
    }

    /// Non-blocking availability for manual unload controls. The unload itself
    /// rechecks the operation gate, so an out-of-date UI cannot interrupt work.
    pub fn manual_model_unload_available(&self) -> bool {
        let Ok(activity) = self.model_activity.try_lock() else {
            return false;
        };
        activity.active_operations == 0
            && !activity.exclusive
            && !self.recording_transition_active()
            && !self.voice_enrollment_active.load(Ordering::Acquire)
            && !self.engine_loading.load(Ordering::Acquire)
            && self.recording_handle.try_lock().is_ok_and(|handle| handle.is_none())
    }

    /// Unloads every ASR model for a caller that already holds the exclusive
    /// model gate (a models-folder move), which keeps loads out until it drops.
    pub fn unload_all_loaded_asr_exclusive(&self, gate: &ModelOperationGuard) -> Result<Vec<&'static str>, String> {
        if !gate.exclusive {
            return Err("Unloading needs the exclusive model gate".into());
        }
        self.unload_asr_managers()
    }

    fn unload_asr_managers(&self) -> Result<Vec<&'static str>, String> {
        crate::memory::with_platform_pool(crate::speaker_embedding::release_speaker_session_if_idle);
        let mut unloaded = Vec::new();

        {
            let mut w = self.whisper.lock().map_err(|e| e.to_string())?;
            if w.get_current_model().is_some() {
                w.unload();
                unloaded.push("whisper");
            }
        }
        {
            let mut g = self.granite.lock().map_err(|e| e.to_string())?;
            if g.get_status().loaded {
                g.unload();
                unloaded.push("granite");
            }
        }
        {
            let mut q = self.qwen3.lock().map_err(|e| e.to_string())?;
            if q.get_status().loaded {
                q.unload();
                unloaded.push("qwen3");
            }
        }
        {
            let mut p = self.parakeet.lock().map_err(|e| e.to_string())?;
            if p.get_status().loaded {
                p.unload();
                unloaded.push("parakeet");
            }
        }

        if !unloaded.is_empty() {
            crate::memory::request_idle_reclaim();
        }
        Ok(unloaded)
    }
}

#[cfg(test)]
mod model_activity_tests {
    use super::*;

    #[test]
    fn loaded_background_models_share_residency_with_capture_but_still_block_unload() {
        let state = AudioState::new(
            WhisperManager::new(),
            GgufAsrManager::granite(),
            VADManager::new().unwrap(),
            GgufAsrManager::qwen3(),
        );
        let loading = state.begin_exclusive_model_operation().unwrap();
        assert!(state.begin_model_operation().is_err());
        let inference = loading.into_shared();
        let capture = state.begin_model_operation().unwrap();
        assert!(state.begin_exclusive_model_operation().is_err());
        assert!(state.unload_all_loaded_asr().is_err());
        drop(inference);
        assert!(state.begin_exclusive_model_operation().is_err());
        drop(capture);
        assert!(state.begin_exclusive_model_operation().is_ok());
    }
    #[test]
    fn enrollment_reserves_capture_and_models_until_the_worker_finishes() {
        let state = AudioState::new(
            WhisperManager::new(),
            GgufAsrManager::granite(),
            VADManager::new().unwrap(),
            GgufAsrManager::qwen3(),
        );
        let guard = state.begin_voice_enrollment().unwrap();
        let (release, wait) = std::sync::mpsc::channel();
        let (done, finished) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _guard = guard;
            wait.recv().unwrap();
            drop(_guard);
            done.send(()).unwrap();
        });
        drop(worker); // Caller going away must not release the worker's guards.
        assert!(state.voice_enrollment_active.load(Ordering::Acquire));
        assert!(state.begin_voice_enrollment().is_err());
        assert!(state.begin_recording_transition().is_err());
        assert!(state.begin_model_operation().is_err());
        assert!(state.begin_exclusive_model_operation().is_err());
        release.send(()).unwrap();
        finished.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        assert!(!state.voice_enrollment_active.load(Ordering::Acquire));
        assert!(state.begin_recording_transition().is_ok());
        assert!(state.begin_exclusive_model_operation().is_ok());
    }

    #[test]
    fn denied_enrollment_releases_its_capture_reservation() {
        let state = AudioState::new(
            WhisperManager::new(),
            GgufAsrManager::granite(),
            VADManager::new().unwrap(),
            GgufAsrManager::qwen3(),
        );
        let busy = state.begin_model_operation().unwrap();
        assert!(state.begin_voice_enrollment().is_err());
        assert!(!state.recording_transition_active());
        assert!(!state.voice_enrollment_active.load(Ordering::Acquire));
        drop(busy);
        assert!(state.begin_voice_enrollment().is_ok());
    }

    #[test]
    fn detached_blocking_worker_keeps_models_excluded_until_it_finishes() {
        let state = AudioState::new(
            WhisperManager::new(),
            GgufAsrManager::granite(),
            VADManager::new().unwrap(),
            GgufAsrManager::qwen3(),
        );
        let operation = state.begin_model_operation().unwrap();
        let (release, wait) = std::sync::mpsc::channel();
        let (done, finished) = std::sync::mpsc::channel();
        let task = tauri::async_runtime::spawn_blocking(move || {
            let operation = operation;
            wait.recv().unwrap();
            drop(operation);
            done.send(()).unwrap();
        });
        drop(task); // cancelling the command future does not cancel native work
        assert!(state.begin_exclusive_model_operation().is_err());
        release.send(()).unwrap();
        finished.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert!(state.begin_exclusive_model_operation().is_ok());
    }

    #[test]
    fn unload_waits_until_active_transcription_finishes() {
        let state = AudioState::new(
            WhisperManager::new(),
            GgufAsrManager::granite(),
            VADManager::new().unwrap(),
            GgufAsrManager::qwen3(),
        );
        let operation = state.begin_model_operation().unwrap();
        assert!(state.unload_all_loaded_asr().is_err());
        assert!(state.begin_exclusive_model_operation().is_err());
        drop(operation);
        let switch = state.begin_exclusive_model_operation().unwrap();
        assert!(state.begin_model_operation().is_err());
        drop(switch);
        assert!(state.unload_all_loaded_asr().is_ok());
    }

    #[test]
    fn manual_unload_is_only_available_when_all_audio_work_is_idle() {
        let state = AudioState::new(
            WhisperManager::new(),
            GgufAsrManager::granite(),
            VADManager::new().unwrap(),
            GgufAsrManager::qwen3(),
        );
        assert!(state.manual_model_unload_available());
        let transcription = state.begin_model_operation().unwrap();
        assert!(!state.manual_model_unload_available());
        assert!(state.unload_all_loaded_asr().is_err());
        drop(transcription);
        let transition = state.begin_recording_session_transition().unwrap();
        assert!(!state.manual_model_unload_available());
        assert!(state.unload_all_loaded_asr().is_err());
        drop(transition);
        state.final_passes.fetch_add(1, Ordering::Release);
        assert!(!state.manual_model_unload_available());
        state.final_passes.fetch_sub(1, Ordering::Release);
        let enrollment = state.begin_voice_enrollment().unwrap();
        assert!(!state.manual_model_unload_available());
        drop(enrollment);
        state.engine_loading.store(true, Ordering::Release);
        assert!(!state.manual_model_unload_available());
        state.engine_loading.store(false, Ordering::Release);
        assert!(state.manual_model_unload_available());
    }

    #[test]
    fn a_models_move_keeps_loads_out_until_it_finishes() {
        let state = AudioState::new(
            WhisperManager::new(),
            GgufAsrManager::granite(),
            VADManager::new().unwrap(),
            GgufAsrManager::qwen3(),
        );
        let moving = state.begin_exclusive_model_operation().unwrap();
        assert!(state.unload_all_loaded_asr_exclusive(&moving).is_ok());
        // A model load (exclusive) and a transcription both wait for the move.
        assert!(state.begin_exclusive_model_operation().is_err());
        assert!(state.begin_model_operation().is_err());
        let shared = {
            drop(moving);
            state.begin_model_operation().unwrap()
        };
        assert!(state.unload_all_loaded_asr_exclusive(&shared).is_err());
    }

    #[test]
    fn recording_transitions_cannot_overlap() {
        let state = AudioState::new(
            WhisperManager::new(),
            GgufAsrManager::granite(),
            VADManager::new().unwrap(),
            GgufAsrManager::qwen3(),
        );
        let first = state.begin_recording_transition().unwrap();
        assert!(state.begin_recording_transition().is_err());
        assert!(state.clone().begin_recording_transition().is_err());
        drop(first);
        assert!(state.begin_recording_transition().is_ok());
    }

    #[test]
    fn a_dictation_final_pass_lets_the_next_recording_start_but_not_idle_work() {
        let state = AudioState::new(
            WhisperManager::new(),
            GgufAsrManager::granite(),
            VADManager::new().unwrap(),
            GgufAsrManager::qwen3(),
        );
        let stop = state.begin_recording_session_transition().unwrap();
        let final_pass = stop.into_final_pass(&state.final_passes);
        // The next dictation can start and stop meanwhile…
        let next = state.begin_recording_session_transition().unwrap();
        drop(next);
        // …but storage moves, model deletes and resets still wait.
        assert!(state.recording_transition_active());
        assert!(state.begin_recording_transition().is_err());
        drop(final_pass);
        assert!(!state.recording_transition_active());
        assert!(state.begin_recording_transition().is_ok());
    }

    #[test]
    fn vm_recording_transition_is_exclusive_across_threads() {
        let state = AudioState::new(
            WhisperManager::new(),
            GgufAsrManager::granite(),
            VADManager::new().unwrap(),
            GgufAsrManager::qwen3(),
        );
        let held = state.begin_recording_transition().unwrap();
        let other = state.clone();
        let denied = std::thread::spawn(move || other.begin_recording_transition().is_err());
        assert!(denied.join().unwrap());
        drop(held);
        let other = state.clone();
        let allowed = std::thread::spawn(move || other.begin_recording_transition().is_ok());
        assert!(allowed.join().unwrap());
        assert!(state.begin_recording_transition().is_ok());
    }
}
