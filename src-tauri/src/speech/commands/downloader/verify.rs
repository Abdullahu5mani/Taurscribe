use super::super::model_registry::{ModelConfig, ModelFile};
use crate::app::lock::Recover as _;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::sync::{Mutex, OnceLock};

// ── Verification store ────────────────────────────────────────────────────────

/// One entry in verified.json per model.
#[derive(Clone, Serialize, Deserialize)]
pub(super) struct VerifiedEntry {
    /// Concatenated SHA-256 hashes of all files, joined with "+".
    /// Matches against the current registry hashes to detect stale records.
    pub(super) fingerprint: String,
    pub(super) verified_at: String,
    #[serde(default)]
    pub(super) archive_hashes_checked: bool,
}

type VerifiedStore = HashMap<String, VerifiedEntry>;

/// Path to verified.json inside the models directory.
fn verified_store_path() -> Result<std::path::PathBuf, String> {
    let dir = crate::app::utils::get_models_dir().map_err(|e| e.to_string())?;
    Ok(dir.join("verified.json"))
}

pub(super) fn load_verified_store() -> VerifiedStore {
    match verified_store_path() {
        Ok(path) => read_store(&path),
        Err(_) => HashMap::new(),
    }
}

fn read_store(path: &std::path::Path) -> VerifiedStore {
    let Ok(data) = std::fs::read_to_string(path) else {
        return HashMap::new();
    };
    serde_json::from_str(&data).unwrap_or_default()
}

/// Rereads verified.json, applies `change` and saves it, one writer at a time.
/// A status poll that read the file before a download or delete finished must
/// not write its old copy back over that change.
pub(super) fn update_verified_store(change: impl FnOnce(&mut VerifiedStore)) {
    if let Ok(path) = verified_store_path() {
        update_store_at(&path, change);
    }
}

fn update_store_at(path: &std::path::Path, change: impl FnOnce(&mut VerifiedStore)) {
    static WRITER: Mutex<()> = Mutex::new(());
    let _writer = WRITER.lock_or_recover();
    let mut store = read_store(path);
    change(&mut store);
    if let Ok(json) = serde_json::to_string_pretty(&store) {
        // Whole or not at all: a status poll reading a half-written file
        // would see no receipts (and CoreML bundles can't be checked again).
        if let Err(e) = crate::library::storage::write_atomic(path, json.as_bytes()) {
            log::warn!("[DOWNLOAD] Could not save {}: {e}", path.display());
        }
    }
}

/// Files that actually participate in download / status / verification on
/// this build. The CoreML ANE companion bundle (`.mlmodelc.zip`) is only
/// usable on Apple Silicon — everywhere else it is skipped so users don't
/// download hundreds of MB they can never execute.
pub(super) fn active_files(config: &ModelConfig) -> Vec<&ModelFile> {
    use super::super::model_registry::{coreml_companion_supported, is_coreml_bundle_file};
    let include_coreml = coreml_companion_supported();
    config
        .files
        .iter()
        .filter(|f| include_coreml || !is_coreml_bundle_file(f.filename, f.remote_path))
        .collect()
}

/// A Whisper model downloaded before its Neural Engine encoder came bundled
/// (or whose encoder folder was removed) is still installed: it runs without
/// the encoder. Leave a missing encoder out of `active` when the model's other
/// files are there, so the model shows as installed (and can be deleted once
/// retired) and Settings offers the encoder on its own.
pub(super) fn installed_files<'a>(active: Vec<&'a ModelFile>, base_dir: &std::path::Path) -> Vec<&'a ModelFile> {
    use super::super::model_registry::is_coreml_bundle_file;
    let companion = |f: &ModelFile| is_coreml_bundle_file(f.filename, f.remote_path);
    let has_main = active.iter().any(|f| !companion(f));
    let main_present = active
        .iter()
        .filter(|f| !companion(f))
        .all(|f| base_dir.join(f.filename).exists());
    if !has_main || !main_present {
        return active;
    }
    active
        .into_iter()
        .filter(|f| !companion(f) || base_dir.join(f.filename).exists())
        .collect()
}

/// Fingerprint over exactly the files in `active_files`.
pub(super) fn active_fingerprint(active: &[&ModelFile]) -> String {
    active
        .iter()
        .map(|f| f.sha1) // sha1 field now holds SHA-256
        .collect::<Vec<_>>()
        .join("+")
}

