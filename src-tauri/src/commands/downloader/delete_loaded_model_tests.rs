use super::speech_model_loaded;
use crate::gguf_asr::{GgufAsrManager, GgufStatus};
use crate::state::AudioState;

fn state() -> AudioState {
    AudioState::new(
        crate::whisper::WhisperManager::new(),
        GgufAsrManager::granite(),
        crate::vad::VADManager::new().unwrap(),
        GgufAsrManager::cohere(),
    )
}

/// `delete_model` unloads the model first when this says it is in memory,
/// for both id forms (Whisper's list id differs from its catalog id).
#[test]
fn a_loaded_speech_model_is_recognised_by_its_catalog_id() {
    let state = state();
    assert!(!speech_model_loaded(&state, "whisper-tiny-en"));

    state.whisper_status.lock().unwrap().model = Some("tiny.en".into());
    assert!(speech_model_loaded(&state, "whisper-tiny-en"));
    assert!(!speech_model_loaded(&state, "whisper-tiny-en-q5_1"));
    assert!(!speech_model_loaded(&state, "cohere-transcribe-2.0-nano"));
    state.whisper_status.lock().unwrap().model = None;

    *state.cohere_status.lock().unwrap() =
        GgufStatus { loaded: true, model_id: Some("cohere-transcribe-2.0-nano".into()), backend: String::new() };
    assert!(speech_model_loaded(&state, "cohere-transcribe-2.0-nano"));
    assert!(!speech_model_loaded(&state, "cohere-transcribe-2.0"));
    // A selected but unloaded model holds no weights.
    state.cohere_status.lock().unwrap().loaded = false;
    assert!(!speech_model_loaded(&state, "cohere-transcribe-2.0-nano"));
}
