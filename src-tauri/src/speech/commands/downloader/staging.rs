use super::super::model_registry::ModelConfig;
use crate::app::lock::Recover as _;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

// ── Cancellation registry ─────────────────────────────────────────────────────

pub(crate) struct DownloadCancelState {
    flag: Arc<AtomicBool>,
    pub(crate) finishing: bool,
    request_id: Option<String>,
}

static CANCEL_FLAGS: OnceLock<Mutex<HashMap<String, DownloadCancelState>>> = OnceLock::new();

pub(super) fn cancel_flags() -> &'static Mutex<HashMap<String, DownloadCancelState>> {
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

pub(super) fn register_cancel_flag(model_id: &str, request_id: Option<&str>) -> Result<Arc<AtomicBool>, String> {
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

pub(super) fn begin_finish_cancel_flag(model_id: &str, flag: &Arc<AtomicBool>) -> bool {
    let mut flags = cancel_flags().lock_or_recover();
    if let Some(active) = flags.get_mut(model_id) {
        if Arc::ptr_eq(&active.flag, flag) {
            active.finishing = true;
            return flag.load(Ordering::Relaxed);
        }
    }
    false
}

pub(super) fn unregister_cancel_flag(model_id: &str, flag: &Arc<AtomicBool>) {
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
pub(crate) struct StagedDownload(pub(crate) std::path::PathBuf);
impl Drop for StagedDownload {
    fn drop(&mut self) {
        if let Err(error) = clean_download_staging(&self.0) {
            log::warn!("[DOWNLOAD] {error}");
        }
    }
}
pub(super) fn clean_download_staging(path: &std::path::Path) -> Result<(), String> {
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

pub(super) fn download_staging_dir(models: &std::path::Path, model_id: &str) -> std::path::PathBuf {
    models.join(format!(".download-{model_id}"))
}

pub(super) fn publish_staged_files(
    files: &[&super::super::model_registry::ModelFile],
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
        // Every file is put back, even after one can't be: stopping at the
        // first would leave a mix of old and new files.
        let mut restore_errors: Vec<String> = Vec::new();
        for (target, previous) in installed.into_iter().rev() {
            if target.is_dir() {
                let _ = std::fs::remove_dir_all(&target);
            } else {
                let _ = std::fs::remove_file(&target);
            }
            if let Some(previous) = previous {
                if let Err(e) = std::fs::rename(&previous, &target) {
                    restore_errors.push(format!(
                        "Could not restore {}: {e}; previous copy retained at {}",
                        target.display(),
                        previous.display()
                    ));
                }
            }
        }
        if !restore_errors.is_empty() {
            return Err(restore_errors.join("; "));
        }
    }
    if result.is_ok() {
        let _ = std::fs::remove_dir_all(&backup);
    }
    result
}

pub(super) fn verify_archive_hash(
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
    if hex::encode(hash.finalize()) != expected {
        return Err("Download failed — archive hash mismatch".into());
    }
    Ok(())
}

pub(super) fn copy_cancellable(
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

pub(super) fn progress_due(bytes: u64, last_bytes: u64, elapsed: Duration) -> bool {
    bytes != last_bytes && (bytes.saturating_sub(last_bytes) >= 512 * 1024 || elapsed >= Duration::from_millis(250))
}

/// Delete files from this attempt's staging directory on cancel/hash mismatch.
/// Callers must never pass the published models directory here.
pub(super) fn delete_model_files(config: &ModelConfig, base_dir: &std::path::Path) {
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

pub(super) fn lock_file_path(model_id: &str) -> Option<std::path::PathBuf> {
    crate::app::utils::get_models_dir()
        .ok()
        .map(|d| d.join(format!("{}.downloading", model_id)))
}

pub(super) fn write_download_lock(model_id: &str) {
    if let Some(path) = lock_file_path(model_id) {
        let _ = std::fs::write(&path, model_id);
    }
}

pub(super) fn remove_download_lock(model_id: &str) {
    if let Some(path) = lock_file_path(model_id) {
        let _ = std::fs::remove_file(&path);
    }
}

/// Called once at app startup.  Finds any leftover `*.downloading` sentinel
/// files (from a crash or force-quit during a previous download), wipes the
/// associated partial model files, and removes the sentinel.
pub fn scan_and_clean_stale_downloads() {
    let models_dir = match crate::app::utils::get_models_dir() {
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
        if super::super::model_registry::get_model_config(model_id).is_some() {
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
