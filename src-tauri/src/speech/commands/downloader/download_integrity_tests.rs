use super::staging::StagedDownload;
use super::*;
use crate::speech::commands::model_registry::ModelFile;
fn root() -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("taurscribe-download-integrity-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(&root).unwrap();
    root
}
#[test]
fn abandoning_an_attempt_keeps_installed_weights_and_shared_encoder() {
    let root = root();
    let encoder = root.join("ggml-small.en-encoder.mlmodelc");
    std::fs::create_dir(&encoder).unwrap();
    std::fs::write(encoder.join("model.mil"), b"installed encoder").unwrap();
    for weights in ["ggml-small.en.bin", "ggml-small.en-q5_1.bin"] {
        std::fs::write(root.join(weights), b"installed weights").unwrap();
    }
    let stage = download_staging_dir(&root, "whisper-small-en");
    std::fs::create_dir(&stage).unwrap();
    std::fs::write(stage.join("ggml-small.en.bin"), b"incomplete download").unwrap();
    drop(StagedDownload(stage.clone()));
    assert!(!stage.exists());
    assert_eq!(std::fs::read(encoder.join("model.mil")).unwrap(), b"installed encoder");
    for weights in ["ggml-small.en.bin", "ggml-small.en-q5_1.bin"] {
        assert_eq!(std::fs::read(root.join(weights)).unwrap(), b"installed weights");
    }
    std::fs::remove_dir_all(root).unwrap();
}
#[test]
fn publishing_installs_complete_files_and_rolls_back_on_failure() {
    let root = root();
    let stage = root.join("staging");
    let destination = root.join("installed");
    std::fs::create_dir_all(stage.join("nested")).unwrap();
    std::fs::create_dir_all(&destination).unwrap();
    std::fs::write(stage.join("first.bin"), b"new").unwrap();
    std::fs::write(stage.join("nested/second.bin"), b"second").unwrap();
    std::fs::write(destination.join("first.bin"), b"original").unwrap();
    std::fs::write(destination.join("nested"), b"blocks directory creation").unwrap();
    let first = ModelFile {
        filename: "first.bin",
        remote_path: "first.bin",
        sha1: "",
    };
    let second = ModelFile {
        filename: "nested/second.bin",
        remote_path: "second.bin",
        sha1: "",
    };
    assert!(publish_staged_files(&[&first, &second], &stage, &destination).is_err());
    assert_eq!(std::fs::read(destination.join("first.bin")).unwrap(), b"original");
    assert_eq!(
        std::fs::read(destination.join("nested")).unwrap(),
        b"blocks directory creation"
    );
    std::fs::write(stage.join("first.bin"), b"complete replacement").unwrap();
    publish_staged_files(&[&first], &stage, &destination).unwrap();
    assert_eq!(
        std::fs::read(destination.join("first.bin")).unwrap(),
        b"complete replacement"
    );
    drop(StagedDownload(stage));
    std::fs::remove_dir_all(root).unwrap();
}
#[test]
fn cleanup_retains_a_backup_that_could_not_be_restored() {
    let root = root();
    let stage = root.join("staging");
    std::fs::create_dir_all(stage.join(".previous")).unwrap();
    std::fs::write(stage.join(".previous/model.bin"), b"previous model").unwrap();
    drop(StagedDownload(stage.clone()));
    assert!(clean_download_staging(&stage).is_err());
    assert_eq!(
        std::fs::read(stage.join(".previous/model.bin")).unwrap(),
        b"previous model"
    );
    std::fs::remove_dir_all(root).unwrap();
}
#[test]
fn archives_require_matching_bytes_and_old_directory_receipts_are_not_trusted() {
    use sha2::{Digest, Sha256};
    let root = root();
    let archive = root.join("encoder.zip");
    let bytes = b"approved archive bytes";
    let expected = hex::encode(Sha256::digest(bytes));
    std::fs::write(&archive, bytes).unwrap();
    verify_archive_hash(&archive, &expected, &AtomicBool::new(false), |_| {}).unwrap();
    std::fs::write(&archive, b"truncated or corrupted archive").unwrap();
    assert!(
        verify_archive_hash(&archive, &expected, &AtomicBool::new(false), |_| {})
            .unwrap_err()
            .contains("hash mismatch")
    );
    std::fs::create_dir(root.join("encoder.mlmodelc")).unwrap();
    let file = ModelFile {
        filename: "encoder.mlmodelc",
        remote_path: "encoder.mlmodelc.zip",
        sha1: "expected-archive-hash",
    };
    assert!(verify_installed_model_files(&[&file], &root).is_err());
    let legacy: VerifiedEntry = serde_json::from_str(r#"{"fingerprint":"hash","verified_at":"yesterday"}"#).unwrap();
    assert!(!legacy.archive_hashes_checked);
    std::fs::remove_dir_all(root).unwrap();
}
