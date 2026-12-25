/// Defines the possible states of our application
/// This helps us decide which icon to show in the tray
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AppState {
    /// Idle. The tray shows ready / model not loaded / no model from the model state.
    Ready,
    Recording, // mic (dictation) or a meeting (with meeting info)
    Paused,
    Processing,        // unspecified; shown as processing spoken audio
    ProcessingSpeech,  // transcribing a finished dictation
    ProcessingMeeting, // transcribing + separating speakers of a meeting
    ProcessingFile,    // transcribing an imported audio file
    LoadingModel,
    Downloading,
    Grammar,      // FlowScribe grammar correction
    Done,         // short-lived: transcript pasted
    NothingHeard, // short-lived: no speech / too short
    PasteFailed,  // short-lived: transcript kept in the app
    Error,        // short-lived
    MicBlocked,   // short-lived: microphone permission denied
    Cancelled,    // short-lived: recording discarded
}

/// The possible ASR engines we support
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ASREngine {
    // "cohere" was the old Granite Speech 4 engine; settings that still name it
    // load as Whisper.
    #[serde(alias = "cohere")]
    Whisper,
    /// Granite Speech 5 (fast, English).
    Granite,
    /// Cohere Transcribe 2 (14 languages, punctuated). It replaced Qwen3-ASR
    /// and Parakeet, so settings that still name them load as Cohere.
    #[serde(rename = "cohere2", alias = "qwen3", alias = "parakeet")]
    Cohere,
}

impl ASREngine {
    /// The engine's id in settings, history and the frontend.
    pub fn id(self) -> &'static str {
        match self {
            ASREngine::Whisper => "whisper",
            ASREngine::Granite => "granite",
            ASREngine::Cohere => "cohere2",
        }
    }

    /// The engine's name in logs and on live text.
    pub fn label(self) -> &'static str {
        match self {
            ASREngine::Whisper => "Whisper",
            ASREngine::Granite => "Granite",
            ASREngine::Cohere => "Cohere Transcribe",
        }
    }

    /// The recognizer tag FlowScribe was trained on (whisper, granite or
    /// qwen3). Cohere writes punctuated, cased text like Qwen3-ASR did.
    pub fn flowscribe_tag(self) -> &'static str {
        match self {
            ASREngine::Cohere => "qwen3",
            engine => engine.id(),
        }
    }

    /// The settings key holding the engine's chosen model.
    pub fn model_setting(self) -> &'static str {
        match self {
            ASREngine::Whisper => "whisper_model",
            ASREngine::Granite => "granite_model",
            ASREngine::Cohere => "cohere2_model",
        }
    }
}

/// Recording mode: hold keys down the whole time, or press once to start / again to stop.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
pub enum RecordingMode {
    #[default]
    Hold,
    Toggle,
}

/// Hotkey binding — up to 2 keyboard keys held simultaneously.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct HotkeyBinding {
    pub keys: Vec<String>,
    #[serde(default)]
    pub mode: RecordingMode,
}

impl Default for HotkeyBinding {
    fn default() -> Self {
        // macOS: Ctrl+Option (Cmd is intercepted by the OS at the kernel level)
        // Windows / Linux: Ctrl+Win / Ctrl+Super
        #[cfg(target_os = "macos")]
        let keys = vec!["ControlLeft".to_string(), "AltLeft".to_string()];
        #[cfg(not(target_os = "macos"))]
        let keys = vec!["ControlLeft".to_string(), "MetaLeft".to_string()];
        HotkeyBinding {
            keys,
            mode: RecordingMode::default(),
        }
    }
}

/// Structured payload for live transcription chunks
#[derive(Debug, Clone, serde::Serialize)]
pub struct TranscriptionChunk {
    pub text: String,
    pub processing_time_ms: u32,
    pub method: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct CommandError {
    pub code: String,
    pub message: String,
}

impl CommandError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct CommandResult<T>
where
    T: serde::Serialize,
{
    pub ok: bool,
    pub data: Option<T>,
    pub error: Option<CommandError>,
}

impl<T> CommandResult<T>
where
    T: serde::Serialize,
{
    pub fn ok(data: T) -> Self {
        Self {
            ok: true,
            data: Some(data),
            error: None,
        }
    }

    pub fn err(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            ok: false,
            data: None,
            error: Some(CommandError::new(code, message)),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct EngineSelectionState {
    pub active_engine: String,
    pub selected_model_id: Option<String>,
    pub loaded_engine: Option<String>,
    pub loaded_model_id: Option<String>,
    pub backend: String,
    pub engine_loading: bool,
    pub can_unload_asr: bool,
    pub asr_models_loaded: bool,
}

/// What the main window's close button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseBehavior {
    /// Hide the window; the app keeps running in the tray / menu bar.
    Tray,
    /// Quit the app.
    Quit,
}

impl CloseBehavior {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "tray" => Some(Self::Tray),
            "quit" => Some(Self::Quit),
            _ => None,
        }
    }
}

/// Which audio a call recording captures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallAudioSource {
    /// The microphone only.
    Mic,
    /// The microphone and the call's audio, on two channels.
    DualChannel,
}

impl CallAudioSource {
    /// Accepts the frontend's and older settings' names; anything else is the microphone.
    pub fn parse(value: &str) -> Self {
        match value.to_lowercase().as_str() {
            "dual_channel" | "dual" | "system" => Self::DualChannel,
            _ => Self::Mic,
        }
    }

    /// The name the frontend and `CaptureMode::from_source` use.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Mic => "mic",
            Self::DualChannel => "dual_channel",
        }
    }
}

#[cfg(test)]
mod setting_enum_tests {
    use super::{CallAudioSource, CloseBehavior};

    #[test]
    fn close_behavior_accepts_only_its_two_names() {
        assert_eq!(CloseBehavior::parse("tray"), Some(CloseBehavior::Tray));
        assert_eq!(CloseBehavior::parse("quit"), Some(CloseBehavior::Quit));
        assert_eq!(CloseBehavior::parse("minimize"), None);
    }

    #[test]
    fn call_audio_source_reads_old_names_and_writes_one() {
        for name in ["dual_channel", "dual", "System"] {
            assert_eq!(CallAudioSource::parse(name), CallAudioSource::DualChannel);
        }
        assert_eq!(CallAudioSource::parse("mic"), CallAudioSource::Mic);
        assert_eq!(CallAudioSource::parse("anything"), CallAudioSource::Mic);
        assert_eq!(CallAudioSource::DualChannel.as_str(), "dual_channel");
    }
}

#[cfg(test)]
mod engine_id_tests {
    use super::ASREngine;

    #[test]
    fn cohere_round_trips_and_old_engines_load_as_cohere() {
        let parse = |id: &str| serde_json::from_str::<ASREngine>(&format!("\"{id}\"")).unwrap();
        assert_eq!(serde_json::to_string(&ASREngine::Cohere).unwrap(), "\"cohere2\"");
        assert_eq!(ASREngine::Cohere.id(), "cohere2");
        assert_eq!(ASREngine::Cohere.label(), "Cohere Transcribe");
        assert_eq!(ASREngine::Cohere.model_setting(), "cohere2_model");
        assert_eq!(parse("cohere2"), ASREngine::Cohere);
        assert_eq!(parse("qwen3"), ASREngine::Cohere);
        assert_eq!(parse("parakeet"), ASREngine::Cohere);
        // "cohere" is the old Granite Speech 4 engine, not Cohere Transcribe 2.
        assert_eq!(parse("cohere"), ASREngine::Whisper);
    }
}
