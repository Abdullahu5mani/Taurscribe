#[test]
fn the_final_meeting_model_defaults_to_cohere_2b_then_nano_and_live_keeps_the_live_transcript() {
    use super::capture_plan::final_model_choice;
    let both = vec![
        "cohere-transcribe-2.0-nano".to_string(),
        "cohere-transcribe-2.0".to_string(),
    ];
    assert_eq!(
        final_model_choice(None, &both).as_deref(),
        Some("cohere-transcribe-2.0")
    );
    assert_eq!(
        final_model_choice(None, &both[..1]).as_deref(),
        Some("cohere-transcribe-2.0-nano")
    );
    assert_eq!(final_model_choice(None, &[]), None);
    // Without Cohere, Granite (as Settings shows); a Granite live pass then keeps its transcript.
    let granite = vec!["granite-speech-5-nc".to_string()];
    assert_eq!(
        final_model_choice(None, &granite).as_deref(),
        Some("granite-speech-5-nc")
    );
    assert_eq!(
        super::capture_plan::CapturePlan::meeting_model_for(
            ASREngine::Granite,
            Some("granite-speech-5-nc"),
            Some("granite-speech-5-nc"),
            &granite,
            &granite
        ),
        None
    );
    assert_eq!(final_model_choice(Some("live"), &both), None);
    // A saved choice is passed on; meeting_model_for checks it is still installed.
    assert_eq!(
        final_model_choice(Some("granite-speech-5"), &both).as_deref(),
        Some("granite-speech-5")
    );
}

#[test]
fn a_deleted_meeting_model_gives_way_to_the_default_settings_shows() {
    let granite = vec!["granite-speech-5".to_string()];
    let installed = vec![
        "granite-speech-5".to_string(),
        "cohere-transcribe-2.0".to_string(),
        "tiny.en-q5_1".to_string(),
    ];
    let pick = |engine, model, chosen| {
        super::capture_plan::CapturePlan::meeting_model_for(engine, model, chosen, &installed, &granite)
    };
    let deleted = Some("cohere-transcribe-2.0-nano");
    let cohere = Some((ASREngine::Cohere, "cohere-transcribe-2.0".to_string()));
    assert_eq!(pick(ASREngine::Granite, Some("granite-speech-5"), deleted), cohere);
    assert_eq!(pick(ASREngine::Whisper, Some("tiny.en-q5_1"), deleted), cohere);
    // Already loaded for the live preview: its transcript is the final one.
    assert_eq!(pick(ASREngine::Cohere, Some("cohere-transcribe-2.0"), deleted), None);
    // With no default installed either, the small-model upgrade still applies.
    let only = vec!["tiny.en-q5_1".to_string()];
    assert_eq!(
        super::capture_plan::CapturePlan::meeting_model_for(
            ASREngine::Whisper,
            Some("tiny.en-q5_1"),
            deleted,
            &only,
            &[],
        ),
        None
    );
}

#[test]
fn a_second_pass_saved_under_its_catalog_name_still_runs() {
    use super::capture_plan::{final_model_choice, meeting_model_setting, set_meeting_model, CapturePlan};
    let installed = vec!["large-v3-turbo-q5_0".to_string(), "tiny.en-q5_1".to_string()];
    for saved in ["whisper-large-v3-turbo-q5_0", "large-v3-turbo-q5_0"] {
        set_meeting_model(Some(saved.into()));
        let chosen = final_model_choice(meeting_model_setting().as_deref(), &installed);
        assert_eq!(
            CapturePlan::meeting_model_for(
                ASREngine::Whisper,
                Some("tiny.en-q5_1"),
                chosen.as_deref(),
                &installed,
                &[],
            ),
            Some((ASREngine::Whisper, "large-v3-turbo-q5_0".to_string())),
            "{saved}"
        );
    }
    set_meeting_model(Some("whisper-tiny-en-q5_1".into()));
    assert_eq!(meeting_model_setting().as_deref(), Some("tiny.en-q5_1"));
    set_meeting_model(Some("live".into()));
    assert_eq!(meeting_model_setting().as_deref(), Some("live"));
    set_meeting_model(None);
}

