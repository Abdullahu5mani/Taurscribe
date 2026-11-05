use crate::lock::Recover as _;
use crate::types::CommandResult;
use futures_util::StreamExt;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tauri::{AppHandle, Emitter};
use zip::ZipArchive;

// ── Cancellation registry ─────────────────────────────────────────────────────

struct DownloadCancelState {
    flag: Arc<AtomicBool>,
    finishing: bool,
    request_id: Option<String>,
}

static CANCEL_FLAGS: OnceLock<Mutex<HashMap<String, DownloadCancelState>>> = OnceLock::new();

fn cancel_flags() -> &'static Mutex<HashMap<String, DownloadCancelState>> {
    CANCEL_FLAGS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Set while Settings → Storage moves the models folder (see `begin_models_move`).
static MODELS_MOVING: AtomicBool = AtomicBool::new(false);

/// Blocks new downloads until the returned guard is dropped. Fails if one is
/// already running. Checked and set under the download map's lock, so a
/// download can't register in between.
pub fn begin_models_move() -> Result<ModelsMoveGuard, String> {
    let flags = cancel_flags().lock_or_recover();
    if !flags.is_empty() {
        return Err("Wait for model downloads to finish before moving the models folder.".into());
    }
    MODELS_MOVING.store(true, Ordering::SeqCst);
    Ok(ModelsMoveGuard)
}

pub struct ModelsMoveGuard;

/// True while the models folder is being switched or moved.
pub fn models_moving() -> bool {
    MODELS_MOVING.load(Ordering::SeqCst)
}

impl Drop for ModelsMoveGuard {
    fn drop(&mut self) {
        MODELS_MOVING.store(false, Ordering::SeqCst);
    }
}

fn register_cancel_flag(model_id: &str, request_id: Option<&str>) -> Result<Arc<AtomicBool>, String> {
    let flag = Arc::new(AtomicBool::new(false));
    let mut flags = cancel_flags().lock_or_recover();
    if MODELS_MOVING.load(Ordering::SeqCst) {
        return Err("The models folder is being moved; download again once the move finishes.".into());
    }
    if flags.contains_key(model_id) {
        return Err(format!("A download is already active for {}", model_id));
    }
    flags.insert(
        model_id.to_string(),
        DownloadCancelState {
            flag: Arc::clone(&flag),
            finishing: false,
            request_id: request_id.map(str::to_owned),
        },
    );
    Ok(flag)
}

fn begin_finish_cancel_flag(model_id: &str, flag: &Arc<AtomicBool>) -> bool {
    let mut flags = cancel_flags().lock_or_recover();
    if let Some(active) = flags.get_mut(model_id) {
        if Arc::ptr_eq(&active.flag, flag) {
            active.finishing = true;
            return flag.load(Ordering::Relaxed);
        }
    }
    false
}

fn unregister_cancel_flag(model_id: &str, flag: &Arc<AtomicBool>) {
    let mut flags = cancel_flags().lock_or_recover();
    if flags
        .get(model_id)
        .is_some_and(|active| Arc::ptr_eq(&active.flag, flag))
    {
        flags.remove(model_id);
    }
}

/// Download attempts own only their staging directory. Published models,
/// including encoders shared by several variants, are never failure cleanup.
struct StagedDownload(std::path::PathBuf);
impl Drop for StagedDownload {
    fn drop(&mut self) {
        if let Err(error) = clean_download_staging(&self.0) {
            log::warn!("[DOWNLOAD] {error}");
        }
    }
}
fn clean_download_staging(path: &std::path::Path) -> Result<(), String> {
    let previous = path.join(".previous");
    if previous.exists()
        && std::fs::read_dir(&previous)
            .map_err(|e| e.to_string())?
            .next()
            .is_some()
    {
        return Err(format!(
            "Previous model files retained for recovery at {}",
            previous.display()
        ));
    }
    if path.exists() {
        std::fs::remove_dir_all(path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn download_staging_dir(models: &std::path::Path, model_id: &str) -> std::path::PathBuf {
    models.join(format!(".download-{model_id}"))
}

fn publish_staged_files(
    files: &[&super::model_registry::ModelFile],
    staging: &std::path::Path,
    destination: &std::path::Path,
) -> Result<(), String> {
    // Full/quantized/standalone downloads may publish the same encoder.
    static PUBLISH: Mutex<()> = Mutex::new(());
    let _publish = PUBLISH.lock().map_err(|e| e.to_string())?;
    for file in files {
        if !staging.join(file.filename).exists() {
            return Err(format!("Downloaded file is missing: {}", file.filename));
        }
    }
    std::fs::create_dir_all(destination).map_err(|e| e.to_string())?;
    let backup = staging.join(".previous");
    std::fs::create_dir_all(&backup).map_err(|e| e.to_string())?;
    let mut installed: Vec<(std::path::PathBuf, Option<std::path::PathBuf>)> = Vec::new();
    let result = (|| -> Result<(), String> {
        for file in files {
            let target = destination.join(file.filename);
            let previous = if target.exists() {
                let old = backup.join(file.filename);
                std::fs::rename(&target, &old).map_err(|e| format!("Could not replace {}: {e}", target.display()))?;
                Some(old)
            } else {
                None
            };
            installed.push((target.clone(), previous));
            std::fs::rename(staging.join(file.filename), &target)
                .map_err(|e| format!("Could not install {}: {e}", target.display()))?;
        }
        Ok(())
    })();
    if result.is_err() {
        for (target, previous) in installed.into_iter().rev() {
            if target.is_dir() {
                let _ = std::fs::remove_dir_all(&target);
            } else {
                let _ = std::fs::remove_file(&target);
            }
            if let Some(previous) = previous {
                std::fs::rename(&previous, &target).map_err(|e| {
                    format!(
                        "Could not restore {}: {e}; previous copy retained at {}",
                        target.display(),
                        previous.display()
                    )
                })?;
            }
        }
    }
    if result.is_ok() {
        let _ = std::fs::remove_dir_all(&backup);
    }
    result
}

fn verify_archive_hash(
    path: &std::path::Path,
    expected: &str,
    cancel: &AtomicBool,
    mut progress: impl FnMut(u64),
) -> Result<(), String> {
    if expected.is_empty() {
        return Ok(());
    }
    use sha2::{Digest, Sha256};
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    let mut bytes = [0u8; 65536];
    let mut processed = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("Download cancelled by user".into());
        }
        let count = file.read(&mut bytes).map_err(|e| e.to_string())?;
        if count == 0 {
            break;
        }
        hash.update(&bytes[..count]);
        processed += count as u64;
        progress(processed);
    }
    if format!("{:x}", hash.finalize()) != expected {
        return Err("Download failed — archive hash mismatch".into());
    }
    Ok(())
}

fn copy_cancellable(
    mut input: impl Read,
    mut output: impl Write,
    cancel: &AtomicBool,
    mut progress: impl FnMut(u64),
) -> Result<u64, String> {
    let mut buffer = [0u8; 65536];
    let mut copied = 0;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("Download cancelled by user".into());
        }
        let count = input.read(&mut buffer).map_err(|e| e.to_string())?;
        if cancel.load(Ordering::Relaxed) {
            return Err("Download cancelled by user".into());
        }
        if count == 0 {
            return Ok(copied);
        }
        output.write_all(&buffer[..count]).map_err(|e| e.to_string())?;
        copied += count as u64;
        progress(copied);
    }
}

