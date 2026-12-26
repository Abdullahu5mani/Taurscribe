use crate::app::lock::Recover as _;
use crate::app::types::{ASREngine, HotkeyBinding};
use crate::audio::mic_stream::RecordingHandle;
use crate::speech::gguf_asr::{GgufAsrManager, COHERE_MODELS, GRANITE_MODELS};
use crate::speech::vad::VADManager;
use crate::speech::whisper::WhisperManager;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    Arc, Mutex, RwLock,
};

#[derive(Default)]
struct ModelActivity {
    active_operations: usize,
    exclusive: bool,
    /// The model the exclusive holder is loading (`init_*` / `switch_model`).
    load: Option<InFlightLoad>,
}

/// A load holding the exclusive gate. A dictation that wants this same model
/// may share the gate (`join_model_load`) once the loader holds the engine's
/// lock: its live transcriber then queues behind the load on that lock.
struct InFlightLoad {
    engine: ASREngine,
    /// None until the loader resolves which model a load without an id picks.
    model_id: Option<String>,
    holds_engine: bool,
    joined: bool,
}

/// Keeps model weights resident while a recording or transcription uses them.
pub struct ModelOperationGuard {
    activity: Arc<Mutex<ModelActivity>>,
    exclusive: bool,
    released: bool,
}

/// The loader's handle on its announced load (see `ModelOperationGuard::announce_load`).
#[derive(Clone)]
pub struct ModelLoadProgress(Arc<Mutex<ModelActivity>>);

impl ModelLoadProgress {
    /// Called with the target engine's lock held, and kept held until the
    /// model is in memory: from now on a dictation for this model may join.
    pub fn holds_engine(&self, model_id: &str) {
        if let Some(load) = self.0.lock_or_recover().load.as_mut() {
            load.model_id = Some(model_id.to_string());
            load.holds_engine = true;
        }
    }
}

/// How a dictation got its model operation while a model may be loading.
pub enum ModelLoadJoin {
    /// Shares the in-flight load of the model it wants: don't load it again.
    Joined(ModelOperationGuard),
    /// No load was in flight by then: an ordinary shared operation.
    Idle(ModelOperationGuard),
}

/// Whether a dictation for `engine`/`model_id` may share `load`: Some(true)
/// now, Some(false) once the loader holds the engine (it is about to), None never.
fn load_admits(load: &InFlightLoad, engine: ASREngine, model_id: &str) -> Option<bool> {
    if load.engine != engine {
        return None;
    }
    match load.model_id.as_deref() {
        Some(id) if id != model_id => None,
        Some(_) => Some(load.holds_engine),
        // The model isn't resolved yet; it is once the loader holds the engine.
        None => (!load.holds_engine).then_some(false),
    }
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
    fn shared(activity: &Arc<Mutex<ModelActivity>>) -> Self {
        Self {
            activity: activity.clone(),
            exclusive: false,
            released: false,
        }
    }

    /// Loading needs exclusivity; inference can share residency with capture.
    pub fn into_shared(mut self) -> Self {
        if self.exclusive {
            let mut activity = self.activity.lock_or_recover();
            activity.exclusive = false;
            activity.load = None;
            activity.active_operations += 1;
            self.exclusive = false;
        }
        self
    }

    /// Says which model this exclusive operation is loading, so a dictation
    /// for that model can start meanwhile (`AudioState::join_model_load`).
    pub fn announce_load(&self, engine: ASREngine, model_id: Option<&str>) -> Option<ModelLoadProgress> {
        if !self.exclusive {
            return None;
        }
        self.activity.lock_or_recover().load = Some(InFlightLoad {
            engine,
            model_id: model_id.map(str::to_string),
            holds_engine: false,
            joined: false,
        });
        Some(ModelLoadProgress(self.activity.clone()))
    }

    /// Ends the load: the gate opens and the announcement goes in one step,
    /// so a dictation either joined the load or starts as an ordinary one.
    /// True when a dictation joined (it waits to hear how the load went).
    pub fn finish_load(mut self) -> bool {
        let mut activity = self.activity.lock_or_recover();
        let joined = activity.load.take().is_some_and(|load| load.joined);
        if self.exclusive {
            activity.exclusive = false;
        } else {
            activity.active_operations = activity.active_operations.saturating_sub(1);
        }
        drop(activity);
        self.released = true;
        joined
    }
}