#[test]
fn the_meeting_model_setting_wins_while_it_is_downloaded() {
    let granite = vec!["granite-speech-5-nc".to_string()];
    let installed = vec![
        "granite-speech-5-nc".to_string(),
        "large-v3-turbo-q5_0".to_string(),
        "tiny.en-q5_1".to_string(),
    ];
    let pick = |engine, model, chosen| {
        super::capture_plan::CapturePlan::meeting_model_for(engine, model, chosen, &installed, &granite)
    };
    // Switching within Whisper or from Granite back to Whisper.
    assert_eq!(
        pick(ASREngine::Whisper, Some("tiny.en-q5_1"), Some("large-v3-turbo-q5_0")),
        Some((ASREngine::Whisper, "large-v3-turbo-q5_0".into()))
    );
    assert_eq!(
        pick(ASREngine::Granite, Some("granite-speech-5-nc"), Some("tiny.en-q5_1")),
        Some((ASREngine::Whisper, "tiny.en-q5_1".into()))
    );
    // No choice falls back to automatic Granite upgrade when installed, else None.
    assert_eq!(
        pick(ASREngine::Whisper, Some("tiny.en-q5_1"), None),
        Some((ASREngine::Granite, "granite-speech-5-nc".into()))
    );
    assert_eq!(
        super::capture_plan::CapturePlan::meeting_model_for(
            ASREngine::Whisper,
            Some("tiny.en-q5_1"),
            None,
            &installed,
            &[],
        ),
        None
    );
}

use super::*;

#[test]
fn incomplete_meeting_event_includes_warning_and_recovery_path() {
    let outcome = RecordingOutcome {
        transcript: "partial speech".into(),
        kind: RecordingKind::Meeting,
        meeting_id: Some(12),
        duration_ms: Some(1000),
        too_short: false,
        history: HistoryOutcome::Skipped,
        warnings: vec!["960 frames were lost".into()],
        recording_path: Some("/tmp/retained-stereo.wav".into()),
        paste_token: None,
        target_window: None,
    };
    let payload = meeting_finished_payload(&Ok(outcome));
    assert_eq!(payload["meeting_id"], 12);
    assert!(payload["error"].as_str().unwrap().contains("960 frames"));
    assert!(payload["error"].as_str().unwrap().contains("retained-stereo.wav"));
    let failed = meeting_finished_payload(&Err("Speaker at 3000–4000 ms failed".into()));
    assert!(failed["meeting_id"].is_null());
    assert!(failed["error"].as_str().unwrap().contains("3000"));
}

#[test]
fn worker_panics_are_reported_or_recovered_after_drain() {
    for capture_panics in [false, true] {
        let (file_tx, file_rx) = crossbeam_channel::unbounded::<Vec<f32>>();
        let (whisper_tx, whisper_rx) = crossbeam_channel::unbounded::<Vec<f32>>();
        let loss = Arc::new(CaptureLoss::default());
        let drained = Arc::new(AtomicBool::new(false));
        let writer_done = drained.clone();
        let handle = RecordingHandle {
            capture_loss: loss.clone(),
            stream: None,
            file_tx,
            whisper_tx,
            writer_thread: std::thread::spawn(move || {
                while file_rx.recv().is_ok() {}
                writer_done.store(true, Ordering::Relaxed);
                Ok(())
            }),
            transcriber_thread: std::thread::spawn(move || {
                while whisper_rx.recv().is_ok() {}
                if !capture_panics {
                    panic!("simulated preview failure");
                }
                None
            }),
            level_stop: Arc::new(AtomicBool::new(false)),
            level_thread: std::thread::spawn(|| {}),
            mode: if capture_panics {
                CaptureMode::Call
            } else {
                CaptureMode::Dictation
            },
            speakers: None,
            dual_channel_stop: None,
            dual_channel_thread: if capture_panics {
                Some(std::thread::spawn(|| panic!("simulated capture failure")))
            } else {
                None
            },
        };
        let result = teardown_recording(handle, 0);
        assert!(drained.load(Ordering::Relaxed));
        if capture_panics {
            assert!(result.unwrap_err().contains("capture thread panicked"));
        } else {
            result.unwrap(); // saved audio permits a final transcription
            assert!(loss.preview_failed.load(Ordering::Relaxed));
        }
    }
}