fn progress_due(bytes: u64, last_bytes: u64, elapsed: Duration) -> bool {
    bytes != last_bytes && (bytes.saturating_sub(last_bytes) >= 512 * 1024 || elapsed >= Duration::from_millis(250))
}

/// Delete files from this attempt's staging directory on cancel/hash mismatch.
/// Callers must never pass the published models directory here.
fn delete_model_files(config: &ModelConfig, base_dir: &std::path::Path) {
    for fs in &config.files {
        let p = base_dir.join(fs.filename);
        if p.is_dir() {
            let _ = std::fs::remove_dir_all(&p);
        } else {
            let _ = std::fs::remove_file(&p);
        }
    }
    if config.subdirectory.is_some() {
        let _ = std::fs::remove_dir(base_dir);
    }
}

// ── Download lock files ───────────────────────────────────────────────────────
//
// A `<model_id>.downloading` sentinel is written into the models directory at
// the very start of every download and removed when the download finishes
// (success, network error, hash mismatch, or user cancellation).
//
// If the app is force-quit or crashes while a download is running the sentinel
// is never removed, so on the next launch `scan_and_clean_stale_downloads`
// finds it and wipes the orphaned partial files before the UI is shown.

fn lock_file_path(model_id: &str) -> Option<std::path::PathBuf> {
    crate::utils::get_models_dir()
        .ok()
        .map(|d| d.join(format!("{}.downloading", model_id)))
}

fn write_download_lock(model_id: &str) {
    if let Some(path) = lock_file_path(model_id) {
        let _ = std::fs::write(&path, model_id);
    }
}

fn remove_download_lock(model_id: &str) {
    if let Some(path) = lock_file_path(model_id) {
        let _ = std::fs::remove_file(&path);
    }
}

/// Called once at app startup.  Finds any leftover `*.downloading` sentinel
/// files (from a crash or force-quit during a previous download), wipes the
/// associated partial model files, and removes the sentinel.
pub fn scan_and_clean_stale_downloads() {
    let models_dir = match crate::utils::get_models_dir() {
        Ok(d) => d,
        Err(_) => return,
    };
    let entries = match std::fs::read_dir(&models_dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = match path.file_name().and_then(|n| n.to_str()) {
            Some(n) => n.to_string(),
            None => continue,
        };
        if !name.ends_with(".downloading") {
            continue;
        }
        let model_id = name.trim_end_matches(".downloading");
        log::info!(
            "[STARTUP] Stale download lock found for '{}' — cleaning up orphaned files",
            model_id
        );
        if let Some(config) = super::model_registry::get_model_config(model_id) {
            let _ = config;
            let _ = clean_download_staging(&download_staging_dir(&models_dir, model_id));
        }
        let _ = std::fs::remove_file(&path);
        log::info!("[STARTUP] Cleaned up stale download for '{}'", model_id);
    }
}

/// Signal an in-progress download to stop. The worker owns file cleanup.
#[tauri::command]
pub async fn cancel_download(model_id: String, request_id: Option<String>) -> Result<bool, String> {
    if let Some(active) = cancel_flags().lock_or_recover().get(&model_id) {
        if !active.finishing && (request_id.is_none() || request_id == active.request_id) {
            active.flag.store(true, Ordering::Relaxed);
            return Ok(true);
        }
    }
    Ok(false)
}

/// True while any model download is running.
pub fn model_download_active(id: &str) -> bool {
    cancel_flags()
        .lock()
        .map(|flags| flags.contains_key(id))
        .unwrap_or(true)
}

pub fn any_download_active() -> bool {
    !cancel_flags().lock_or_recover().is_empty()
}

/// Cancel all in-progress downloads. Called before factory reset so tasks get
/// a clean cancellation signal before the process is killed.
pub fn cancel_all_downloads() {
    for active in cancel_flags().lock_or_recover().values() {
        if !active.finishing {
            active.flag.store(true, Ordering::Relaxed);
        }
    }
}

use super::model_registry::{get_model_config, ModelConfig, ModelFile};

enum ModelSource<'a> {
    HuggingFace,
    GitHub(&'a str),
    /// A GitHub release asset: `config.branch` holds the release tag.
    GitHubRelease(&'a str),
    Local(std::path::PathBuf),
}

fn model_source(config: &ModelConfig) -> Result<ModelSource<'_>, String> {
    if let Some(repo_path) = config.repo.strip_prefix("github-release:") {
        return Ok(ModelSource::GitHubRelease(repo_path));
    }
    if let Some(repo_path) = config.repo.strip_prefix("github:") {
        return Ok(ModelSource::GitHub(repo_path));
    }
    if let Some(local_name) = config.repo.strip_prefix("local:") {
        let root = match std::env::var("TAURSCRIBE_LOCAL_MODEL_SOURCE_DIR") {
            Ok(path) if !path.trim().is_empty() => std::path::PathBuf::from(path),
            _ => {
                let appdata = std::env::var("LOCALAPPDATA").map_err(|_| {
                    "LOCALAPPDATA is not set; set TAURSCRIBE_LOCAL_MODEL_SOURCE_DIR for local model downloads"
                        .to_string()
                })?;
                std::path::PathBuf::from(appdata)
                    .join("Taurscribe")
                    .join("local-model-sources")
            }
        };
        let source = root.join(local_name);
        if source.exists() {
            return Ok(ModelSource::Local(source));
        }
        if let Ok(models_dir) = crate::utils::get_models_dir() {
            let existing_model_dir = models_dir.join(local_name);
            if existing_model_dir.exists() {
                return Ok(ModelSource::Local(existing_model_dir));
            }
        }
        return Ok(ModelSource::Local(source));
    }
    Ok(ModelSource::HuggingFace)
}

