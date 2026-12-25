use super::*;

#[test]
fn speaker_model_follows_storage_moves_and_drive_reconnection() {
    let root = std::env::temp_dir().join(format!("speaker-storage-{}", rand::random::<u64>()));
    std::fs::create_dir_all(&root).unwrap();
    let old = root.join("old.onnx");
    let new = root.join("new.onnx");
    std::fs::write(&old, b"model").unwrap();
    let engine = Mutex::new(SpeakerEmbeddingEngine::new());
    refresh_model_path(&engine, Some(old.clone()));
    assert!(engine.lock().unwrap().uses_neural_model());
    engine.lock().unwrap().session_stamp = Some((5, None));
    std::fs::rename(&old, &new).unwrap();
    refresh_model_path(&engine, Some(new.clone()));
    assert!(engine.lock().unwrap().uses_neural_model());
    assert_eq!(engine.lock().unwrap().session_stamp, None);
    refresh_model_path(&engine, None);
    assert!(!engine.lock().unwrap().uses_neural_model());
    refresh_model_path(&engine, Some(new));
    assert!(engine.lock().unwrap().uses_neural_model());
    std::fs::remove_dir_all(root).unwrap();
}

fn person(id: &str, embedding: Vec<f32>) -> VaultSpeakerEmbedding {
    VaultSpeakerEmbedding {
        speaker_id: id.into(),
        display_name: id.into(),
        embedding,
        snippet_path: None,
    }
}

#[test]
fn speaker_matching_rejects_empty_zero_mismatched_and_nonfinite_embeddings() {
    let vault = [person("valid", vec![1.0, 0.0])];
    for query in [
        vec![],
        vec![0.0, 0.0],
        vec![1.0],
        vec![f32::NAN, 0.0],
        vec![f32::INFINITY, 0.0],
    ] {
        assert!(match_speaker_against_vault(&query, &vault, 0.6).is_none());
    }
    for invalid in [
        vec![],
        vec![0.0, 0.0],
        vec![1.0],
        vec![f32::NAN, 0.0],
        vec![f32::INFINITY, 0.0],
    ] {
        assert!(match_speaker_against_vault(&[1.0, 0.0], &[person("invalid", invalid)], 0.6).is_none());
    }
}

#[test]
fn speaker_match_is_scale_invariant_and_never_accepts_opposite_direction() {
    let vault = [person("caller", vec![3.0, 4.0])];
    for scale in [0.001, 1.0, 100.0] {
        let found = match_speaker_against_vault(&[3.0 * scale, 4.0 * scale], &vault, 0.6).unwrap();
        assert_eq!(found.0, "caller");
        assert!((found.2 - 1.0).abs() < 0.00001);
    }
    assert!(match_speaker_against_vault(&[-3.0, -4.0], &vault, 0.6).is_none());
}

#[test]
fn speaker_matching_selects_best_voice_independent_of_vault_order() {
    let query = [1.0, 0.0];
    let first = person("weaker", vec![0.8, 0.6]);
    let second = person("stronger", vec![1.0, 0.0]);
    for vault in [vec![first.clone(), second.clone()], vec![second.clone(), first.clone()]] {
        assert_eq!(match_speaker_against_vault(&query, &vault, 0.6).unwrap().0, "stronger");
    }
    assert!(match_speaker_against_vault(&query, &[], 0.6).is_none());
}

#[test]
fn deleted_speaker_model_clears_neural_status_and_uses_unmatched_fallback() {
    let path = std::env::temp_dir().join(format!("missing-speaker-model-{}.onnx", rand::random::<u64>()));
    let mut engine = SpeakerEmbeddingEngine::new();
    engine.set_model_path(path);
    assert!(!engine.uses_neural_model());
    let fallback = engine.compute_embedding(&vec![0.1; 16000], 16000).unwrap();
    assert_eq!(fallback.len(), SPEAKER_EMBEDDING_DIM);
    assert!(fallback.iter().all(|x| x.is_finite()));
    assert!(match_speaker_against_vault(&fallback, &[person("neural", vec![0.1; 512])], 0.6).is_none());
}

#[test]
fn broken_installed_speaker_model_cannot_silently_become_a_trusted_voiceprint() {
    let path = std::env::temp_dir().join(format!("broken-speaker-model-{}.onnx", rand::random::<u64>()));
    std::fs::write(&path, b"invalid ONNX model").unwrap();
    let mut engine = SpeakerEmbeddingEngine::new();
    engine.set_model_path(path.clone());
    assert!(engine.uses_neural_model());
    let result = engine.compute_embedding(&vec![0.1; 16000], 16000);
    std::fs::remove_file(path).unwrap();
    assert!(
        result.is_err(),
        "an installed but failed neural model must not return acoustic fallback as a neural voiceprint"
    );
}

