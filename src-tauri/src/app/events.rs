//! Names of the events the backend sends to the windows. `src/events.ts`
//! lists the same names for the frontend; `tests/frontend/app/ipcContract.test.ts`
//! checks the two lists match.

pub const ACCESSIBILITY_MISSING: &str = "accessibility-missing";
pub const ALIGN_STATUS_CHANGED: &str = "align-status-changed";
pub const ALIGN_WORD_TIMING_PROGRESS: &str = "align-word-timing-progress";
pub const AUDIO_DISCONNECTED: &str = "audio-disconnected";
pub const AUDIO_FALLBACK: &str = "audio-fallback";
pub const AUDIO_LEVEL: &str = "audio-level";
pub const AUTO_RECORD_MEETINGS_CHANGED: &str = "auto-record-meetings-changed";
/// One step of the chip rehearsal: `{ step, steps, stage, dictation, live, files }`.
pub const CHIP_REHEARSAL_PROGRESS: &str = "chip-rehearsal-progress";
pub const COMPUTE_BENCHMARK_PROGRESS: &str = "compute-benchmark-progress";
/// One model of "Test the models on this computer": `{ model_id, stage, index, total, error }`.
/// The updater's state, `crate::app::updater::UpdateStatus`.
pub const UPDATE_STATUS: &str = "update-status";
pub const SPEECH_BENCHMARK_PROGRESS: &str = "speech-benchmark-progress";
pub const DOWNLOAD_PROGRESS: &str = "download-progress";
pub const DUAL_AUDIO_LEVELS: &str = "dual-audio-levels";
pub const FILE_TRANSCRIPTION_PAUSED: &str = "file-transcription-paused";
pub const FILE_TRANSCRIPTION_PROGRESS: &str = "file-transcription-progress";
pub const GRAMMAR_LLM_UNLOADED: &str = "grammar-llm-unloaded";
pub const HOTKEY_BOOKMARK: &str = "hotkey-bookmark";
/// Escape while a dictation into a recorded call is on.
pub const HOTKEY_CANCEL_DICTATION: &str = "hotkey-cancel-dictation";
pub const HOTKEY_START_RECORDING: &str = "hotkey-start-recording";
pub const HOTKEY_STOP_RECORDING: &str = "hotkey-stop-recording";
pub const HOTKEY_TOGGLE_RECORDING: &str = "hotkey-toggle-recording";
pub const MEETING_ACTION_PROGRESS: &str = "meeting-action-progress";
pub const MEETING_AUDIO_STATUS: &str = "meeting-audio-status";
pub const MEETING_CHANGED: &str = "meeting-changed";
pub const MEETING_DETECTED: &str = "meeting-detected";
pub const MEETING_ENDED: &str = "meeting-ended";
pub const MEETING_PROCESSING_COMPLETE: &str = "meeting-processing-complete";
pub const MEETING_PROCESSING_FINISHED: &str = "meeting-processing-finished";
pub const MEETING_PROCESSING_PREVIEW: &str = "meeting-processing-preview";
pub const MEETING_PROCESSING_PROGRESS: &str = "meeting-processing-progress";
pub const MEETING_PROCESSING_QUEUED: &str = "meeting-processing-queued";
pub const MEETING_PROCESSING_STARTED: &str = "meeting-processing-started";
pub const MEETING_SYNC_STATUS: &str = "meeting-sync-status";
pub const MEETING_LIVE_STATUS: &str = "meeting-live-status";
/// A call recording waiting for someone else to talk (bool; meeting_wait.rs).
pub const MEETING_WAITING: &str = "meeting-waiting";
pub const SYNC_SETUP_PROGRESS: &str = "sync-setup-progress";
/// Computers asking to pair (`Vec<sync_setup::Peer>`, the full current list).
pub const SYNC_PAIR_REQUESTS: &str = "sync-pair-requests";
pub const MEETING_LIVE_PIECE: &str = "meeting-live-piece";
pub const MEETINGS_SYNCED: &str = "meetings-synced";
/// A backup being made or restored: `{ done, total }` bytes (backup.rs).
pub const BACKUP_PROGRESS: &str = "backup-progress";
pub const MODELS_CHANGED: &str = "models-changed";
/// The microphone is open but no sound has come from it yet (bool).
pub const MIC_WAITING: &str = "mic-waiting";
/// A silent microphone was swapped for one that hears the user ({from, to}).
pub const MIC_SWITCHED: &str = "mic-switched";
/// What the overlay says about memory (low_memory.rs `Notice`), or null.
pub const LOW_MEMORY: &str = "low-memory";
pub const MODEL_AUTO_UNLOADED: &str = "model-auto-unloaded";
pub const MODEL_UNLOADED: &str = "model-unloaded";
pub const MY_VOICE_PROGRESS: &str = "my-voice-progress";
pub const MY_VOICE_SAVED: &str = "my-voice-saved";
pub const OVERLAY_STATE: &str = "overlay-state";
pub const RECORDING_AUDIO_DROPPED: &str = "recording-audio-dropped";
pub const RECORDING_LENGTH_LIMIT: &str = "recording-length-limit";
pub const RECORDING_MODEL_LOADING: &str = "recording-model-loading";
pub const RECORDING_STATE: &str = "recording-state";
pub const RECORDING_WRITE_ERROR: &str = "recording-write-error";
pub const START_MEETING_RECORDING: &str = "start-meeting-recording";
/// Tray → window: ignore this site's calls from now on (payload: the site).
pub const IGNORE_MEETING_SITE: &str = "ignore-meeting-site";
pub const STORAGE_MOVE_PROGRESS: &str = "storage-move-progress";
pub const TRANSCRIPTION_CHUNK: &str = "transcription-chunk";
pub const TRAY_LOAD_MODEL: &str = "tray-load-model";
pub const VOICE_ENROLLMENT_STATE: &str = "voice-enrollment-state";
pub const WINDOW_HIDDEN: &str = "window-hidden";
pub const WINDOW_RESTORED: &str = "window-restored";