/// Returns true if all hashes in the fingerprint are empty (verification disabled).
pub(crate) fn fingerprint_is_empty(fp: &str) -> bool {
    fp.split('+').all(|h| h.is_empty())
}

/// Sizes and modification times of a model's files: what a failed verification
/// is remembered against, so it is retried only when the files change.
fn files_signature(active: &[&ModelFile], base_dir: &std::path::Path) -> Vec<(u64, Option<std::time::SystemTime>)> {
    active
        .iter()
        .map(|f| {
            let meta = std::fs::metadata(base_dir.join(f.filename)).ok();
            (
                meta.as_ref().map_or(0, |m| m.len()),
                meta.and_then(|m| m.modified().ok()),
            )
        })
        .collect()
}

type FailedVerifications = HashMap<String, Vec<(u64, Option<std::time::SystemTime>)>>;

fn failed_verifications() -> &'static Mutex<FailedVerifications> {
    static FAILED: OnceLock<Mutex<FailedVerifications>> = OnceLock::new();
    FAILED.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn failed_recently(id: &str, active: &[&ModelFile], base_dir: &std::path::Path) -> bool {
    let signature = files_signature(active, base_dir);
    failed_verifications().lock_or_recover().get(id) == Some(&signature)
}

pub(super) fn remember_failed(id: &str, active: &[&ModelFile], base_dir: &std::path::Path) {
    let signature = files_signature(active, base_dir);
    failed_verifications()
        .lock_or_recover()
        .insert(id.to_string(), signature);
}

/// Verify an existing installation against the registry without downloading it
/// again. This migrates models installed before verified.json receipts existed.
pub(super) fn verify_installed_model_files(
    active: &[&ModelFile],
    base_dir: &std::path::Path,
) -> Result<String, String> {
    use sha2::{Digest, Sha256};

    let mut fingerprint_parts = Vec::with_capacity(active.len());
    let mut buffer = [0u8; 65536];

    for file_spec in active {
        let expected_hash = file_spec.sha1;
        if expected_hash.is_empty() {
            fingerprint_parts.push(String::new());
            continue;
        }

        let file_path = base_dir.join(file_spec.filename);
        if file_path.is_dir() {
            return Err(format!(
                "Cannot verify {} without its original archive; download it again to verify",
                file_spec.filename
            ));
        }

        let mut file = File::open(&file_path).map_err(|e| format!("Could not open {}: {e}", file_path.display()))?;
        let mut hasher = Sha256::new();
        loop {
            let count = file
                .read(&mut buffer)
                .map_err(|e| format!("Could not read {}: {e}", file_path.display()))?;
            if count == 0 {
                break;
            }
            hasher.update(&buffer[..count]);
        }
        let actual_hash = hex::encode(hasher.finalize());
        if actual_hash != expected_hash {
            return Err(format!(
                "SHA-256 mismatch for {}: expected {}, got {}",
                file_spec.filename, expected_hash, actual_hash
            ));
        }
        fingerprint_parts.push(actual_hash);
    }

    Ok(fingerprint_parts.join("+"))
}

#[cfg(test)]
mod verified_store_tests {
    use super::*;

    fn entry(fingerprint: &str) -> VerifiedEntry {
        VerifiedEntry {
            fingerprint: fingerprint.into(),
            verified_at: String::new(),
            archive_hashes_checked: false,
        }
    }

    /// A status poll that loaded the store before a delete merges its new
    /// receipts into the current file instead of restoring the deleted one.
    #[test]
    fn an_update_merges_into_the_current_file() {
        let dir = std::env::temp_dir().join(format!("taurscribe-verified-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("verified.json");
        update_store_at(&path, |store| {
            store.insert("a".into(), entry("1"));
            store.insert("b".into(), entry("2"));
        });
        let stale_snapshot = read_store(&path);
        update_store_at(&path, |store| {
            store.remove("a");
        });
        let migrated = entry("3");
        assert!(stale_snapshot.contains_key("a"));
        update_store_at(&path, |store| {
            store.insert("c".into(), migrated);
        });
        let store = read_store(&path);
        let mut ids: Vec<_> = store.keys().cloned().collect();
        ids.sort();
        assert_eq!(ids, ["b", "c"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