impl Drop for ModelOperationGuard {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        let mut activity = self.activity.lock_or_recover();
        if self.exclusive {
            activity.exclusive = false;
            activity.load = None;
        } else {
            activity.active_operations = activity.active_operations.saturating_sub(1);
        }
    }
}

/// Clears `AudioState::engine_loading` whenever a loader exits, errors, or unwinds.
pub(crate) struct EngineLoadingGuard {
    flag: Arc<AtomicBool>,
}

impl EngineLoadingGuard {
    pub(crate) fn acquire(state: &AudioState) -> Result<Self, String> {
        if state
            .engine_loading
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return Err("A model is already loading — please wait".into());
        }
        Ok(Self {
            flag: state.engine_loading.clone(),
        })
    }
}

impl Drop for EngineLoadingGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
    }
}

/// Bumped whenever the models folder may have changed; cached answers from
/// an older generation are ignored.
static DOWNLOADED_GENERATION: AtomicU64 = AtomicU64::new(1);
/// Per engine (Whisper, Granite, Cohere): `generation << 1 | has_model`, 0 = unknown.
static DOWNLOADED_CACHE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Forget the cached "a model is downloaded" answers: after a download, a
/// delete, a models-folder change or move.
pub fn invalidate_downloaded_models() {
    DOWNLOADED_GENERATION.fetch_add(1, Ordering::AcqRel);
}