#[test]
fn dual_channel_tail_is_drained_before_writer_exits() {
    let (file_tx, file_rx) = crossbeam_channel::unbounded::<Vec<f32>>();
    let (whisper_tx, whisper_rx) = crossbeam_channel::unbounded::<Vec<f32>>();
    let written = Arc::new(std::sync::Mutex::new(Vec::<f32>::new()));
    let writer_output = written.clone();
    let level_stop = Arc::new(AtomicBool::new(false));
    // Like the real writer: it stops on the stop signal, then drains what
    // is already queued, so audio sent after the signal would be lost.
    let writer_stop = level_stop.clone();
    let writer_thread = std::thread::spawn(move || -> Result<(), String> {
        loop {
            match file_rx.recv_timeout(std::time::Duration::from_millis(2)) {
                Ok(frames) => writer_output.lock().unwrap().extend(frames),
                Err(crossbeam_channel::RecvTimeoutError::Timeout) if writer_stop.load(Ordering::Relaxed) => break,
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
            }
        }
        while let Ok(frames) = file_rx.try_recv() {
            writer_output.lock().unwrap().extend(frames);
        }
        Ok(())
    });
    let transcriber_thread = std::thread::spawn(move || {
        while whisper_rx.recv().is_ok() {}
        None
    });
    let stop = Arc::new(AtomicBool::new(false));
    let capture_stop = stop.clone();
    let capture_tx = file_tx.clone();
    let capture_thread = std::thread::spawn(move || {
        while !capture_stop.load(Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        // The last flush of a call's two tracks takes a moment.
        std::thread::sleep(std::time::Duration::from_millis(30));
        capture_tx.send(vec![0.25, -0.25]).unwrap();
    });
    let level_thread = std::thread::spawn(|| {});
    teardown_recording(
        RecordingHandle {
            capture_loss: Arc::new(CaptureLoss::default()),
            stream: None,
            file_tx,
            whisper_tx,
            writer_thread,
            transcriber_thread,
            level_stop,
            level_thread,
            mode: CaptureMode::Call,
            speakers: None,
            dual_channel_stop: Some(stop),
            dual_channel_thread: Some(capture_thread),
        },
        0,
    )
    .unwrap();
    assert_eq!(*written.lock().unwrap(), vec![0.25, -0.25]);
}

#[test]
fn recording_writer_failure_reaches_stop_result() {
    let (file_tx, _file_rx) = crossbeam_channel::unbounded::<Vec<f32>>();
    let (whisper_tx, whisper_rx) = crossbeam_channel::unbounded::<Vec<f32>>();
    let writer_thread = std::thread::spawn(|| Err("disk full".to_string()));
    let transcriber_thread = std::thread::spawn(move || {
        while whisper_rx.recv().is_ok() {}
        None
    });
    let handle = RecordingHandle {
        capture_loss: Arc::new(CaptureLoss::default()),
        stream: None,
        file_tx,
        whisper_tx,
        writer_thread,
        transcriber_thread,
        level_stop: Arc::new(AtomicBool::new(false)),
        level_thread: std::thread::spawn(|| {}),
        mode: CaptureMode::Dictation,
        speakers: None,
        dual_channel_stop: None,
        dual_channel_thread: None,
    };
    assert_eq!(teardown_recording(handle, 0).unwrap_err(), "disk full");
}

#[test]
fn vm_writer_panic_reports_failure_after_other_workers_exit() {
    let (file_tx, _file_rx) = crossbeam_channel::unbounded::<Vec<f32>>();
    let (whisper_tx, whisper_rx) = crossbeam_channel::unbounded::<Vec<f32>>();
    let finished = Arc::new(AtomicBool::new(false));
    let worker_finished = finished.clone();
    let handle = RecordingHandle {
        capture_loss: Arc::new(CaptureLoss::default()),
        stream: None,
        file_tx,
        whisper_tx,
        writer_thread: std::thread::spawn(|| -> Result<(), String> { panic!("simulated write failure") }),
        transcriber_thread: std::thread::spawn(move || {
            while whisper_rx.recv().is_ok() {}
            worker_finished.store(true, Ordering::SeqCst);
            None
        }),
        level_stop: Arc::new(AtomicBool::new(false)),
        level_thread: std::thread::spawn(|| {}),
        mode: CaptureMode::Dictation,
        speakers: None,
        dual_channel_stop: None,
        dual_channel_thread: None,
    };
    let err = teardown_recording(handle, 0).unwrap_err();
    assert!(err.contains("Recording writer panicked"), "{err}");
    assert!(finished.load(Ordering::SeqCst));
}

#[test]
fn append_transcript_with_word_overlap_removes_duplicate_boundary_words() {
    let mut transcript = "this is a final chunk boundary".to_string();

    append_transcript_with_word_overlap(&mut transcript, "chunk, boundary with punctuation handled");

    assert_eq!(transcript, "this is a final chunk boundary with punctuation handled");
}

#[test]
fn overlapping_audio_keeps_cut_words_and_removes_the_artificial_full_stop() {
    let ranges = overlapping_audio_ranges(16_000 * 61, 16_000 * 30);
    assert_eq!(ranges, [(0, 480000), (448000, 928000), (896000, 976000)]);
    let mut text = "Our evidence in the.".to_string();
    append_transcript_with_word_overlap(&mut text, "in the weeks leading up to this decision.");
    assert_eq!(text, "Our evidence in the weeks leading up to this decision.");
}

#[test]
fn a_one_word_seam_keeps_the_earlier_windows_capitalization() {
    // A pause leaves one word in the overlap; the later window starts on it
    // and capitalizes it, but only its punctuation belongs at the seam.
    let mut text = "and then we left".to_string();
    append_transcript_with_word_overlap(&mut text, "Left. After that we went home.");
    assert_eq!(text, "and then we left. After that we went home.");
    let mut text = "we should meet at.".to_string();
    append_transcript_with_word_overlap(&mut text, "At noon on Friday.");
    assert_eq!(text, "we should meet at noon on Friday.");
}

#[test]
#[ignore = "Requires installed Cohere Transcribe 2 Nano; checks real speech across decode boundaries."]
fn installed_cohere_keeps_words_across_dictation_and_file_chunk_boundaries() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../taurscribe-runtime/samples");
    let mut speech = Vec::new();
    for name in ["jfk.wav", "otherjack.wav"] {
        let (audio, rate) = crate::audio::audio_decode::decode_audio_mono_f32(&root.join(name)).unwrap();
        speech.extend(audio_preprocess::resample_mono_to_16k(&audio, rate).unwrap());
    }
    let mut cohere = crate::speech::gguf_asr::GgufAsrManager::cohere();
    cohere.initialize(Some("cohere-transcribe-2.0-nano"), false).unwrap();
    // These three offsets cut "leading" / "weeks" in an old 15 s preview.
    for lead_ms in [100, 400, 500] {
        let mut pcm = vec![0.0; lead_ms * 16];
        pcm.extend_from_slice(&speech);
        audio_preprocess::preprocess_assembled_speech_16k(&mut pcm);
        let text =
            transcribe_final_pass_chunks(&pcm, None, |chunk| cohere.transcribe_chunk(chunk, 16000, None)).unwrap();
        eprintln!("Cohere final ({lead_ms} ms lead): {text}");
        assert!(text.to_lowercase().contains("weeks leading"), "{text}");
    }
    // The file path uses the same bounded, overlapping ranges and merger.
    let mut pcm = speech.repeat(2);
    audio_preprocess::preprocess_assembled_speech_16k(&mut pcm);
    let text = transcribe_final_pass_chunks(&pcm, None, |chunk| cohere.transcribe_chunk(chunk, 16000, None)).unwrap();
    eprintln!("Cohere overlapping file: {text}");
    assert_eq!(text.to_lowercase().matches("weeks leading").count(), 2, "{text}");
    assert!(!text.to_lowercase().contains("country. our. evidence"), "{text}");
    cohere.unload();
}