fn copy_local_model_file(
    source: &std::path::Path,
    destination: &std::path::Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<u64, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Download cancelled by user".into());
    }
    if source.is_dir() {
        if destination.exists() {
            std::fs::remove_dir_all(destination)
                .map_err(|e| format!("Failed to replace local model directory: {}", e))?;
        }
        std::fs::create_dir_all(destination).map_err(|e| format!("Failed to create local model directory: {}", e))?;
        let mut copied = 0u64;
        for entry in std::fs::read_dir(source).map_err(|e| format!("Failed to read local model directory: {}", e))? {
            let entry = entry.map_err(|e| format!("Failed to read local model entry: {}", e))?;
            let offset = copied;
            copied += copy_local_model_file(
                &entry.path(),
                &destination.join(entry.file_name()),
                cancel,
                &mut |bytes| progress(offset + bytes),
            )?;
        }
        return Ok(copied);
    }

    if let Some(parent) = destination.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Failed to create local model parent directory: {}", e))?;
    }
    let input = File::open(source).map_err(|e| e.to_string())?;
    let output = File::create(destination).map_err(|e| e.to_string())?;
    copy_cancellable(input, output, cancel, progress)
        .map_err(|e| format!("Failed to copy local model file {}: {}", source.display(), e))
}

// ── Verification store ────────────────────────────────────────────────────────

/// One entry in verified.json per model.
#[derive(Clone, Serialize, Deserialize)]
struct VerifiedEntry {
    /// Concatenated SHA-256 hashes of all files, joined with "+".
    /// Matches against the current registry hashes to detect stale records.
    fingerprint: String,
    verified_at: String,
    #[serde(default)]
    archive_hashes_checked: bool,
}

type VerifiedStore = HashMap<String, VerifiedEntry>;

/// Path to verified.json inside the models directory.
fn verified_store_path() -> Result<std::path::PathBuf, String> {
    let dir = crate::utils::get_models_dir().map_err(|e| e.to_string())?;
    Ok(dir.join("verified.json"))
}

fn load_verified_store() -> VerifiedStore {
    let path = match verified_store_path() {
        Ok(p) => p,
        Err(_) => return HashMap::new(),
    };
    let Ok(data) = std::fs::read_to_string(&path) else {
        return HashMap::new();
    };
    serde_json::from_str(&data).unwrap_or_default()
}

fn save_verified_store(store: &VerifiedStore) {
    let Ok(path) = verified_store_path() else {
        return;
    };
    if let Ok(json) = serde_json::to_string_pretty(store) {
        let _ = std::fs::write(&path, json);
    }
}

/// Files that actually participate in download / status / verification on
/// this build. The CoreML ANE companion bundle (`.mlmodelc.zip`) is only
/// usable on Apple Silicon — everywhere else it is skipped so users don't
/// download hundreds of MB they can never execute.
fn active_files(config: &ModelConfig) -> Vec<&ModelFile> {
    use super::model_registry::{coreml_companion_supported, is_coreml_bundle_file};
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
fn installed_files<'a>(active: Vec<&'a ModelFile>, base_dir: &std::path::Path) -> Vec<&'a ModelFile> {
    use super::model_registry::is_coreml_bundle_file;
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
fn active_fingerprint(active: &[&ModelFile]) -> String {
    active
        .iter()
        .map(|f| f.sha1) // sha1 field now holds SHA-256
        .collect::<Vec<_>>()
        .join("+")
}