#[test]
fn truncated_voice_sample_is_rejected_instead_of_enrolling_partial_audio() {
    let path = std::env::temp_dir().join(format!("truncated-voice-{}.wav", rand::random::<u64>()));
    let mut w = hound::WavWriter::create(
        &path,
        hound::WavSpec {
            channels: 1,
            sample_rate: 16000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )
    .unwrap();
    for i in 0..96000 {
        w.write_sample((i as f32 * 0.05).sin() * 0.2).unwrap();
    }
    w.finalize().unwrap();
    let len = std::fs::metadata(&path).unwrap().len();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(len - 4)
        .unwrap();
    let result = embedding_from_wav(&path.to_string_lossy());
    std::fs::remove_file(path).unwrap();
    assert!(
        result.is_none(),
        "corrupt samples must not be silently skipped before enrollment"
    );
}

#[test]
fn nonfinite_voice_sample_is_rejected_before_model_inference() {
    let path = std::env::temp_dir().join(format!("nonfinite-voice-{}.wav", rand::random::<u64>()));
    let mut w = hound::WavWriter::create(
        &path,
        hound::WavSpec {
            channels: 1,
            sample_rate: 16000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )
    .unwrap();
    for _ in 0..96000 {
        w.write_sample(f32::NAN).unwrap();
    }
    w.finalize().unwrap();
    let result = embedding_from_wav(&path.to_string_lossy());
    std::fs::remove_file(path).unwrap();
    assert!(
        result.is_none(),
        "nonfinite input must never enter voiceprint enrollment"
    );
}

#[test]
fn test_campplus_frame_count_trims_to_whole_blocks() {
    assert_eq!(campplus_frame_count(100), 100);
    assert_eq!(campplus_frame_count(1998), 1998);
    assert_eq!(campplus_frame_count(1997), 1798);
    assert_eq!(campplus_frame_count(2217), 2198);
}

#[test]
fn test_mel_filterbank_dimensions() {
    let fb = create_80_mel_filterbank();
    assert_eq!(fb.shape(), &[80, SPEAKER_N_FFT / 2 + 1]);
}

#[test]
fn test_fbank_extraction_synthetic_audio() {
    let sample_rate = 16000;
    let mut audio = vec![0.0f32; 16000]; // 1 second of audio
    for (i, x) in audio.iter_mut().enumerate() {
        *x = (2.0 * std::f32::consts::PI * 440.0 * (i as f32 / sample_rate as f32)).sin() * 0.5;
    }

    let fbank = extract_80_fbank(&audio, sample_rate);
    assert!(fbank.shape()[0] > 0);
    assert_eq!(fbank.shape()[1], 80);
}

#[test]
fn test_cosine_similarity_identity_and_orthogonality() {
    let mut v1 = vec![1.0f32; 192];
    normalize_l2(&mut v1);

    let v1_clone = v1.clone();
    let sim_self = cosine_similarity(&v1, &v1_clone);
    assert!((sim_self - 1.0).abs() < 1e-5);

    let mut v2 = vec![0.0f32; 192];
    v2[0] = 1.0;
    let mut v3 = vec![0.0f32; 192];
    v3[1] = 1.0;
    let sim_ortho = cosine_similarity(&v2, &v3);
    assert!((sim_ortho - 0.0).abs() < 1e-5);
}

#[test]
fn test_match_threshold_default_and_clamp() {
    assert_eq!(f32::from_bits(0x3F19_999A), DEFAULT_MATCH_THRESHOLD);
    assert_eq!(set_match_threshold(0.2), 0.45);
    assert_eq!(set_match_threshold(f32::NAN), DEFAULT_MATCH_THRESHOLD);
    assert_eq!(match_threshold(), DEFAULT_MATCH_THRESHOLD);
}

#[test]
fn test_match_speaker_against_vault() {
    let mut emb_sarah = vec![0.0f32; 192];
    emb_sarah[0] = 0.8;
    emb_sarah[1] = 0.6;
    normalize_l2(&mut emb_sarah);

    let mut emb_alex = vec![0.0f32; 192];
    emb_alex[10] = 1.0;
    normalize_l2(&mut emb_alex);

    let vault = vec![
        VaultSpeakerEmbedding {
            speaker_id: "spk_sarah_1".to_string(),
            display_name: "Sarah Connor".to_string(),
            embedding: emb_sarah.clone(),
            snippet_path: None,
        },
        VaultSpeakerEmbedding {
            speaker_id: "spk_alex_2".to_string(),
            display_name: "Alex Chen".to_string(),
            embedding: emb_alex.clone(),
            snippet_path: None,
        },
    ];

    // Slightly perturbed Sarah vector
    let mut query = emb_sarah.clone();
    query[0] += 0.05;
    normalize_l2(&mut query);

    let matched = match_speaker_against_vault(&query, &vault, 0.82);
    assert!(matched.is_some());
    let (id, name, sim) = matched.unwrap();
    assert_eq!(id, "spk_sarah_1");
    assert_eq!(name, "Sarah Connor");
    assert!(sim > 0.95);
}