#[test]
fn failed_meeting_processing_keeps_only_the_original_recovery_audio() {
    let root = std::env::temp_dir().join(format!("failed-meeting-copy-{}", rand::random::<u64>()));
    let meetings = root.join("meetings");
    std::fs::create_dir_all(meetings.join("audio")).unwrap();
    std::fs::create_dir_all(meetings.join("snippets")).unwrap();
    let source = root.join("meeting_capture.wav");
    // A malformed capture fails after the preservation copy, before any
    // speaker/model lookup. The source and its recovery marker must survive.
    std::fs::write(&source, b"invalid WAV").unwrap();
    crate::library::recording_recovery::mark_recording_kind(&source, "call").unwrap();
    let conn = crate::app::test_support::meetings_db();
    let whisper = Arc::new(Mutex::new(crate::speech::whisper::WhisperManager::new()));
    let error = super::capture_plan::process_meeting_at(
        &meetings,
        &conn,
        super::capture_plan::RecordedMeeting {
            in_person: false,
            speakers: None,
            recording_path: source.to_str(),
            final_text: "live text",
            meeting_info: None,
            active_engine: ASREngine::Whisper,
            whisper_arc: &whisper,
            gguf: None,
            transcription_model: None,
        },
    )
    .unwrap_err();
    assert!(error.contains(source.to_str().unwrap()), "{error}");
    assert_eq!(std::fs::read_dir(meetings.join("audio")).unwrap().count(), 0);
    assert_eq!(std::fs::read(&source).unwrap(), b"invalid WAV");
    assert!(crate::library::recording_recovery::open_marker(&source).exists());
    crate::library::recording_recovery::clear_recording_open(&source);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_abandoned_call_is_deleted_and_no_longer_live() {
    let root = std::env::temp_dir().join(format!("abandoned-call-{}", rand::random::<u64>()));
    std::fs::create_dir_all(&root).unwrap();
    let source = root.join("meeting_abandoned.wav");
    std::fs::write(&source, b"capture").unwrap();
    crate::library::recording_recovery::mark_recording_kind(&source, "call").unwrap();
    let finish = super::capture_plan::CapturePlan::resolve(CaptureMode::Call, None, None).finish();
    assert!(finish.discard_abandoned_call(true, source.to_str()));
    assert!(!source.exists());
    assert!(!crate::library::recording_recovery::open_marker(&source).exists());
    assert!(
        !crate::library::recording_recovery::is_live(&source),
        "the discarded call stayed registered as live"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn window_seams_do_not_repeat_words_when_an_edge_word_is_cut() {
    // The next window starts inside "tomorrow": its first word is a fragment.
    let mut t = "we should meet tomorrow at noon".to_string();
    append_transcript_with_word_overlap(&mut t, "orrow at noon and then lunch");
    assert_eq!(t, "we should meet tomorrow at noon and then lunch");
    // The previous window ended inside "tomorrow"; the next one, starting
    // two seconds earlier, heard it whole.
    let mut t = "we should meet tomorr".to_string();
    append_transcript_with_word_overlap(&mut t, "should meet tomorrow at noon and then lunch");
    assert_eq!(t, "we should meet tomorrow at noon and then lunch");
    // A lone repeated word across the seam is not taken as overlap after a skip.
    let mut t = "she said no".to_string();
    append_transcript_with_word_overlap(&mut t, "well no way");
    assert_eq!(t, "she said no well no way");
}

#[test]
fn text_without_spaces_is_joined_by_its_characters() {
    for (first, second, expected) in [
        (
            "今日はいい天気ですね散歩に",
            "散歩に行きましょう",
            "今日はいい天気ですね散歩に行きましょう",
        ),
        // The first window ended its last sentence too soon.
        (
            "今日はいい天気ですね。散歩に。",
            "散歩に行きましょう。",
            "今日はいい天気ですね。散歩に行きましょう。",
        ),
        // Cut off inside a word at both edges.
        (
            "明日の会議は三時からでつ",
            "あ会議は三時からですよね",
            "明日の会議は三時からですよね",
        ),
        // Nothing shared: no space either.
        (
            "今日はいい天気ですね。",
            "明日は雨です。",
            "今日はいい天気ですね。明日は雨です。",
        ),
        // One character in common is chance.
        ("これは本", "本当ですか", "これは本本当ですか"),
        ("สวัสดีครับ", "ครับผม", "สวัสดีครับผม"),
        // Korean and English have spaces.
        ("안녕하세요 오늘은", "오늘은 회의가", "안녕하세요 오늘은 회의가"),
        ("we use 東京", "tokyo office", "we use 東京 tokyo office"),
    ] {
        let mut text = first.to_string();
        append_transcript_with_word_overlap(&mut text, second);
        assert_eq!(text, expected);
    }
}

#[test]
fn append_transcript_with_word_overlap_keeps_non_overlapping_text() {
    let mut transcript = "first sentence".to_string();

    append_transcript_with_word_overlap(&mut transcript, "second sentence");

    assert_eq!(transcript, "first sentence second sentence");
}

#[test]
fn append_transcript_with_word_overlap_keeps_c_plus_plus_and_c_sharp_apart() {
    let mut transcript = "we use C++".to_string();
    append_transcript_with_word_overlap(&mut transcript, "C# for interop");
    assert_eq!(transcript, "we use C++ C# for interop");
}

/// A 16 kHz mono WAV of `ms` milliseconds in the temp dir.
fn temp_wav(name: &str, ms: u32) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("taurscribe-outcome-{name}-{}.wav", std::process::id()));
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: 16_000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w = hound::WavWriter::create(&path, spec).unwrap();
    for _ in 0..(16 * ms) {
        w.write_sample(0i16).unwrap();
    }
    w.finalize().unwrap();
    path
}

fn finish_dictation(
    path: &std::path::Path,
    transcript: &str,
    keep_recording: bool,
    save: impl FnOnce(&str, &str, Option<i64>, Option<i64>, Option<&str>) -> Result<i64, String>,
) -> RecordingOutcome {
    finish_dictation_with_warnings(path, transcript, keep_recording, Vec::new(), save)
}

fn finish_dictation_with_warnings(
    path: &std::path::Path,
    transcript: &str,
    keep_recording: bool,
    warnings: Vec<String>,
    save: impl FnOnce(&str, &str, Option<i64>, Option<i64>, Option<&str>) -> Result<i64, String>,
) -> RecordingOutcome {
    let whisper = Arc::new(std::sync::Mutex::new(crate::speech::whisper::WhisperManager::new()));
    let finishing = Finishing {
        warnings,
        kind: RecordingKind::Dictation,
        finish: super::capture_plan::CapturePlan::resolve(CaptureMode::Dictation, None, None).finish(),
        meeting_info: None,
        path: path.to_str(),
        active_engine: ASREngine::Granite,
        whisper_arc: &whisper,
        gguf: None,
        model_id: Some("granite-speech-5-nc".into()),
        duration_ms: wav_duration(path),
        started: std::time::Instant::now(),
    };
    finishing
        .conclude_with(transcript.into(), keep_recording, save)
        .unwrap()
}

#[test]
fn capture_loss_retains_audio_even_after_history_is_saved() {
    let path = temp_wav("capture-loss", 1500);
    let outcome = finish_dictation_with_warnings(
        &path,
        "partial text",
        false,
        vec!["960 frames could not be written".into()],
        |_, _, _, _, _| Ok(9),
    );
    assert_eq!(outcome.history, HistoryOutcome::Saved { id: 9 });
    assert_eq!(outcome.recording_path.as_deref(), path.to_str());
    assert_eq!(outcome.warnings.len(), 1);
    assert!(path.exists());
    let diagnostics = path.with_extension("warnings.json");
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(&diagnostics).unwrap()).unwrap();
    assert_eq!(saved["warnings"][0], "960 frames could not be written");
    assert_eq!(saved["recording_path"], path.to_str().unwrap());
    std::fs::remove_file(diagnostics).unwrap();
    std::fs::remove_file(path).unwrap();
}

