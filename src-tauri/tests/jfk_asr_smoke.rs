//! Fixed-fixture accuracy tests: preprocessed `jfk.wav` through installed engines.
//!
//! Requires:
//! - The checked-in `taurscribe-runtime/samples/jfk.wav` (or `JFK_WAV` override)
//! - **Whisper**: at least one installed ggml model in Taurscribe's models dir
//! - **Granite**: an installed Granite GGUF bundle in the same models dir
//! - **Cohere**: an installed Cohere Transcribe 2 GGUF bundle for its separate test
//!
//! The smoke test is `#[ignore]` by default. Run with:
//!   cargo test jfk_audio_through_whisper_and_granite -- --ignored --nocapture
//!
//! An explicitly requested run fails if a requested engine or the fixture is missing.

use taurscribe_lib::speech::gguf_asr::GgufAsrManager;
use taurscribe_lib::speech::whisper::WhisperManager;

#[path = "support/asr_reference.rs"]
mod asr_reference;
#[path = "support/jfk_fixture.rs"]
mod jfk_fixture;
use asr_reference::{check_transcript, word_error_rate, JFK_REFERENCE};
use jfk_fixture::jfk_pcm16_preprocessed_for_asr;

#[test]
fn transcript_metric_ignores_case_and_punctuation_but_penalizes_missing_words() {
    assert_eq!(word_error_rate("Ask not, Americans!", "ASK NOT AMERICANS."), 0.0);
    assert_eq!(word_error_rate("a b c d", "a c d"), 0.25);
    assert_eq!(word_error_rate("a b c d", "a b changed d extra"), 0.5);
}

#[test]
fn unrelated_nonempty_output_cannot_pass_the_asr_smoke_test() {
    assert!(check_transcript("test", "hello world").is_err());
    assert!(check_transcript("test", "").is_err());
    assert!(check_transcript("test", JFK_REFERENCE).is_ok());
}

// ── Smoke test ────────────────────────────────────────────────────────────────

#[test]
#[ignore = "Needs an installed Cohere Transcribe 2 model. Run with --ignored --nocapture."]
fn jfk_audio_through_cohere() {
    let (_, pcm) = jfk_pcm16_preprocessed_for_asr().unwrap_or_else(|e| panic!("{e}"));
    let mut manager = GgufAsrManager::cohere();
    let models = manager.list_available_models().expect("list installed Cohere models");
    assert!(
        !models.is_empty(),
        "install a Cohere Transcribe 2 model before explicitly running this test"
    );
    for model in models {
        manager.initialize(Some(&model.id), false).expect("initialize Cohere");
        eprintln!("Cohere model: {}; backend: {}", model.id, manager.get_status().backend);
        let result = manager.transcribe_chunk(&pcm, 16000, None);
        manager.unload();
        assert!(!manager.get_status().loaded);
        check_transcript(&model.id, &result.expect("transcribe Cohere fixture")).unwrap();
    }
}

#[test]
#[ignore = "Needs installed Whisper and Granite models. Run with --ignored --nocapture."]
fn jfk_audio_through_whisper_and_granite() {
    let (_, pcm) = jfk_pcm16_preprocessed_for_asr().unwrap_or_else(|e| panic!("{e}"));
    assert!(pcm.len() > 8000, "jfk buffer too short: {} samples", pcm.len());

    let mut failures: Vec<String> = Vec::new();

    // ── Whisper ───────────────────────────────────────────────────────────────
    match WhisperManager::list_available_models() {
        Ok(models) if !models.is_empty() => {
            let id = models[0].id.clone();
            eprintln!("Whisper model: {id}");
            let mut w = WhisperManager::new();
            match w.initialize(Some(id.as_str()), true) {
                Ok(_) => match w.transcribe_audio_data(&pcm, None) {
                    Ok(text) => {
                        if let Err(e) = check_transcript("Whisper", &text) {
                            failures.push(e);
                        }
                    }
                    Err(e) => failures.push(format!("Whisper transcribe: {e}")),
                },
                Err(e) => failures.push(format!("Whisper init ({id}): {e}")),
            }
            w.unload();
        }
        Ok(_) => failures.push("Whisper: no ggml-*.bin in models dir (download a Whisper model)".into()),
        Err(e) => failures.push(format!("Whisper list_models: {e}")),
    }

    // ── Granite ──────────────────────────────────────────────────────────────
    match GgufAsrManager::granite().list_available_models() {
        Ok(models) if !models.is_empty() => {
            let id = models[0].id.clone();
            eprintln!("Granite model: {id}");
            let mut p = GgufAsrManager::granite();
            match p.initialize(Some(id.as_str()), true) {
                Ok(_) => match p.transcribe_chunk(&pcm, 16000, None) {
                    Ok(text) => {
                        if let Err(e) = check_transcript("Granite", &text) {
                            failures.push(e);
                        }
                    }
                    Err(e) => failures.push(format!("Granite transcribe: {e}")),
                },
                Err(e) => failures.push(format!("Granite init: {e}")),
            }
            p.unload();
        }
        Ok(_) => failures.push("Granite: no GGUF bundle in models dir (download Granite Speech 5)".into()),
        Err(e) => failures.push(format!("Granite list_models: {e}")),
    }

    assert!(
        failures.is_empty(),
        "jfk two-engine smoke failed:\n{}",
        failures.join("\n")
    );
}