/// Returns true if all hashes in the fingerprint are empty (verification disabled).
fn fingerprint_is_empty(fp: &str) -> bool {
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

fn failed_recently(id: &str, active: &[&ModelFile], base_dir: &std::path::Path) -> bool {
    let signature = files_signature(active, base_dir);
    failed_verifications().lock_or_recover().get(id) == Some(&signature)
}

fn remember_failed(id: &str, active: &[&ModelFile], base_dir: &std::path::Path) {
    let signature = files_signature(active, base_dir);
    failed_verifications()
        .lock_or_recover()
        .insert(id.to_string(), signature);
}

/// Verify an existing installation against the registry without downloading it
/// again. This migrates models installed before verified.json receipts existed.
fn verify_installed_model_files(active: &[&ModelFile], base_dir: &std::path::Path) -> Result<String, String> {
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

// ── Public types ──────────────────────────────────────────────────────────────

#[derive(Clone, Serialize, Deserialize)]
pub struct DownloadProgressPayload {
    pub request_id: Option<String>,
    pub error: Option<String>,
    pub model_id: String,
    pub total_bytes: u64,
    pub downloaded_bytes: u64,
    pub status: String, // "downloading" | "verifying" | "done" | "error"
    pub current_file: u32,
    pub total_files: u32,
}

/// Clean up this attempt; the owning command emits one terminal event after
/// it has released the native registration and all staging files.
fn download_error_and_cleanup(config: &ModelConfig, base_dir: &std::path::Path, message: &str) -> String {
    delete_model_files(config, base_dir);
    log::warn!("[DOWNLOAD] {}", message);
    message.to_string()
}

#[derive(Serialize)]
pub struct ModelStatus {
    pub id: String,
    pub downloaded: bool,
    pub verified: bool,
    pub size_on_disk: u64,
}

// ── Commands ──────────────────────────────────────────────────────────────────

#[tauri::command]
pub async fn get_download_status(_app: AppHandle, model_ids: Vec<String>) -> Result<Vec<ModelStatus>, String> {
    let models_dir = crate::utils::get_models_dir().map_err(|e| format!("Failed to get models dir: {}", e))?;
    let mut store = load_verified_store();
    let mut store_changed = false;

    let mut statuses = Vec::new();

    for id in model_ids {
        if let Some(config) = get_model_config(&id) {
            let base_dir = if let Some(subdir) = config.subdirectory {
                models_dir.join(subdir)
            } else {
                models_dir.clone()
            };

            // If download is currently in progress or actively being cancelled,
            // the model is definitely not downloaded.
            let is_downloading = lock_file_path(&id).map(|p| p.exists()).unwrap_or(false)
                || cancel_flags().lock_or_recover().contains_key(&id);

            // Only the files relevant on this platform count (the ANE
            // companion is Apple-Silicon-only and skipped elsewhere).
            let active = installed_files(active_files(&config), &base_dir);

            // Check all files exist on disk and sum their sizes.
            let mut all_exist = !is_downloading;
            let mut total_size: u64 = 0;

            if !is_downloading {
                for file_spec in &active {
                    let file_path = base_dir.join(file_spec.filename);
                    if file_path.exists() {
                        if file_path.is_dir() {
                            total_size += 1; // CoreML .mlmodelc directories
                        } else if let Ok(metadata) = std::fs::metadata(&file_path) {
                            total_size += metadata.len();
                        } else {
                            all_exist = false;
                        }
                    } else {
                        all_exist = false;
                    }
                }
            }

            let downloaded = all_exist && total_size > 0;

            // Trust a current receipt. Older installs and stale receipts are
            // rehashed once against the pinned registry values, then migrated.
            let verified = if !downloaded {
                false
            } else {
                let expected_fp = active_fingerprint(&active);
                if fingerprint_is_empty(&expected_fp) {
                    true
                } else if store.get(&id).is_some_and(|entry| entry.fingerprint == expected_fp) {
                    // A receipt written before archive hashes were checked is
                    // still trusted: its .bin files were hashed, and the
                    // extracted .mlmodelc can't be re-checked without its
                    // archive. Rejecting it left those models "Unverified"
                    // until downloaded again.
                    true
                } else if failed_recently(&id, &active, &base_dir) {
                    // Same files that failed last time: don't rehash (up to
                    // ~3 GB) on every status poll.
                    false
                } else {
                    match verify_installed_model_files(&active, &base_dir) {
                        Ok(computed_fp) if computed_fp == expected_fp => {
                            log::info!("[VERIFY] Migrated existing verified model: {id}");
                            store.insert(
                                id.clone(),
                                VerifiedEntry {
                                    fingerprint: computed_fp,
                                    verified_at: chrono::Utc::now().to_rfc3339(),
                                    archive_hashes_checked: false,
                                },
                            );
                            store_changed = true;
                            true
                        }
                        Ok(_) => {
                            remember_failed(&id, &active, &base_dir);
                            false
                        }
                        Err(err) => {
                            log::warn!("[VERIFY] Existing model {id} is unverified: {err}");
                            remember_failed(&id, &active, &base_dir);
                            false
                        }
                    }
                }
            };

            statuses.push(ModelStatus {
                id,
                downloaded,
                verified,
                size_on_disk: total_size,
            });
        }
    }

    if store_changed {
        save_verified_store(&store);
    }

    Ok(statuses)
}

#[tauri::command]
pub async fn download_model(app: AppHandle, model_id: String, request_id: Option<String>) -> Result<String, String> {
    get_model_config(&model_id).ok_or_else(|| format!("Unknown model ID: {model_id}"))?;
    let cancel_flag = register_cancel_flag(&model_id, request_id.as_deref())?;
    write_download_lock(&model_id);
    let result = download_model_inner(&app, &model_id, &cancel_flag, request_id.as_deref()).await;
    let cancelled = begin_finish_cancel_flag(&model_id, &cancel_flag);
    remove_download_lock(&model_id);
    let status = if cancelled {
        "cancelled"
    } else if result.is_ok() {
        "done"
    } else {
        "error"
    };
    unregister_cancel_flag(&model_id, &cancel_flag);
    // Release native ownership before the UI refreshes status or retries.
    let _ = app.emit(
        crate::events::DOWNLOAD_PROGRESS,
        DownloadProgressPayload {
            request_id: request_id.clone(),
            error: result.as_ref().err().cloned(),
            model_id: model_id.clone(),
            total_bytes: if cancelled { 0 } else { 100 },
            downloaded_bytes: if cancelled { 0 } else { 100 },
            status: status.to_string(),
            current_file: 0,
            total_files: 0,
        },
    );
    if !cancelled && result.is_ok() && model_id == super::model_registry::SPEAKER_MODEL_ID {
        // A voice recorded during setup before this model arrived.
        let app = app.clone();
        tauri::async_runtime::spawn_blocking(move || super::my_voice::finish_pending_my_voice(&app));
    }
    if cancelled {
        Err("Download cancelled by user".to_string())
    } else {
        result
    }
}

/// Creates a file to download into. On failure the error goes through `fail`
/// (which cleans up the model's other files and tells the UI) rather than
/// straight back to the caller.
fn create_download_file(path: &std::path::Path, fail: impl FnOnce(&str) -> String) -> Result<File, String> {
    File::create(path).map_err(|e| fail(&format!("Failed to create file: {}", e)))
}

/// Fetches the LFS pointer for a HuggingFace file and returns its SHA-256 hash.
/// Returns None if the fetch fails or the response is not an LFS pointer.
async fn fetch_hf_lfs_sha256(client: &Client, repo: &str, branch: &str, remote_path: &str) -> Option<String> {
    let url = format!("https://huggingface.co/{}/raw/{}/{}", repo, branch, remote_path);
    let res = client.get(&url).send().await.ok()?;
    if !res.status().is_success() {
        return None;
    }
    let text = res.text().await.ok()?;
    for line in text.lines() {
        if let Some(hash) = line.strip_prefix("oid sha256:") {
            let hash = hash.trim();
            if hash.len() == 64 {
                return Some(hash.to_string());
            }
        }
    }
    None
}

async fn download_model_inner(
    app: &AppHandle,
    model_id: &str,
    cancel_flag: &Arc<AtomicBool>,
    request_id: Option<&str>,
) -> Result<String, String> {
    let config = get_model_config(model_id).ok_or_else(|| format!("Unknown model ID: {}", model_id))?;
    let models_dir = crate::utils::get_models_dir().map_err(|e| format!("Failed to get models dir: {}", e))?;

    let destination = config
        .subdirectory
        .map_or(models_dir.clone(), |subdir| models_dir.join(subdir));
    let base_dir = download_staging_dir(&models_dir, model_id);
    clean_download_staging(&base_dir)?;
    std::fs::create_dir_all(&base_dir).map_err(|e| e.to_string())?;
    let _staging = StagedDownload(base_dir.clone());

    // Platform-active files only: the ANE companion is skipped off Apple
    // Silicon so other platforms never fetch an unusable ~1 GB bundle.
    let active = active_files(&config);
    let files_count = active.len();
    let source = model_source(&config)?;
    let is_hf_repo = matches!(source, ModelSource::HuggingFace);

    let client = Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {}", e))?;

    // ── Download phase ────────────────────────────────────────────────────────
    for (i, file_spec) in active.iter().enumerate() {
        let is_zip = file_spec.remote_path.ends_with(".zip");
        let download_path = if is_zip {
            base_dir.join(format!("{}.zip", file_spec.filename))
        } else {
            base_dir.join(file_spec.filename)
        };

        let fail = |message: &str| download_error_and_cleanup(&config, &base_dir, message);

        if let ModelSource::Local(local_dir) = &source {
            let source_path = local_dir.join(file_spec.remote_path);
            log::info!(
                "[DOWNLOAD] {} ({}/{}) from local {}",
                model_id,
                i + 1,
                files_count,
                source_path.display()
            );
            if !source_path.exists() {
                return Err(fail(&format!("Local model file not found: {}", source_path.display())));
            }
            let total = std::fs::metadata(&source_path)
                .ok()
                .filter(|m| m.is_file())
                .map_or(0, |m| m.len());
            let emit_copy = |bytes| {
                let _ = app.emit(
                    crate::events::DOWNLOAD_PROGRESS,
                    DownloadProgressPayload {
                        request_id: request_id.map(str::to_owned),
                        error: None,
                        model_id: model_id.into(),
                        total_bytes: total,
                        downloaded_bytes: bytes,
                        status: "copying".into(),
                        current_file: (i + 1) as u32,
                        total_files: files_count as u32,
                    },
                );
            };
            emit_copy(0);
            let mut last_copy = 0;
            let mut last_copy_at = std::time::Instant::now();
            let copied = copy_local_model_file(&source_path, &download_path, cancel_flag, &mut |bytes| {
                if progress_due(bytes, last_copy, last_copy_at.elapsed()) {
                    emit_copy(bytes);
                    last_copy = bytes;
                    last_copy_at = std::time::Instant::now();
                }
            })
            .map_err(|e| fail(&e))?;
            let _ = app.emit(
                crate::events::DOWNLOAD_PROGRESS,
                DownloadProgressPayload {
                    request_id: request_id.map(str::to_owned),
                    error: None,
                    model_id: model_id.to_string(),
                    total_bytes: copied,
                    downloaded_bytes: copied,
                    status: "copying".to_string(),
                    current_file: (i + 1) as u32,
                    total_files: files_count as u32,
                },
            );
            if cancel_flag.load(Ordering::Relaxed) {
                delete_model_files(&config, &base_dir);
                return Err("Download cancelled by user".to_string());
            }
        } else {
            let url = match &source {
                ModelSource::GitHub(repo_path) => format!(
                    "https://raw.githubusercontent.com/{}/{}/{}",
                    repo_path, config.branch, file_spec.remote_path
                ),
                ModelSource::GitHubRelease(repo_path) => format!(
                    "https://github.com/{}/releases/download/{}/{}",
                    repo_path, config.branch, file_spec.remote_path
                ),
                ModelSource::HuggingFace => format!(
                    "https://huggingface.co/{}/resolve/{}/{}",
                    config.repo, config.branch, file_spec.remote_path
                ),
                ModelSource::Local(_) => unreachable!(),
            };

            log::info!("[DOWNLOAD] {} ({}/{}) from {}", model_id, i + 1, files_count, url);

            let res = client.get(&url).send().await.map_err(|e| {
                let reason = if e.is_connect() || e.is_timeout() {
                    "No internet connection — check your network and try again."
                } else {
                    "Failed to connect to download server."
                };
                fail(reason)
            })?;

            if !res.status().is_success() {
                return Err(fail(&format!("Download server returned HTTP {}", res.status())));
            }

            let total_size = res.content_length().unwrap_or(0);
            // Clean up earlier files as well if creating this file fails.
            let mut file = create_download_file(&download_path, |msg| fail(msg))?;

            let mut downloaded: u64 = 0;
            let mut stream = res.bytes_stream();
            let mut last_emit: u64 = 0;
            let mut last_emit_at = std::time::Instant::now();

            while let Some(item) = stream.next().await {
                // Check for user cancellation on every chunk immediately
                if cancel_flag.load(Ordering::Relaxed) {
                    drop(file);
                    let _ = std::fs::remove_file(&download_path);
                    delete_model_files(&config, &base_dir);
                    return Err("Download cancelled by user".to_string());
                }

                let chunk = match item {
                    Ok(c) => c,
                    Err(e) => {
                        drop(file);
                        let _ = std::fs::remove_file(&download_path);
                        let reason = if e.is_timeout() {
                            "Connection lost — no data received for 30 seconds. Check your internet and try again."
                        } else if e.is_connect()
                            || e.to_string().contains("reset")
                            || e.to_string().contains("connection")
                        {
                            "Connection lost during download. Check your internet and try again."
                        } else {
                            "Download interrupted — a network error occurred."
                        };
                        return Err(fail(reason));
                    }
                };
                if let Err(e) = file.write_all(&chunk) {
                    drop(file);
                    let _ = std::fs::remove_file(&download_path);
                    return Err(fail(&format!("Download failed — could not write file ({})", e)));
                }
                downloaded += chunk.len() as u64;

                if progress_due(downloaded, last_emit, last_emit_at.elapsed()) || downloaded == total_size {
                    last_emit = downloaded;
                    last_emit_at = std::time::Instant::now();
                    let _ = app.emit(
                        crate::events::DOWNLOAD_PROGRESS,
                        DownloadProgressPayload {
                            request_id: request_id.map(str::to_owned),
                            error: None,
                            model_id: model_id.to_string(),
                            total_bytes: total_size,
                            downloaded_bytes: downloaded,
                            status: "downloading".to_string(),
                            current_file: (i + 1) as u32,
                            total_files: files_count as u32,
                        },
                    );
                }
            }
            drop(file);
        }

        if is_zip {
            let archive_bytes = std::fs::metadata(&download_path).map_err(|e| e.to_string())?.len();
            let emit_hash = |bytes| {
                let _ = app.emit(
                    crate::events::DOWNLOAD_PROGRESS,
                    DownloadProgressPayload {
                        request_id: request_id.map(str::to_owned),
                        error: None,
                        model_id: model_id.into(),
                        total_bytes: archive_bytes,
                        downloaded_bytes: bytes,
                        status: "verifying".into(),
                        current_file: (i + 1) as u32,
                        total_files: files_count as u32,
                    },
                );
            };
            emit_hash(0);
            let expected = if !file_spec.sha1.is_empty() {
                file_spec.sha1.to_string()
            } else if is_hf_repo {
                fetch_hf_lfs_sha256(&client, config.repo, config.branch, file_spec.remote_path)
                    .await
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let mut last_hash = 0;
            let mut last_hash_at = std::time::Instant::now();
            verify_archive_hash(&download_path, &expected, cancel_flag, |bytes| {
                if progress_due(bytes, last_hash, last_hash_at.elapsed()) {
                    emit_hash(bytes);
                    last_hash = bytes;
                    last_hash_at = std::time::Instant::now();
                }
            })
            .map_err(|e| fail(&e))?;
            emit_hash(archive_bytes);
        }

        if is_zip {
            // Emit extraction-start event so the UI can show the purple bar.
            let _ = app.emit(
                crate::events::DOWNLOAD_PROGRESS,
                DownloadProgressPayload {
                    request_id: request_id.map(str::to_owned),
                    error: None,
                    model_id: model_id.to_string(),
                    total_bytes: 0,
                    downloaded_bytes: 0,
                    status: "extracting".to_string(),
                    current_file: (i + 1) as u32,
                    total_files: files_count as u32,
                },
            );

            log::info!("[DOWNLOAD] Extracting zip: {:?}", download_path);

            let zip_fail = |detail: String| -> String {
                let _ = std::fs::remove_file(&download_path);
                fail(&detail)
            };

            let zip_file = File::open(&download_path)
                .map_err(|e| zip_fail(format!("Failed to open zip for extraction: {}", e)))?;
            let mut archive =
                ZipArchive::new(zip_file).map_err(|e| zip_fail(format!("Failed to read zip archive: {}", e)))?;
            let mut total_extracted = 0u64;
            for entry_idx in 0..archive.len() {
                total_extracted = total_extracted
                    .saturating_add(archive.by_index(entry_idx).map_err(|e| zip_fail(e.to_string()))?.size());
            }
            let mut extracted = 0u64;
            let mut last_extracted = 0u64;
            let mut last_extract_at = std::time::Instant::now();

            for entry_idx in 0..archive.len() {
                let mut entry = archive
                    .by_index(entry_idx)
                    .map_err(|e| zip_fail(format!("Failed to read zip entry: {}", e)))?;
                let outpath = match entry.enclosed_name() {
                    Some(path) => base_dir.join(path),
                    None => continue,
                };
                if entry.is_dir() {
                    std::fs::create_dir_all(&outpath)
                        .map_err(|e| zip_fail(format!("Failed to create dir during extraction: {}", e)))?;
                } else {
                    if let Some(parent) = outpath.parent() {
                        std::fs::create_dir_all(parent)
                            .map_err(|e| zip_fail(format!("Failed to create parent dir: {}", e)))?;
                    }
                    let mut out_file = File::create(&outpath)
                        .map_err(|e| zip_fail(format!("Failed to create extracted file: {}", e)))?;
                    let offset = extracted;
                    extracted += copy_cancellable(&mut entry, &mut out_file, cancel_flag, |bytes| {
                        let bytes = offset + bytes;
                        if progress_due(bytes, last_extracted, last_extract_at.elapsed()) {
                            let _ = app.emit(
                                crate::events::DOWNLOAD_PROGRESS,
                                DownloadProgressPayload {
                                    request_id: request_id.map(str::to_owned),
                                    error: None,
                                    model_id: model_id.into(),
                                    total_bytes: total_extracted,
                                    downloaded_bytes: bytes,
                                    status: "extracting".into(),
                                    current_file: (i + 1) as u32,
                                    total_files: files_count as u32,
                                },
                            );
                            last_extracted = bytes;
                            last_extract_at = std::time::Instant::now();
                        }
                    })
                    .map_err(|e| zip_fail(format!("Failed to write extracted file: {}", e)))?;
                }
                // Includes progress within large entries, not just completed files.
                let _ = app.emit(
                    crate::events::DOWNLOAD_PROGRESS,
                    DownloadProgressPayload {
                        request_id: request_id.map(str::to_owned),
                        error: None,
                        model_id: model_id.to_string(),
                        total_bytes: total_extracted,
                        downloaded_bytes: extracted,
                        status: "extracting".to_string(),
                        current_file: (i + 1) as u32,
                        total_files: files_count as u32,
                    },
                );

                // Check for cancellation during extraction.
                if cancel_flag.load(Ordering::Relaxed) {
                    let _ = std::fs::remove_file(&download_path);
                    delete_model_files(&config, &base_dir);
                    return Err("Download cancelled by user".to_string());
                }
            }

            std::fs::remove_file(&download_path).ok();
            log::info!("[DOWNLOAD] Extraction complete.");
        }
    }

    log::info!("[DOWNLOAD] Finished downloading {}", model_id);

    // ── Auto-verify phase ─────────────────────────────────────────────────────
    let expected_fp = active_fingerprint(&active);

    // Only skip verification entirely for non-HuggingFace repos with no hashes.
    // HuggingFace entries without pinned hashes use live LFS pointer metadata.
    if fingerprint_is_empty(&expected_fp) && !is_hf_repo {
        if begin_finish_cancel_flag(model_id, cancel_flag) {
            return Err("Download cancelled by user".into());
        }
        publish_staged_files(&active, &base_dir, &destination)?;
        return Ok(format!("Downloaded to {:?}", destination));
    }

    // Pre-calculate total bytes for progress reporting (all non-directory files).
    let mut total_verify_bytes: u64 = 0;
    for file_spec in &active {
        let file_path = base_dir.join(file_spec.filename);
        if file_path.is_dir() {
            continue;
        }
        if let Ok(meta) = std::fs::metadata(&file_path) {
            total_verify_bytes += meta.len();
        }
    }

    // Hash each file and build the actual fingerprint.
    let mut computed_fp_parts: Vec<String> = Vec::new();
    let mut verified_bytes: u64 = 0;
    let emit_threshold: u64 = 512 * 1024; // emit every 512 KiB

    for (i, file_spec) in active.iter().enumerate() {
        // Pinned registry hashes are authoritative. Only unpinned HuggingFace
        // files fall back to live LFS metadata.
        let expected_hash: String = if !file_spec.sha1.is_empty() {
            file_spec.sha1.to_string()
        } else if is_hf_repo {
            fetch_hf_lfs_sha256(&client, config.repo, config.branch, file_spec.remote_path)
                .await
                .unwrap_or_default()
        } else {
            String::new()
        };

        if expected_hash.is_empty() {
            computed_fp_parts.push(String::new());
            continue;
        }

        let file_path = base_dir.join(file_spec.filename);

        log::info!(
            "[VERIFY] SHA256 for {} ({}/{})...",
            file_spec.filename,
            i + 1,
            files_count
        );

        // Emit initial progress for this file.
        let _ = app.emit(
            crate::events::DOWNLOAD_PROGRESS,
            DownloadProgressPayload {
                request_id: request_id.map(str::to_owned),
                error: None,
                model_id: model_id.to_string(),
                total_bytes: total_verify_bytes,
                downloaded_bytes: verified_bytes,
                status: "verifying".to_string(),
                current_file: (i + 1) as u32,
                total_files: files_count as u32,
            },
        );

        // Archive bytes were checked before extracting directories. Record that
        // verified archive hash rather than trying to hash the directory.
        if file_path.is_dir() {
            computed_fp_parts.push(expected_hash);
            continue;
        }

        let mut file = File::open(&file_path).map_err(|e| {
            download_error_and_cleanup(
                &config,
                &base_dir,
                &format!("Download failed — could not read file for verification ({})", e),
            )
        })?;
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        let mut buffer = [0u8; 65536]; // 64 KiB chunks for speed
        let mut last_emit: u64 = verified_bytes;

        loop {
            let count = file.read(&mut buffer).map_err(|e| {
                download_error_and_cleanup(
                    &config,
                    &base_dir,
                    &format!("Download failed — verification read error ({})", e),
                )
            })?;
            if count == 0 {
                break;
            }
            // Hashing a multi-GB model takes a while; stop as soon as it's cancelled.
            if cancel_flag.load(Ordering::Relaxed) {
                delete_model_files(&config, &base_dir);
                return Err("Download cancelled by user".to_string());
            }
            hasher.update(&buffer[..count]);
            verified_bytes += count as u64;

            if verified_bytes - last_emit > emit_threshold {
                last_emit = verified_bytes;
                let _ = app.emit(
                    crate::events::DOWNLOAD_PROGRESS,
                    DownloadProgressPayload {
                        request_id: request_id.map(str::to_owned),
                        error: None,
                        model_id: model_id.to_string(),
                        total_bytes: total_verify_bytes,
                        downloaded_bytes: verified_bytes,
                        status: "verifying".to_string(),
                        current_file: (i + 1) as u32,
                        total_files: files_count as u32,
                    },
                );
            }
        }

        // Final emit for this file at 100% of bytes processed so far.
        let _ = app.emit(
            crate::events::DOWNLOAD_PROGRESS,
            DownloadProgressPayload {
                request_id: request_id.map(str::to_owned),
                error: None,
                model_id: model_id.to_string(),
                total_bytes: total_verify_bytes,
                downloaded_bytes: verified_bytes,
                status: "verifying".to_string(),
                current_file: (i + 1) as u32,
                total_files: files_count as u32,
            },
        );

        let hash_hex = hex::encode(hasher.finalize());
        log::info!(
            "[VERIFY] {} — Expected: {}, Got: {}",
            file_spec.filename,
            expected_hash,
            hash_hex
        );

        if hash_hex != expected_hash {
            log::warn!("[VERIFY] Hash mismatch! Deleting corrupted files.");
            let msg = format!(
                "Download failed — file may be corrupted ({}). Try again.",
                file_spec.filename
            );
            return Err(download_error_and_cleanup(&config, &base_dir, &msg));
        }

        computed_fp_parts.push(hash_hex);
    }

    // Close cancellation before publishing. A late cancel must never delete a
    // completed install or the previous version of a shared encoder.
    if begin_finish_cancel_flag(model_id, cancel_flag) {
        return Err("Download cancelled by user".into());
    }
    publish_staged_files(&active, &base_dir, &destination)?;

    // All hashes matched — write to verified.json.
    let computed_fp = computed_fp_parts.join("+");
    let now = chrono::Utc::now().to_rfc3339();

    let mut store = load_verified_store();
    store.insert(
        model_id.to_string(),
        VerifiedEntry {
            fingerprint: computed_fp,
            verified_at: now,
            archive_hashes_checked: true,
        },
    );
    save_verified_store(&store);

    log::info!("[VERIFY] {} — all files verified ✅", model_id);

    Ok(format!("Downloaded and verified {:?}", destination))
}

fn encoder_has_other_weights(
    models_dir: &std::path::Path,
    encoder_name: &str,
    deleting: &ModelConfig,
) -> Result<bool, String> {
    let base = encoder_name.trim_end_matches("-encoder.mlmodelc");
    let entries = std::fs::read_dir(models_dir).map_err(|e| format!("Could not inspect models directory: {e}"))?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let is_variant =
            name == format!("{base}.bin") || (name.starts_with(&format!("{base}-q")) && name.ends_with(".bin"));
        if is_variant && !deleting.files.iter().any(|f| f.filename == name) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn encoder_has_standalone_owner(encoder_name: &str, deleting_id: &str) -> bool {
    load_verified_store().keys().any(|id| {
        id != deleting_id
            && id.ends_with("-coreml")
            && get_model_config(id).is_some_and(|config| config.files.iter().any(|file| file.filename == encoder_name))
    })
}

/// Models a finishing recording reads (speaker separation and recognition).
fn meeting_needs_model(model_id: &str) -> bool {
    use crate::commands::model_registry::{DIARIZATION_MODEL_ID, SPEAKER_MODEL_ID};
    model_id == DIARIZATION_MODEL_ID || model_id == SPEAKER_MODEL_ID || model_id == crate::word_align::MODEL_ID
}

#[tauri::command]
pub async fn delete_model(app: AppHandle, model_id: String) -> Result<CommandResult<String>, String> {
    // A NuExtract job maps the weight file until inference finishes.
    use tauri::Manager as _;
    let _nu_operation = if model_id == crate::action_extraction::MODEL_ID {
        Some(
            app.state::<crate::state::AudioState>()
                .begin_exclusive_model_operation()?,
        )
    } else {
        None
    };
    if models_moving() {
        return Ok(CommandResult::err(
            "models_moving",
            "The models folder is being moved; delete once the move finishes.",
        ));
    }
    let config = match get_model_config(&model_id) {
        Some(config) => config,
        None => {
            return Ok(CommandResult::err(
                "model_missing",
                format!("Unknown model ID: {}", model_id),
            ))
        }
    };
    // A meeting being recorded or processed uses the speaker models when it
    // finishes; deleting one halfway would quietly switch it to the fallback.
    if meeting_needs_model(&model_id) {
        use tauri::Manager;
        let state = app.state::<crate::state::AudioState>();
        let busy =
            state.recording_transition_active() || state.recording_handle.lock().map(|h| h.is_some()).unwrap_or(false);
        if busy {
            return Ok(CommandResult::err(
                "model_in_use",
                "A recording is in progress or being processed. Delete this once it has finished.",
            ));
        }
    }
    let models_dir = crate::utils::get_models_dir().map_err(|e| format!("Failed to get models dir: {}", e))?;

    let base_dir = if let Some(subdir) = config.subdirectory {
        models_dir.join(subdir)
    } else {
        models_dir.clone()
    };

    // A bundled encoder is shared by full and quantized weights. A standalone
    // encoder cannot be removed while any installed weights still reference it.
    if model_id.ends_with("-coreml") {
        if let Some(encoder) = config.files.iter().find(|f| f.filename.ends_with("-encoder.mlmodelc")) {
            if encoder_has_other_weights(&models_dir, encoder.filename, &config)? {
                return Ok(CommandResult::err(
                    "model_in_use",
                    "Other installed Whisper models use this CoreML encoder",
                ));
            }
        }
    }

    // Pre-calculate total size for progress reporting.
    let mut total_size: u64 = 0;
    for file_spec in &config.files {
        let file_path = base_dir.join(file_spec.filename);
        if file_path.exists() {
            if let Ok(meta) = std::fs::metadata(&file_path) {
                total_size += meta.len();
            }
        }
    }

    let files_count = config.files.len() as u32;
    let mut deleted_bytes: u64 = 0;

    for (i, file_spec) in config.files.iter().enumerate() {
        // Emit progress before each file deletion.
        let _ = app.emit(
            crate::events::DOWNLOAD_PROGRESS,
            DownloadProgressPayload {
                request_id: None,
                error: None,
                model_id: model_id.clone(),
                total_bytes: total_size,
                downloaded_bytes: deleted_bytes,
                status: "deleting".to_string(),
                current_file: (i + 1) as u32,
                total_files: files_count,
            },
        );

        let file_path = base_dir.join(file_spec.filename);
        if file_path.exists() {
            if file_spec.filename.ends_with("-encoder.mlmodelc")
                && (encoder_has_other_weights(&models_dir, file_spec.filename, &config)?
                    || encoder_has_standalone_owner(file_spec.filename, &model_id))
            {
                continue;
            }
            let size = std::fs::metadata(&file_path).map(|m| m.len()).unwrap_or(0);
            if file_path.is_dir() {
                std::fs::remove_dir_all(&file_path)
                    .map_err(|e| format!("Could not delete {}: {e}", file_path.display()))?;
            } else {
                std::fs::remove_file(&file_path)
                    .map_err(|e| format!("Could not delete {}: {e}", file_path.display()))?;
            }
            deleted_bytes += size;
        }
    }

    if config.subdirectory.is_some() && base_dir.exists() {
        std::fs::remove_dir(&base_dir).map_err(|e| format!("Could not delete {}: {e}", base_dir.display()))?;
    }

    // Verification of other models is independent, including shared encoders.
    let mut store = load_verified_store();
    store.remove(&model_id);
    save_verified_store(&store);

    // Emit final progress so frontend can clean up.
    let _ = app.emit(
        crate::events::DOWNLOAD_PROGRESS,
        DownloadProgressPayload {
            request_id: None,
            error: None,
            model_id: model_id.clone(),
            total_bytes: total_size,
            downloaded_bytes: total_size,
            status: "delete-done".to_string(),
            current_file: files_count,
            total_files: files_count,
        },
    );

    Ok(CommandResult::ok(format!("Deleted model {}", model_id)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::model_registry::ModelFile;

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
        zip.start_file("weights.bin", zip::write::FileOptions::default())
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
        let expected = format!("{:x}", Sha256::digest(&bytes));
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
}

#[cfg(test)]
mod download_integrity_tests {
    use super::*;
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
        let expected = format!("{:x}", Sha256::digest(bytes));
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
        let legacy: VerifiedEntry =
            serde_json::from_str(r#"{"fingerprint":"hash","verified_at":"yesterday"}"#).unwrap();
        assert!(!legacy.archive_hashes_checked);
        std::fs::remove_dir_all(root).unwrap();
    }
}