#[test]
fn a_dictation_is_saved_before_its_recording_is_deleted() {
    let path = temp_wav("saved", 1_500);
    let mut seen = None;
    let o = finish_dictation(&path, "hello there", false, |text, engine, duration, _, model| {
        // The recording still exists while the transcript is being saved.
        assert!(path.exists());
        seen = Some((
            text.to_string(),
            engine.to_string(),
            duration,
            model.map(str::to_string),
        ));
        Ok(42)
    });
    assert_eq!(o.history, HistoryOutcome::Saved { id: 42 });
    assert_eq!(
        (o.kind, o.duration_ms, o.too_short),
        (RecordingKind::Dictation, Some(1_500), false)
    );
    assert_eq!(
        seen,
        Some((
            "hello there".into(),
            "granite".into(),
            Some(1_500),
            Some("granite-speech-5-nc".into())
        ))
    );
    assert!(!path.exists());
}

#[test]
fn a_dictation_that_cannot_be_saved_keeps_its_recording() {
    let path = temp_wav("unsaved", 1_000);
    let o = finish_dictation(&path, "hello there", false, |_, _, _, _, _| {
        Err("database or disk is full".into())
    });
    assert_eq!(
        o.history,
        HistoryOutcome::NotSaved {
            error: "database or disk is full".into(),
            recording_path: path.to_str().map(String::from)
        }
    );
    assert_eq!(o.transcript, "hello there");
    assert!(path.exists());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn a_failed_transcription_is_saved_with_its_audio_for_a_retry() {
    let path = temp_wav("failed", 3_000);
    let mut saved_text = None;
    let o = finish_dictation_with_warnings(
        &path,
        "",
        true,
        vec!["Final transcription failed; live text may be incomplete: decoder error".into()],
        |text, _, _, _, _| {
            // History copies the audio while the recording still exists.
            assert!(path.exists());
            saved_text = Some(text.to_string());
            Ok(7)
        },
    );
    assert_eq!(o.history, HistoryOutcome::Saved { id: 7 });
    assert_eq!(saved_text.as_deref(), Some(""));
    let _ = std::fs::remove_file(path.with_extension("warnings.json"));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn too_short_and_silent_dictations_are_not_saved() {
    // Duration comes from the audio captured, not from how long Stop took.
    let short = temp_wav("short", MIN_DICTATION_MS as u32 - 50);
    let o = finish_dictation(&short, "hi", false, |_, _, _, _, _| {
        panic!("a too-short dictation was saved")
    });
    assert_eq!((o.too_short, o.history), (true, HistoryOutcome::Skipped));
    assert!(!short.exists());

    let silent = temp_wav("silent", 2_000);
    let o = finish_dictation(&silent, "  ", false, |_, _, _, _, _| {
        panic!("an empty dictation was saved")
    });
    assert_eq!((o.too_short, o.history), (false, HistoryOutcome::Skipped));
}

#[test]
fn a_dictation_whose_final_pass_failed_keeps_its_recording() {
    let path = temp_wav("fallback", 1_000);
    let o = finish_dictation(&path, "live words", true, |_, _, _, _, _| Ok(7));
    assert_eq!(o.history, HistoryOutcome::Saved { id: 7 });
    assert!(path.exists());
    let _ = std::fs::remove_file(&path);
}

fn meeting_for_saving<M>(at_start: Option<M>, at_stop: Option<M>, meeting: bool) -> Option<M> {
    let mode = if meeting {
        CaptureMode::Call
    } else {
        CaptureMode::Dictation
    };
    super::capture_plan::CapturePlan::resolve(mode, None, None)
        .finish()
        .meeting_for_saving(at_start, at_stop)
}

#[test]
fn stopped_recording_keeps_the_meeting_it_started_in() {
    // Left the call before pressing Stop: still that call, not "Direct Audio".
    assert_eq!(meeting_for_saving(Some("standup"), None, true), Some("standup"));
    // Switched calls: the recording belongs to the first one.
    assert_eq!(meeting_for_saving(Some("standup"), Some("1:1"), true), Some("standup"));
    // Meeting recording started before the call was detected.
    assert_eq!(meeting_for_saving(None, Some("1:1"), true), Some("1:1"));
    // A dictation is not turned into a meeting by a call, whether it was
    // already running when the dictation started or started later.
    assert_eq!(meeting_for_saving(None, Some("1:1"), false), None);
    assert_eq!(meeting_for_saving(Some("standup"), None, false), None);
    assert_eq!(meeting_for_saving(Some("standup"), Some("1:1"), false), None);
}

#[test]
fn the_waveform_rests_flat_in_a_quiet_room_and_moves_for_speech() {
    let mut meter = LevelMeter::default();
    // Ten seconds of room noise: the bars sit at zero.
    for _ in 0..200 {
        assert_eq!(meter.level(0.002, 0.05), 0.0);
    }
    // Normal speech fills most of the bars, quiet speech still shows.
    assert!(meter.level(0.05, 0.05) > 0.6);
    assert!(meter.level(0.01, 0.05) > 0.1);
    // Back to silence: flat again at once.
    assert_eq!(meter.level(0.002, 0.05), 0.0);
    // Three seconds of continuous speech does not swallow itself.
    for _ in 0..60 {
        meter.level(0.05, 0.05);
    }
    assert!(meter.level(0.05, 0.05) > 0.4);
}

#[test]
fn digital_silence_does_not_make_room_noise_fill_the_waveform() {
    let mut meter = LevelMeter::default();
    for _ in 0..200 {
        assert_eq!(meter.level(0.0, 0.05), 0.0);
    }
    assert_eq!(meter.level(0.002, 0.05), 0.0);
    let quiet_word = meter.level(0.015, 0.05);
    let loud_word = meter.level(0.06, 0.05);
    assert!(quiet_word > 0.1 && quiet_word < loud_word);
    assert!(loud_word < 1.0);
    assert_eq!(meter.level(0.002, 0.05), 0.0);
}

#[test]
fn live_chunk_lengths_per_engine() {
    assert_eq!(live_chunk_samples(ASREngine::Cohere, 16_000), 16_000 * 20);
    assert_eq!(live_chunk_samples(ASREngine::Granite, 16_000), 16_000 * 20);
    assert_eq!(live_chunk_samples(ASREngine::Whisper, 48_000), 48_000 * 6);
}

#[test]
fn granite_and_cohere_live_text_cuts_at_pauses_within_twenty_seconds() {
    assert!(cuts_at_pauses(ASREngine::Cohere) && cuts_at_pauses(ASREngine::Granite));
    assert!(!cuts_at_pauses(ASREngine::Whisper));
    assert_eq!(live_chunk_samples(ASREngine::Cohere, 16_000), 20 * 16_000);
}

#[test]
fn whisper_final_pass_leaves_whisper_unlocked_during_load_and_vad() {
    let whisper = Arc::new(Mutex::new(()));
    let (load_entered_tx, load_entered_rx) = std::sync::mpsc::channel();
    let (load_go_tx, load_go_rx) = std::sync::mpsc::channel();
    let (vad_entered_tx, vad_entered_rx) = std::sync::mpsc::channel();
    let (vad_go_tx, vad_go_rx) = std::sync::mpsc::channel();
    let whisper_worker = whisper.clone();
    let whisper_in_transcribe = whisper.clone();
    let worker = std::thread::spawn(move || {
        whisper_final_pass_with(
            &whisper_worker,
            None,
            move || {
                load_entered_tx.send(()).unwrap();
                load_go_rx.recv().unwrap();
                Ok(vec![0.1; 1600])
            },
            move |_, _, _| {
                vad_entered_tx.send(()).unwrap();
                vad_go_rx.recv().unwrap();
                Ok(vec![(0.0, 0.1)])
            },
            move |_, _| {
                assert!(
                    whisper_in_transcribe.try_lock().is_err(),
                    "Whisper lock must be held during transcription"
                );
                Ok("decoded".to_string())
            },
        )
    });

    load_entered_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("worker reached load_audio");
    {
        let _guard = whisper.try_lock().expect("Whisper must stay unlocked during WAV load");
    }
    load_go_tx.send(()).unwrap();

    vad_entered_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("worker reached VAD");
    {
        let _guard = whisper.try_lock().expect("Whisper must stay unlocked during VAD");
    }
    vad_go_tx.send(()).unwrap();

    assert_eq!(worker.join().unwrap().unwrap(), "decoded");
}
