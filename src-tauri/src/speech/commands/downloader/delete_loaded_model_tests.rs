use super::{is_speech_model, speech_model_loaded};
use crate::app::state::AudioState;
use crate::speech::gguf_asr::{GgufAsrManager, GgufStatus};

fn state() -> AudioState {
    AudioState::new(
        crate::speech::whisper::WhisperManager::new(),
        GgufAsrManager::granite(),
        crate::speech::vad::VADManager::new(),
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

    *state.cohere_status.lock().unwrap() = GgufStatus {
        loaded: true,
        model_id: Some("cohere-transcribe-2.0-nano".into()),
        backend: String::new(),
    };
    assert!(speech_model_loaded(&state, "cohere-transcribe-2.0-nano"));
    assert!(!speech_model_loaded(&state, "cohere-transcribe-2.0"));
    // A selected but unloaded model holds no weights.
    state.cohere_status.lock().unwrap().loaded = false;
    assert!(!speech_model_loaded(&state, "cohere-transcribe-2.0-nano"));
}

/// Deleting any speech model takes the exclusive model gate, loaded or not:
/// a load in progress doesn't show in the snapshots yet.
#[test]
fn every_speech_model_is_gated_but_other_models_are_not() {
    assert!(is_speech_model("whisper-tiny-en"));
    assert!(is_speech_model("whisper-tiny-en-coreml"));
    assert!(is_speech_model("cohere-transcribe-2.0-nano"));
    assert!(is_speech_model(crate::speech::gguf_asr::GRANITE_MODELS[0].id));
    assert!(!is_speech_model(
        crate::speech::commands::model_registry::SPEAKER_MODEL_ID
    ));
    assert!(!is_speech_model(
        crate::speech::commands::model_registry::DIARIZATION_MODEL_ID
    ));

    let src = include_str!("../downloader.rs");
    let from = src.find("pub async fn delete_model(").unwrap();
    let body = &src[from..];
    let gate = body
        .find("let _asr_gate = if is_speech_model(&model_id)")
        .expect("gate for every speech model");
    let loaded = body.find("if speech_model_loaded(&state, &model_id)").unwrap();
    assert!(gate < loaded, "the gate is taken before the loaded check");
}