fn downloaded_model_cached(engine: ASREngine, scan: impl FnOnce() -> bool) -> bool {
    let slot = &DOWNLOADED_CACHE[match engine {
        ASREngine::Whisper => 0,
        ASREngine::Granite => 1,
        ASREngine::Cohere => 2,
    }];
    // Read before scanning: an invalidation during the scan leaves its
    // result stale, stored under the old generation.
    let generation = DOWNLOADED_GENERATION.load(Ordering::Acquire);
    let cached = slot.load(Ordering::Acquire);
    if cached >> 1 == generation {
        return cached & 1 == 1;
    }
    let found = scan();
    slot.store(generation << 1 | found as u64, Ordering::Release);
    found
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
    pub(crate) recording_file_priority: Arc<Mutex<Option<crate::speech::asr_priority::Foreground>>>,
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
    pub whisper_status: Arc<Mutex<crate::speech::whisper::WhisperStatus>>,
    pub granite_status: Arc<Mutex<crate::speech::gguf_asr::GgufStatus>>,
    pub cohere_status: Arc<Mutex<crate::speech::gguf_asr::GgufStatus>>,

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
    pub llm: Arc<Mutex<Option<crate::dictation::llm::LLMEngine>>>,

    // The user-configured global hotkey binding (keyboard combo or mouse button).
    // Shared with the hotkey listener thread so changes take effect immediately.
    // RwLock: the listener reads on every key event; writes are rare (user reconfigures hotkey).
    pub hotkey_config: Arc<RwLock<HotkeyBinding>>,

    // macOS fix: Arc-wrapped for async command access.
    pub selected_input_device: Arc<Mutex<Option<String>>>,

    // What happens when the user clicks the window close button.
    // "tray"  → hide to system tray (default)
    // "quit"  → exit the process
    pub close_behavior: Arc<Mutex<crate::app::types::CloseBehavior>>,

    // Cohere Transcribe 2 (GGUF through transcribe.cpp), loaded on demand.
    pub cohere: Arc<Mutex<GgufAsrManager>>,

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
    pub meeting_detector: Arc<crate::meetings::meeting_detector::MeetingDetectorManager>,

    // Active audio recording mode: "mic" or "dual_channel"
    pub audio_source_mode: Arc<Mutex<crate::app::types::CallAudioSource>>,

    // Auto-record calls when a meeting is detected
    pub auto_record_meetings: Arc<AtomicBool>,

    // Tracks if the most recent recording was in dual-channel mode
    pub last_recording_is_dual_channel: Arc<AtomicBool>,
    // Tracks if the most recent recording was an in-person meeting (one mic)
    pub last_recording_is_in_person: Arc<AtomicBool>,

    // The meeting detected when the current recording started. Stopping saves
    // the recording under this meeting even if the call has ended (or another
    // call is detected) by the time the user presses Stop.
    pub recording_meeting: Arc<Mutex<Option<crate::meetings::meeting_detector::MeetingInfo>>>,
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
        let mut activity = self.model_activity.lock_or_recover();
        if activity.exclusive {
            return Err("A model switch is in progress".into());
        }
        activity.active_operations += 1;
        Ok(ModelOperationGuard::shared(&self.model_activity))
    }

    /// For stopping or cancelling a recording. During a load only a dictation
    /// that joined it can be recording (`join_model_load`), and it must be
    /// stoppable before the model is ready; the final pass waits on the lock.
    pub fn begin_recording_end_operation(&self) -> Result<ModelOperationGuard, String> {
        let mut activity = self.model_activity.lock_or_recover();
        if activity.exclusive && !activity.load.as_ref().is_some_and(|load| load.joined) {
            return Err("A model switch is in progress".into());
        }
        activity.active_operations += 1;
        Ok(ModelOperationGuard::shared(&self.model_activity))
    }

    /// For a recording that found the model gate held: shares an in-flight
    /// load of the same engine and model instead of failing. A load that has
    /// not taken its engine's lock yet is waited for (up to `wait`), so the
    /// live transcriber can never reach the engine before the loader does.
    /// Any other exclusive operation, or a load of another model, is refused.
    pub fn join_model_load(
        &self,
        engine: ASREngine,
        model_id: &str,
        wait: std::time::Duration,
    ) -> Result<ModelLoadJoin, String> {
        let deadline = std::time::Instant::now() + wait;
        loop {
            {
                let mut activity = self.model_activity.lock_or_recover();
                if !activity.exclusive {
                    activity.active_operations += 1;
                    return Ok(ModelLoadJoin::Idle(ModelOperationGuard::shared(&self.model_activity)));
                }
                let Some(load) = activity.load.as_mut() else {
                    return Err("A model switch is in progress".into());
                };
                match load_admits(load, engine, model_id) {
                    Some(true) => {
                        load.joined = true;
                        activity.active_operations += 1;
                        return Ok(ModelLoadJoin::Joined(ModelOperationGuard::shared(&self.model_activity)));
                    }
                    Some(false) => {}
                    None => {
                        let loading = match load.model_id.as_deref() {
                            Some(id) => format!("{} ({id})", load.engine.label()),
                            None => load.engine.label().to_string(),
                        };
                        return Err(format!(
                            "{loading} is still loading. Wait for it to finish before recording with {} ({model_id}).",
                            engine.label()
                        ));
                    }
                }
            }
            if std::time::Instant::now() >= deadline {
                return Err("The speech model is still getting ready to load; try again in a moment".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    pub fn begin_exclusive_model_operation(&self) -> Result<ModelOperationGuard, String> {
        let mut activity = self.model_activity.lock_or_recover();
        if activity.exclusive || activity.active_operations > 0 || self.recording_handle.lock_or_recover().is_some() {
            return Err("An audio or model operation is in progress".into());
        }
        activity.exclusive = true;
        Ok(ModelOperationGuard {
            activity: self.model_activity.clone(),
            exclusive: true,
            released: false,
        })
    }

    pub fn new(whisper: WhisperManager, granite: GgufAsrManager, vad: VADManager, cohere: GgufAsrManager) -> Self {
        Self {
            recording_handle: Arc::new(Mutex::new(None)),
            recording_file_priority: Arc::new(Mutex::new(None)),
            recording_transition: Arc::new(AtomicBool::new(false)),
            final_passes: Arc::new(AtomicUsize::new(0)),
            voice_enrollment_active: Arc::new(AtomicBool::new(false)),
            whisper_status: whisper.status_handle(),
            granite_status: granite.status_handle(),
            cohere_status: cohere.status_handle(),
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
            close_behavior: Arc::new(Mutex::new(crate::app::types::CloseBehavior::Tray)),
            cohere: Arc::new(Mutex::new(cohere)),
            hotkey_suppressed: Arc::new(AtomicBool::new(false)),
            recording_paused: Arc::new(AtomicBool::new(false)),
            model_loaded: Arc::new(AtomicBool::new(false)),
            engine_loading: Arc::new(AtomicBool::new(false)),
            model_activity: Arc::new(Mutex::new(ModelActivity::default())),
            auto_unload_seconds: Arc::new(AtomicU64::new(1800)),
            last_activity_timestamp: Arc::new(AtomicU64::new(0)),
            meeting_detector: Arc::new(crate::meetings::meeting_detector::MeetingDetectorManager::new()),
            audio_source_mode: Arc::new(Mutex::new(crate::app::types::CallAudioSource::Mic)),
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
    /// The answer is cached per engine (the tray asks on the main thread on
    /// every state change, and the models folder can be on a slow drive) until
    /// `invalidate_downloaded_models` runs.
    pub fn active_engine_has_downloaded_model(&self) -> bool {
        let engine = match self.active_engine.lock() {
            Ok(g) => *g,
            Err(_) => ASREngine::Whisper,
        };
        downloaded_model_cached(engine, || match engine {
            ASREngine::Whisper => crate::speech::whisper::WhisperManager::list_available_models()
                .map(|v| !v.is_empty())
                .unwrap_or(false),
            ASREngine::Granite => crate::speech::gguf_asr::list_available(GRANITE_MODELS)
                .map(|v| !v.is_empty())
                .unwrap_or(false),
            ASREngine::Cohere => crate::speech::gguf_asr::list_available(COHERE_MODELS)
                .map(|v| !v.is_empty())
                .unwrap_or(false),
        })
    }

    /// The GGUF manager behind `engine` (Granite or Cohere); None for Whisper.
    pub fn gguf_manager(&self, engine: ASREngine) -> Option<Arc<Mutex<GgufAsrManager>>> {
        match engine {
            ASREngine::Granite => Some(self.granite.clone()),
            ASREngine::Cohere => Some(self.cohere.clone()),
            ASREngine::Whisper => None,
        }
    }

    /// Whisper status without touching the engine lock.
    pub fn whisper_snapshot(&self) -> crate::speech::whisper::WhisperStatus {
        self.whisper_status.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Granite / Cohere status without touching the engine lock (None for Whisper).
    pub fn gguf_snapshot(&self, engine: ASREngine) -> Option<crate::speech::gguf_asr::GgufStatus> {
        let handle = match engine {
            ASREngine::Granite => &self.granite_status,
            ASREngine::Cohere => &self.cohere_status,
            ASREngine::Whisper => return None,
        };
        Some(handle.lock().unwrap_or_else(|e| e.into_inner()).clone())
    }

    /// True when any ASR engine has a model loaded (from the snapshots).
    /// The engine whose model is loading now, if a load is announced.
    pub fn loading_engine(&self) -> Option<ASREngine> {
        self.model_activity
            .lock_or_recover()
            .load
            .as_ref()
            .map(|load| load.engine)
    }

    pub(crate) fn active_model_operations(&self) -> usize {
        self.model_activity.lock_or_recover().active_operations
    }

    pub fn any_asr_loaded(&self) -> bool {
        self.whisper_snapshot().model.is_some()
            || [ASREngine::Granite, ASREngine::Cohere]
                .into_iter()
                .any(|e| self.gguf_snapshot(e).is_some_and(|s| s.loaded))
    }

    /// Drops weights for every ASR engine that still has a model in memory.
    /// Used by unload UI / tray so we never rely on `active_engine` alone (it can desync).
    pub fn unload_all_loaded_asr(&self) -> Result<Vec<&'static str>, String> {
        // Keep this gate locked through the entire unload. New operations cannot
        // start between the idle check and dropping the weights.
        let activity = self.model_activity.lock_or_recover();
        if activity.active_operations > 0
            || activity.exclusive
            || self.recording_transition_active()
            || self.recording_handle.lock_or_recover().is_some()
            || self.engine_loading.load(std::sync::atomic::Ordering::Acquire)
        {
            return Err("An audio or model operation is in progress".into());
        }
        self.unload_asr_managers()
    }

    /// Unloads one engine that only a finished meeting needed, under the model
    /// gate: only while nothing uses the models and dictation isn't on that
    /// engine (checked again here). Dropping the gate first and then unloading
    /// could take the model from a dictation that started in between (audit F2).
    pub fn unload_engine_if_idle(&self, engine: ASREngine) -> bool {
        let activity = self.model_activity.lock_or_recover();
        if activity.active_operations > 0
            || activity.exclusive
            || self.recording_transition_active()
            || self.recording_handle.lock_or_recover().is_some()
            || self.engine_loading.load(Ordering::Acquire)
            || *self.active_engine.lock_or_recover() == engine
        {
            return false;
        }
        match engine {
            ASREngine::Whisper => self.whisper.lock_or_recover().unload(),
            other => {
                if let Some(manager) = self.gguf_manager(other) {
                    manager.lock_or_recover().unload();
                }
            }
        }
        drop(activity);
        true
    }

    /// Non-blocking availability for manual unload controls. The unload itself
    /// rechecks the operation gate, so an out-of-date UI cannot interrupt work.
    pub fn manual_model_unload_available(&self) -> bool {
        let activity = match self.model_activity.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return false,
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
        crate::app::memory::with_platform_pool(crate::meetings::speaker_embedding::release_speaker_session_if_idle);
        let mut unloaded = Vec::new();
        crate::speech::lanes::unload_idle(std::time::Duration::ZERO);

        // A panic during an earlier transcription must not block unloading
        // until restart: the manager is still usable.
        {
            let mut w = self.whisper.lock_or_recover();
            if w.get_current_model().is_some() {
                w.unload();
                unloaded.push("whisper");
            }
        }
        {
            let mut g = self.granite.lock_or_recover();
            if g.get_status().loaded {
                g.unload();
                unloaded.push("granite");
            }
        }
        {
            let mut c = self.cohere.lock_or_recover();
            if c.get_status().loaded {
                c.unload();
                unloaded.push("cohere2");
            }
        }

        if !unloaded.is_empty() {
            crate::app::memory::request_idle_reclaim();
        }
        Ok(unloaded)
    }
}

#[cfg(test)]
mod model_activity_tests {
    use super::*;

    #[test]
    fn a_finished_meetings_engine_is_kept_for_a_dictation_that_started() {
        // Audit F2: the meeting's engine was unloaded after the gate dropped.
        let state = AudioState::new(
            WhisperManager::new(),
            GgufAsrManager::granite(),
            VADManager::new(),
            GgufAsrManager::cohere(),
        );
        *state.active_engine.lock().unwrap() = ASREngine::Granite;
        // A dictation holds the gate: the meeting's Cohere stays.
        let dictation = state.begin_model_operation().unwrap();
        assert!(!state.unload_engine_if_idle(ASREngine::Cohere));
        drop(dictation);
        // Dictation moved to Cohere before the unload got the gate: it stays.
        *state.active_engine.lock().unwrap() = ASREngine::Cohere;
        assert!(!state.unload_engine_if_idle(ASREngine::Cohere));
        // Idle, and dictation on another engine: it goes.
        *state.active_engine.lock().unwrap() = ASREngine::Granite;
        assert!(state.unload_engine_if_idle(ASREngine::Cohere));
    }

    #[test]
    fn loaded_background_models_share_residency_with_capture_but_still_block_unload() {
        let state = AudioState::new(
            WhisperManager::new(),
            GgufAsrManager::granite(),
            VADManager::new(),
            GgufAsrManager::cohere(),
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
    fn new_state() -> AudioState {
        AudioState::new(
            WhisperManager::new(),
            GgufAsrManager::granite(),
            VADManager::new(),
            GgufAsrManager::cohere(),
        )
    }

    const NO_WAIT: std::time::Duration = std::time::Duration::ZERO;

    #[test]
    fn a_dictation_shares_a_load_of_its_own_model_once_the_loader_holds_the_engine() {
        let state = new_state();
        let loading = state.begin_exclusive_model_operation().unwrap();
        let progress = loading.announce_load(ASREngine::Granite, Some("granite-a")).unwrap();
        // Announced but the engine isn't locked yet: the dictation waits (and here gives up).
        assert!(state.join_model_load(ASREngine::Granite, "granite-a", NO_WAIT).is_err());
        progress.holds_engine("granite-a");
        let Ok(ModelLoadJoin::Joined(recording)) = state.join_model_load(ASREngine::Granite, "granite-a", NO_WAIT)
        else {
            panic!("the dictation joins the load of its own model");
        };
        // Everything else still waits for the load.
        assert!(state.begin_model_operation().is_err());
        assert!(state.begin_exclusive_model_operation().is_err());
        assert!(state.unload_all_loaded_asr().is_err());
        // The joined dictation can be stopped before the model is ready.
        drop(state.begin_recording_end_operation().unwrap());
        assert!(loading.finish_load(), "the loader reports to the dictation that joined");
        // The load is over, the recording still holds the models.
        assert!(state.begin_exclusive_model_operation().is_err());
        assert!(state.unload_all_loaded_asr().is_err());
        assert!(state.begin_model_operation().is_ok());
        drop(recording);
        assert!(state.begin_exclusive_model_operation().is_ok());
    }

    #[test]
    fn a_dictation_for_another_model_or_engine_is_refused_during_a_load() {
        let state = new_state();
        let loading = state.begin_exclusive_model_operation().unwrap();
        loading
            .announce_load(ASREngine::Whisper, Some("base.en"))
            .unwrap()
            .holds_engine("base.en");
        let other_model = state.join_model_load(ASREngine::Whisper, "small.en", NO_WAIT);
        assert!(other_model.is_err_and(|e| e.contains("Whisper (base.en) is still loading")));
        assert!(state.join_model_load(ASREngine::Granite, "base.en", NO_WAIT).is_err());
        // Nobody joined: stopping is refused as before, and the loader has no one to tell.
        assert!(state.begin_recording_end_operation().is_err());
        assert!(!loading.finish_load());
        assert!(state.begin_exclusive_model_operation().is_ok());
    }

    #[test]
    fn other_exclusive_operations_are_never_joined() {
        let state = new_state();
        let moving = state.begin_exclusive_model_operation().unwrap();
        assert!(state.join_model_load(ASREngine::Whisper, "base.en", NO_WAIT).is_err());
        assert!(state.begin_recording_end_operation().is_err());
        drop(moving);
        // A load that ended (or failed) clears its announcement with the gate.
        let loading = state.begin_exclusive_model_operation().unwrap();
        loading
            .announce_load(ASREngine::Cohere, Some("c"))
            .unwrap()
            .holds_engine("c");
        drop(loading);
        let moving = state.begin_exclusive_model_operation().unwrap();
        assert!(state.join_model_load(ASREngine::Cohere, "c", NO_WAIT).is_err());
        drop(moving);
        assert!(matches!(
            state.join_model_load(ASREngine::Cohere, "c", NO_WAIT),
            Ok(ModelLoadJoin::Idle(_))
        ));
    }

    #[test]
    fn a_load_without_a_model_id_is_joined_once_it_resolves_the_same_model() {
        let state = new_state();
        let loading = state.begin_exclusive_model_operation().unwrap();
        let progress = loading.announce_load(ASREngine::Granite, None).unwrap();
        let joiner = {
            let state = state.clone();
            std::thread::spawn(move || {
                state.join_model_load(ASREngine::Granite, "granite-a", std::time::Duration::from_secs(5))
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(50));
        progress.holds_engine("granite-a");
        assert!(matches!(joiner.join().unwrap(), Ok(ModelLoadJoin::Joined(_))));
        assert!(loading.finish_load());

        let loading = state.begin_exclusive_model_operation().unwrap();
        loading
            .announce_load(ASREngine::Granite, None)
            .unwrap()
            .holds_engine("granite-b");
        assert!(state.join_model_load(ASREngine::Granite, "granite-a", NO_WAIT).is_err());
        drop(loading);
    }

    #[test]
    fn a_waiting_dictation_starts_normally_when_the_load_ends_first() {
        let state = new_state();
        let loading = state.begin_exclusive_model_operation().unwrap();
        loading.announce_load(ASREngine::Whisper, Some("base.en")).unwrap();
        let joiner = {
            let state = state.clone();
            std::thread::spawn(move || {
                state.join_model_load(ASREngine::Whisper, "base.en", std::time::Duration::from_secs(5))
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(50));
        // e.g. the model file was missing: the loader never took the engine.
        assert!(!loading.finish_load());
        let Ok(ModelLoadJoin::Idle(operation)) = joiner.join().unwrap() else {
            panic!("an ordinary start once the gate is free");
        };
        assert!(state.begin_exclusive_model_operation().is_err());
        drop(operation);
    }

    #[test]
    fn enrollment_reserves_capture_and_models_until_the_worker_finishes() {
        let state = AudioState::new(
            WhisperManager::new(),
            GgufAsrManager::granite(),
            VADManager::new(),
            GgufAsrManager::cohere(),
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
            VADManager::new(),
            GgufAsrManager::cohere(),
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
            VADManager::new(),
            GgufAsrManager::cohere(),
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
            VADManager::new(),
            GgufAsrManager::cohere(),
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
            VADManager::new(),
            GgufAsrManager::cohere(),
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
            VADManager::new(),
            GgufAsrManager::cohere(),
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
            VADManager::new(),
            GgufAsrManager::cohere(),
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
            VADManager::new(),
            GgufAsrManager::cohere(),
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
            VADManager::new(),
            GgufAsrManager::cohere(),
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

    #[test]
    fn guard_drop_and_model_gates_recover_after_poisoned_activity_lock() {
        let state = AudioState::new(
            WhisperManager::new(),
            GgufAsrManager::granite(),
            VADManager::new(),
            GgufAsrManager::cohere(),
        );
        let exclusive = state.begin_exclusive_model_operation().unwrap();
        let activity = state.model_activity.clone();
        let _ = std::thread::spawn(move || {
            let _lock = activity.lock().unwrap();
            panic!("poison model_activity");
        })
        .join();
        assert!(state.model_activity.is_poisoned());

        drop(exclusive);
        let shared = state.begin_model_operation().unwrap();
        assert!(state.begin_exclusive_model_operation().is_err());
        drop(shared);
        assert!(state.begin_exclusive_model_operation().is_ok());
        assert!(state.manual_model_unload_available());
        assert!(state.unload_all_loaded_asr().is_ok());
    }

    #[test]
    fn downloaded_model_answers_are_cached_until_invalidated() {
        use std::cell::Cell;
        let scans = Cell::new(0);
        let scan = |answer: bool| {
            let scans = &scans;
            move || {
                scans.set(scans.get() + 1);
                answer
            }
        };
        invalidate_downloaded_models();
        assert!(downloaded_model_cached(ASREngine::Granite, scan(true)));
        assert!(downloaded_model_cached(ASREngine::Granite, scan(false)));
        assert_eq!(scans.get(), 1, "the second ask is answered from the cache");
        invalidate_downloaded_models();
        assert!(!downloaded_model_cached(ASREngine::Granite, scan(false)));
        assert_eq!(scans.get(), 2);
        // An invalidation during a scan keeps that scan's answer out of the cache.
        invalidate_downloaded_models();
        assert!(downloaded_model_cached(ASREngine::Granite, || {
            invalidate_downloaded_models();
            true
        }));
        assert!(!downloaded_model_cached(ASREngine::Granite, scan(false)));
    }

    #[test]
    fn unload_recovers_a_poisoned_engine_lock() {
        let state = AudioState::new(
            WhisperManager::new(),
            GgufAsrManager::granite(),
            VADManager::new(),
            GgufAsrManager::cohere(),
        );
        let granite = state.granite.clone();
        let _ = std::thread::spawn(move || {
            let _guard = granite.lock().unwrap();
            panic!("poison");
        })
        .join();
        assert!(state.granite.is_poisoned());
        assert_eq!(state.unload_all_loaded_asr(), Ok(Vec::new()));
    }
}
