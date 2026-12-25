use super::*;

/// Helper: `capture_mode`, then `CapturePlan::resolve` / `capture` / `finish`.
/// Dictation denoises, drops the speaker count, and decodes fast. In-person
/// skips RNNoise, keeps the count, and is a meeting that is not dual-channel.
/// A call is stereo 48 kHz and decodes accurately.
#[test]
fn capture_mode_separates_dictation_in_person_and_call() {
    let state = AudioState::new(
        crate::speech::whisper::WhisperManager::new(),
        crate::speech::gguf_asr::GgufAsrManager::granite(),
        crate::speech::vad::VADManager::new(),
        crate::speech::gguf_asr::GgufAsrManager::cohere(),
    );

    let dictation = capture_mode(&state, Some("mic"));
    assert_eq!(dictation, CaptureMode::Dictation);
    assert!(!dictation.is_meeting());
    assert!(!dictation.is_dual_channel());
    assert_ne!(dictation, CaptureMode::InPerson);

    // Anything that is not a call or a room recording is still a dictation.
    assert_eq!(capture_mode(&state, Some("system")), CaptureMode::Dictation);

    let room = capture_mode(&state, Some("in_person"));
    assert_eq!(room, CaptureMode::InPerson);
    assert!(room.is_meeting());
    assert!(!room.is_dual_channel());

    let call = capture_mode(&state, Some("dual_channel"));
    assert_eq!(call, CaptureMode::Call);
    assert!(call.is_meeting());
    assert!(call.is_dual_channel());

    // No explicit source uses the saved source mode. An explicit source still wins.
    assert_eq!(capture_mode(&state, None), CaptureMode::Dictation);
    *state.audio_source_mode.lock().unwrap() = crate::app::types::CallAudioSource::DualChannel;
    assert_eq!(capture_mode(&state, None), CaptureMode::Call);
    assert_eq!(capture_mode(&state, Some("in_person")), CaptureMode::InPerson);
    assert_eq!(capture_mode(&state, Some("mic")), CaptureMode::Dictation);

    let dictation_plan = capture_plan::CapturePlan::resolve(dictation, Some(true), Some(3));
    let dictation_capture = dictation_plan.capture();
    assert!(dictation_capture.denoise);
    assert_eq!(dictation_capture.speakers, None);
    assert_eq!(dictation_capture.route, capture_plan::CaptureRoute::Microphone);
    assert!(dictation_capture.defer_tail);
    assert_eq!(dictation_capture.keep_gpu_ready, crate::speech::gpu_ready::enabled());
    assert!(!dictation_capture.meeting_preview);
    assert!(!dictation_capture.dual_channel);
    assert!(!dictation_capture.in_person);
    assert_eq!(dictation_capture.recovery_marker, None);
    assert_eq!(
        dictation_plan.finish().whisper_decoding(),
        crate::speech::whisper::Decoding::Fast
    );
    assert!(dictation_plan.finish().runs_whole_file_pass(ASREngine::Cohere));
    assert!(!dictation_plan.finish().runs_whole_file_pass(ASREngine::Whisper));

    let room_plan = capture_plan::CapturePlan::resolve(room, Some(true), Some(3));
    let room_capture = room_plan.capture();
    assert!(!room_capture.denoise);
    assert_eq!(room_capture.speakers, Some(3));
    assert_eq!(room_capture.route, capture_plan::CaptureRoute::Microphone);
    // A meeting's stop no longer transcribes the tail while holding the start
    // lock (audit F1): a dictation pressed as the call ends must get in.
    assert!(room_capture.defer_tail);
    assert!(!room_capture.keep_gpu_ready);
    assert!(room_capture.meeting_preview);
    assert!(!room_capture.dual_channel);
    assert!(room_capture.in_person);
    assert_eq!(room_capture.recovery_marker, Some("in_person"));
    assert_eq!(
        room_plan.finish().whisper_decoding(),
        crate::speech::whisper::Decoding::Accurate
    );
    assert_eq!(room_plan.finish().meeting_for_saving(Some(1), Some(2)), None);
    let room_identity = room_plan.finish().processing_identity(None);
    assert_eq!(room_identity["platform"], "In person");

    let call_plan = capture_plan::CapturePlan::resolve(call, None, Some(4));
    let call_capture = call_plan.capture();
    assert!(call_capture.denoise);
    assert_eq!(call_capture.speakers, None);
    assert_eq!(
        call_capture.route,
        capture_plan::CaptureRoute::Call {
            channels: 2,
            sample_rate: 48_000
        }
    );
    assert!(call_capture.defer_tail);
    assert!(call_capture.meeting_preview);
    assert!(call_capture.dual_channel);
    assert!(!call_capture.in_person);
    assert_eq!(call_capture.recovery_marker, Some("call"));
    assert_eq!(
        call_plan.finish().whisper_decoding(),
        crate::speech::whisper::Decoding::Accurate
    );
    // A meeting is transcribed turn by turn when saved: no whole-file pass (E-07).
    assert!(!call_plan.finish().runs_whole_file_pass(ASREngine::Cohere));
    assert!(!call_plan.finish().runs_whole_file_pass(ASREngine::Whisper));
    assert!(!call_plan.finish().runs_whole_file_pass(ASREngine::Granite));
    assert_eq!(call_plan.finish().meeting_for_saving(Some(1), Some(2)), Some(1));
    assert_eq!(call_plan.finish().meeting_for_saving(None::<i32>, Some(2)), Some(2));
    let call_identity = call_plan.finish().processing_identity(None);
    assert_eq!(call_identity["platform"], "Direct Audio");
    assert_eq!(call_identity["title"], "Direct Audio recording");

    assert!(
        capture_plan::CapturePlan::resolve(CaptureMode::Dictation, None, None)
            .capture()
            .denoise
    );
    assert!(
        !capture_plan::CapturePlan::resolve(CaptureMode::Dictation, Some(false), None)
            .capture()
            .denoise
    );
}

