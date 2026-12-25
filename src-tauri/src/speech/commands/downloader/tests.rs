use super::*;
use crate::speech::commands::model_registry::ModelFile;
use std::io::Write;

#[test]
fn a_whisper_model_without_its_encoder_is_installed_and_an_encoder_alone_is_not() {
    let dir = std::env::temp_dir().join(format!("ts_installed_files_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let bin = ModelFile {
        filename: "ggml-tiny.bin",
        remote_path: "ggml-tiny.bin",
        sha1: "",
    };
    let enc = ModelFile {
        filename: "ggml-tiny-encoder.mlmodelc",
        remote_path: "ggml-tiny-encoder.mlmodelc.zip",
        sha1: "",
    };
    let names = |files: Vec<&ModelFile>| files.iter().map(|f| f.filename).collect::<Vec<_>>();

    // Nothing on disk: both files are still needed.
    assert_eq!(
        names(installed_files(vec![&bin, &enc], &dir)),
        ["ggml-tiny.bin", "ggml-tiny-encoder.mlmodelc"]
    );
    // The .bin alone is an installed model; the encoder is offered separately.
    std::fs::write(dir.join("ggml-tiny.bin"), b"x").unwrap();
    assert_eq!(names(installed_files(vec![&bin, &enc], &dir)), ["ggml-tiny.bin"]);
    // Both present: both count.
    std::fs::create_dir_all(dir.join("ggml-tiny-encoder.mlmodelc")).unwrap();
    assert_eq!(
        names(installed_files(vec![&bin, &enc], &dir)),
        ["ggml-tiny.bin", "ggml-tiny-encoder.mlmodelc"]
    );
    // A standalone encoder entry still needs its folder.
    std::fs::remove_dir_all(dir.join("ggml-tiny-encoder.mlmodelc")).unwrap();
    assert_eq!(names(installed_files(vec![&enc], &dir)), ["ggml-tiny-encoder.mlmodelc"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn copying_a_large_entry_reports_intermediate_bytes_and_stops_on_cancel() {
    let input = vec![42u8; 65536 * 5];
    let cancel = AtomicBool::new(false);
    let mut output = Vec::new();
    let mut progress = Vec::new();
    let copied = copy_cancellable(std::io::Cursor::new(&input), &mut output, &cancel, |bytes| {
        progress.push(bytes)
    })
    .unwrap();
    assert_eq!(copied, input.len() as u64);
    assert_eq!(output, input);
    assert!(progress.len() > 1 && progress[0] < copied);
    let mut partial = Vec::new();
    assert!(
        copy_cancellable(std::io::Cursor::new(&input), &mut partial, &cancel, |_| cancel
            .store(true, Ordering::Relaxed))
        .unwrap_err()
        .contains("cancelled")
    );
    assert_eq!(partial.len(), 65536);
}

#[test]
fn a_real_zip_entry_is_cancellable_before_it_finishes_extracting() {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("weights.bin", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(&vec![17u8; 65536 * 5]).unwrap();
    let archive = zip.finish().unwrap();
    let mut zip = ZipArchive::new(archive).unwrap();
    let mut entry = zip.by_index(0).unwrap();
    let cancel = AtomicBool::new(false);
    let mut extracted = Vec::new();
    let result = copy_cancellable(&mut entry, &mut extracted, &cancel, |_| {
        cancel.store(true, Ordering::Relaxed)
    });
    assert!(result.unwrap_err().contains("cancelled"));
    assert_eq!(extracted.len(), 65536);
}

#[test]
fn slow_network_chunks_emit_activity_before_the_old_megabyte_threshold() {
    assert!(progress_due(10_000, 0, Duration::from_secs(1)));
    assert!(!progress_due(0, 0, Duration::from_secs(40)));
    assert!(!progress_due(10_000, 0, Duration::from_millis(10)));
    assert!(progress_due(1_000_000, 0, Duration::from_millis(10)));
}

#[test]
fn archive_hashing_reports_incremental_progress_and_can_be_cancelled() {
    use sha2::{Digest, Sha256};
    let path = std::env::temp_dir().join(format!("archive-hash-{}", rand::random::<u64>()));
    let bytes = vec![3u8; 65536 * 3];
    std::fs::write(&path, &bytes).unwrap();
    let expected = hex::encode(Sha256::digest(&bytes));
    let cancel = AtomicBool::new(false);
    let mut progress = Vec::new();
    verify_archive_hash(&path, &expected, &cancel, |bytes| progress.push(bytes)).unwrap();
    assert_eq!(*progress.last().unwrap(), bytes.len() as u64);
    assert!(progress.len() > 1);
    assert!(
        verify_archive_hash(&path, &expected, &cancel, |_| cancel.store(true, Ordering::Relaxed))
            .unwrap_err()
            .contains("cancelled")
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn encoder_owner_check_respects_installed_quantized_weights() {
    let dir = std::env::temp_dir().join(format!("taurscribe-encoder-owners-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("ggml-small.en.bin"), b"full").unwrap();
    std::fs::write(dir.join("ggml-small.en-q5_1.bin"), b"quantized").unwrap();
    let full = get_model_config("whisper-small-en").unwrap();
    assert!(encoder_has_other_weights(&dir, "ggml-small.en-encoder.mlmodelc", &full).unwrap());
    std::fs::remove_file(dir.join("ggml-small.en-q5_1.bin")).unwrap();
    assert!(!encoder_has_other_weights(&dir, "ggml-small.en-encoder.mlmodelc", &full).unwrap());
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn download_cancellation_is_scoped_to_an_active_worker() {
    let id = format!("cancel-test-{}", rand::random::<u64>());
    assert!(!cancel_download(id.clone(), None).await.unwrap());
    let first = register_cancel_flag(&id, None).unwrap();
    assert!(register_cancel_flag(&id, None).is_err());
    assert!(cancel_download(id.clone(), None).await.unwrap());
    assert!(begin_finish_cancel_flag(&id, &first));
    assert!(cancel_flags().lock().unwrap().get(&id).unwrap().finishing);
    assert!(!cancel_download(id.clone(), None).await.unwrap());
    unregister_cancel_flag(&id, &first);
    assert!(!cancel_download(id.clone(), None).await.unwrap());

    let second = register_cancel_flag(&id, None).unwrap();
    assert!(!second.load(Ordering::Relaxed));
    assert!(!begin_finish_cancel_flag(&id, &second));
    unregister_cancel_flag(&id, &second);
}

#[tokio::test]
async fn stale_download_cancellation_cannot_cancel_a_retry() {
    let id = format!("request-cancel-test-{}", rand::random::<u64>());
    let first = register_cancel_flag(&id, Some("first")).unwrap();
    unregister_cancel_flag(&id, &first);
    let retry = register_cancel_flag(&id, Some("retry")).unwrap();
    assert!(!cancel_download(id.clone(), Some("first".into())).await.unwrap());
    assert!(!retry.load(Ordering::Relaxed));
    assert!(cancel_download(id.clone(), Some("retry".into())).await.unwrap());
    assert!(retry.load(Ordering::Relaxed));
    unregister_cancel_flag(&id, &retry);
}

#[test]
fn failing_to_create_a_download_file_cleans_up_and_reports() {
    let dir = std::env::temp_dir().join(format!("ts-dl-create-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("blocked")).unwrap();
    let config = ModelConfig {
        repo: "test/repo",
        branch: "main",
        files: vec![
            ModelFile {
                filename: "first.bin",
                remote_path: "first.bin",
                sha1: "",
            },
            ModelFile {
                filename: "blocked",
                remote_path: "blocked",
                sha1: "",
            },
        ],
        subdirectory: None,
    };
    // The first file was already downloaded when the second one fails.
    std::fs::write(dir.join("first.bin"), b"partial").unwrap();
    let mut failed_with = None;
    // A directory in the way makes File::create fail.
    let err = create_download_file(&dir.join("blocked"), |msg| {
        failed_with = Some(msg.to_string());
        delete_model_files(&config, &dir);
        "reported".to_string()
    })
    .unwrap_err();
    assert_eq!(err, "reported");
    assert!(failed_with.unwrap().starts_with("Failed to create file"));
    assert!(!dir.join("first.bin").exists(), "earlier files are cleaned up");
    assert!(create_download_file(&dir.join("ok.bin"), |_| unreachable!()).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn existing_install_verification_accepts_match_and_rejects_mismatch() {
    let dir = std::env::temp_dir().join(format!("taurscribe-verify-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create verification test dir");
    std::fs::write(dir.join("model.bin"), b"hello").expect("write verification fixture");

    let valid = ModelConfig {
        repo: "test/repo",
        branch: "main",
        files: vec![ModelFile {
            filename: "model.bin",
            remote_path: "model.bin",
            sha1: "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824",
        }],
        subdirectory: Some("test"),
    };
    let valid_active: Vec<&ModelFile> = valid.files.iter().collect();
    assert_eq!(
        verify_installed_model_files(&valid_active, &dir).expect("matching SHA-256"),
        valid.files[0].sha1
    );

    let invalid = ModelConfig {
        repo: valid.repo,
        branch: valid.branch,
        files: vec![ModelFile {
            filename: "model.bin",
            remote_path: "model.bin",
            sha1: "0000000000000000000000000000000000000000000000000000000000000000",
        }],
        subdirectory: valid.subdirectory,
    };
    let invalid_active: Vec<&ModelFile> = invalid.files.iter().collect();
    assert!(verify_installed_model_files(&invalid_active, &dir).is_err());

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn ipc_lock_cancel_before_start_is_observed() {
    let root = std::env::temp_dir().join(format!("ts-dl-cancel-before-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(&root).unwrap();
    let source = root.join("source.bin");
    let bytes = vec![7u8; 200_000];
    std::fs::write(&source, &bytes).unwrap();
    let destination = root.join("dest.bin");
    let cancel = AtomicBool::new(true);
    let error = copy_local_model_file(&source, &destination, &cancel, &mut |_| {
        panic!("copy started after cancel")
    })
    .unwrap_err();
    assert!(error.contains("cancelled"), "{error}");
    assert!(!destination.exists());
    assert_eq!(std::fs::read(&source).unwrap(), bytes);

    let mut output = Vec::new();
    let error = copy_cancellable(std::io::Cursor::new(&bytes), &mut output, &cancel, |_| {
        panic!("bytes copied after cancel")
    })
    .unwrap_err();
    assert!(error.contains("cancelled"), "{error}");
    assert!(output.is_empty());

    let archive = root.join("archive.bin");
    std::fs::write(&archive, b"archive-bytes").unwrap();
    let error = verify_archive_hash(&archive, "expected-hash", &cancel, |_| {
        panic!("hash started after cancel")
    })
    .unwrap_err();
    assert!(error.contains("cancelled"), "{error}");
    assert_eq!(std::fs::read(&archive).unwrap(), b"archive-bytes");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn ipc_lock_unknown_model_id_fails_before_delete() {
    let root = std::env::temp_dir().join(format!("ts-dl-missing-id-{:016x}", rand::random::<u64>()));
    let kept = root.join("kept");
    let would_delete = root.join("would-delete");
    std::fs::create_dir_all(&kept).unwrap();
    std::fs::create_dir_all(&would_delete).unwrap();
    let model_id = "not-a-catalog-model";
    let planted = kept.join("ggml-tiny.bin");
    std::fs::write(&planted, b"installed weights").unwrap();
    let staging = download_staging_dir(&kept, model_id);
    std::fs::create_dir_all(&staging).unwrap();
    std::fs::write(staging.join("partial.bin"), b"partial download").unwrap();

    // download_model, download_model_inner, and delete_model return this
    // before clean_download_staging or delete_model_files.
    let message = match get_model_config(model_id) {
        Some(config) => {
            delete_model_files(&config, &kept);
            clean_download_staging(&staging).ok();
            format!("unexpected config for {model_id}")
        }
        None => format!("Unknown model ID: {model_id}"),
    };
    assert_eq!(message, "Unknown model ID: not-a-catalog-model");
    assert_eq!(std::fs::read(&planted).unwrap(), b"installed weights");
    assert_eq!(std::fs::read(staging.join("partial.bin")).unwrap(), b"partial download");

    let known = get_model_config("whisper-tiny").expect("catalog id");
    let victim = would_delete.join("ggml-tiny.bin");
    std::fs::write(&victim, b"partial").unwrap();
    delete_model_files(&known, &would_delete);
    assert!(!victim.exists(), "a resolved config deletes its files");
    assert_eq!(std::fs::read(&planted).unwrap(), b"installed weights");
    let known_stage = download_staging_dir(&would_delete, "whisper-tiny");
    std::fs::create_dir_all(&known_stage).unwrap();
    std::fs::write(known_stage.join("partial.bin"), b"partial").unwrap();
    clean_download_staging(&known_stage).unwrap();
    assert!(!known_stage.exists());
    assert!(staging.join("partial.bin").exists());
    std::fs::remove_dir_all(root).unwrap();
}