/// Helper: `CapturePlan::meeting_model_for` (`meeting_model_upgrade` when no
/// choice is installed). A meeting's final pass still picks its model here: a
/// small Whisper preview upgrades to Granite when that model is installed and
/// the user has not chosen another.
#[test]
fn meeting_model_for_upgrades_a_small_whisper_preview() {
    // granite-speech-5 wins even when it is not listed first; otherwise 5-nc;
    // otherwise the first installed Granite.
    let granite = vec![
        "granite-speech-4".to_string(),
        "granite-speech-5-nc".to_string(),
        "granite-speech-5".to_string(),
    ];
    assert_eq!(
        super::capture_plan::CapturePlan::meeting_model_upgrade(ASREngine::Whisper, Some("TINY.en-q5_1"), &granite)
            .as_deref(),
        Some("granite-speech-5")
    );
    assert_eq!(
        super::capture_plan::CapturePlan::meeting_model_upgrade(ASREngine::Whisper, Some("BASE.en-q5_1"), &granite)
            .as_deref(),
        Some("granite-speech-5")
    );
    let nc_first = vec!["granite-speech-4".to_string(), "granite-speech-5-nc".to_string()];
    assert_eq!(
        super::capture_plan::CapturePlan::meeting_model_upgrade(ASREngine::Whisper, Some("tiny.en"), &nc_first)
            .as_deref(),
        Some("granite-speech-5-nc")
    );
    let other = vec!["granite-speech-3.3".to_string(), "granite-speech-4".to_string()];
    assert_eq!(
        super::capture_plan::CapturePlan::meeting_model_upgrade(ASREngine::Whisper, None, &other).as_deref(),
        Some("granite-speech-3.3")
    );
    // A larger Whisper, or a preview that is not Whisper, stays put.
    assert_eq!(
        super::capture_plan::CapturePlan::meeting_model_upgrade(ASREngine::Whisper, Some("small.en-q5_1"), &granite),
        None
    );
    assert_eq!(
        super::capture_plan::CapturePlan::meeting_model_upgrade(
            ASREngine::Whisper,
            Some("large-v3-turbo-q5_0"),
            &granite
        ),
        None
    );
    assert_eq!(
        super::capture_plan::CapturePlan::meeting_model_upgrade(ASREngine::Granite, Some("tiny"), &granite),
        None
    );
    assert_eq!(
        super::capture_plan::CapturePlan::meeting_model_upgrade(ASREngine::Cohere, Some("base"), &granite),
        None
    );

    let installed = vec![
        "granite-speech-5".to_string(),
        "large-v3-turbo-q5_0".to_string(),
        "cohere-transcribe-2.0-nano".to_string(),
    ];
    // A downloaded choice replaces the automatic upgrade.
    assert_eq!(
        super::capture_plan::CapturePlan::meeting_model_for(
            ASREngine::Whisper,
            Some("tiny.en-q5_1"),
            Some("cohere-transcribe-2.0-nano"),
            &installed,
            &granite
        ),
        Some((ASREngine::Cohere, "cohere-transcribe-2.0-nano".into()))
    );
    // A choice that is not installed falls back to the default Settings shows.
    assert_eq!(
        super::capture_plan::CapturePlan::meeting_model_for(
            ASREngine::Whisper,
            Some("base.en-q5_1"),
            Some("missing-model"),
            &installed,
            &granite
        ),
        Some((ASREngine::Cohere, "cohere-transcribe-2.0-nano".into()))
    );
    // No choice, and the preview is already a large Whisper: nothing to swap.
    assert_eq!(
        super::capture_plan::CapturePlan::meeting_model_for(
            ASREngine::Whisper,
            Some("large-v3-turbo-q5_0"),
            None,
            &installed,
            &granite
        ),
        None
    );
    // The chosen model is already the one the preview loaded.
    assert_eq!(
        super::capture_plan::CapturePlan::meeting_model_for(
            ASREngine::Whisper,
            Some("large-v3-turbo-q5_0"),
            Some("large-v3-turbo-q5_0"),
            &installed,
            &granite
        ),
        None
    );
}
