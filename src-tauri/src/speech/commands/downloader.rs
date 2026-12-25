use crate::app::lock::Recover as _;
use crate::app::types::CommandResult;
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;
use tauri::{AppHandle, Emitter};

#[cfg(test)]
use std::sync::atomic::AtomicBool;
#[cfg(test)]
use std::time::Duration;
#[cfg(test)]
use zip::ZipArchive;

pub(crate) mod staging;
mod transfer;
mod verify;

pub use staging::{
    any_download_active, begin_models_move, cancel_all_downloads, cancel_download, model_download_active,
    models_moving, scan_and_clean_stale_downloads, ModelsMoveGuard,
};

use super::model_registry::{get_model_config, ModelConfig};
use staging::{
    begin_finish_cancel_flag, cancel_flags, delete_model_files, lock_file_path, register_cancel_flag,
    remove_download_lock, unregister_cancel_flag, write_download_lock,
};
use transfer::download_model_inner;
use verify::{
    active_files, active_fingerprint, failed_recently, fingerprint_is_empty, installed_files, load_verified_store,
    remember_failed, update_verified_store, verify_installed_model_files, VerifiedEntry,
};

#[cfg(test)]
use staging::{
    clean_download_staging, copy_cancellable, download_staging_dir, progress_due, publish_staged_files,
    verify_archive_hash,
};
#[cfg(test)]
use transfer::{copy_local_model_file, create_download_file};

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
    tauri::async_runtime::spawn_blocking(move || get_download_status_blocking(model_ids))
        .await
        .map_err(|e| format!("get_download_status task failed: {e}"))?
}

fn get_download_status_blocking(model_ids: Vec<String>) -> Result<Vec<ModelStatus>, String> {
    let models_dir = crate::app::utils::get_models_dir().map_err(|e| format!("Failed to get models dir: {}", e))?;
    let store = load_verified_store();
    let mut migrated = Vec::new();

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
                            migrated.push((
                                id.clone(),
                                VerifiedEntry {
                                    fingerprint: computed_fp,
                                    verified_at: chrono::Utc::now().to_rfc3339(),
                                    archive_hashes_checked: false,
                                },
                            ));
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

    if !migrated.is_empty() {
        // Merged into the file as it is now: a download or delete may have
        // changed it while this poll was hashing.
        update_verified_store(|current| current.extend(migrated));
    }

    Ok(statuses)
}

#[tauri::command]
pub async fn download_model(app: AppHandle, model_id: String, request_id: Option<String>) -> Result<String, String> {
    get_model_config(&model_id).ok_or_else(|| format!("Unknown model ID: {model_id}"))?;
    let cancel_flag = register_cancel_flag(&model_id, request_id.as_deref())?;
    write_download_lock(&model_id);
    // Hashing, unzipping and copying multi-GB files are blocking work: on an
    // async worker they stalled other commands for the length of a download
    // (audit F17). The whole download runs on a blocking-pool thread, which
    // drives its own network I/O through the runtime.
    let result = {
        let (app, model_id, cancel_flag, request_id) =
            (app.clone(), model_id.clone(), cancel_flag.clone(), request_id.clone());
        tauri::async_runtime::spawn_blocking(move || {
            tauri::async_runtime::block_on(download_model_inner(
                &app,
                &model_id,
                &cancel_flag,
                request_id.as_deref(),
            ))
        })
        .await
        .unwrap_or_else(|e| Err(format!("The download stopped unexpectedly: {e}")))
    };
    crate::app::state::invalidate_downloaded_models();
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
        crate::app::events::DOWNLOAD_PROGRESS,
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
        tauri::async_runtime::spawn_blocking(move || {
            crate::meetings::commands::my_voice::finish_pending_my_voice(&app)
        });
    }
    if cancelled {
        Err("Download cancelled by user".to_string())
    } else {
        result
    }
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
    use crate::speech::commands::model_registry::{DIARIZATION_MODEL_ID, SPEAKER_MODEL_ID};
    model_id == DIARIZATION_MODEL_ID || model_id == SPEAKER_MODEL_ID
}

/// Files a speech engine reads while loading: Whisper weights and CoreML
/// encoders, Granite and Cohere GGUFs.
fn is_speech_model(model_id: &str) -> bool {
    model_id.starts_with("whisper-")
        || crate::speech::gguf_asr::GRANITE_MODELS
            .iter()
            .chain(crate::speech::gguf_asr::COHERE_MODELS)
            .any(|m| m.id == model_id)
}

/// True when `model_id` (a catalog id) is the speech model an engine holds in
/// memory, read from the status snapshots so it never waits on a busy engine.
fn speech_model_loaded(state: &crate::app::state::AudioState, model_id: &str) -> bool {
    use crate::app::types::ASREngine;
    if let Some(list_id) = super::model_registry::whisper_list_id(model_id) {
        return state.whisper_snapshot().model.as_deref() == Some(list_id.as_str());
    }
    [ASREngine::Granite, ASREngine::Cohere]
        .into_iter()
        .filter_map(|engine| state.gguf_snapshot(engine))
        .any(|status| status.loaded && status.model_id.as_deref() == Some(model_id))
}

#[tauri::command]
pub async fn delete_model(app: AppHandle, model_id: String) -> Result<CommandResult<String>, String> {
    // An action-item job maps the weight file until inference finishes.
    use tauri::Manager as _;
    let _nu_operation = if [
        crate::meetings::action_extraction::MODEL_ID,
        crate::meetings::action_extraction::OLD_MODEL_ID,
    ]
    .contains(&model_id.as_str())
    {
        Some(
            app.state::<crate::app::state::AudioState>()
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
        let state = app.state::<crate::app::state::AudioState>();
        let busy =
            state.recording_transition_active() || state.recording_handle.lock().map(|h| h.is_some()).unwrap_or(false);
        if busy {
            return Ok(CommandResult::err(
                "model_in_use",
                "A recording is in progress or being processed. Delete this once it has finished.",
            ));
        }
    }
    // A loaded speech model is unloaded before its files go: otherwise its
    // weights stay in memory, and on Windows a mapped GGUF file can't be
    // removed, which leaves the model half deleted. The exclusive gate refuses
    // while a recording, transcription or load is using a model (a load in
    // progress isn't in the status snapshot yet, so the gate is taken for
    // every speech model), and is held until the files are gone so nothing
    // loads them again meanwhile.
    let _asr_gate = if is_speech_model(&model_id) {
        let state = app.state::<crate::app::state::AudioState>();
        let Ok(gate) = state.begin_exclusive_model_operation() else {
            return Ok(CommandResult::err(
                "model_in_use",
                "A speech model is in use or loading. Delete this once the recording, transcription or load has finished.",
            ));
        };
        if speech_model_loaded(&state, &model_id) {
            state.unload_all_loaded_asr_exclusive(&gate)?;
            state.last_activity_timestamp.store(0, Ordering::Relaxed);
            crate::app::memory::trim_process_memory();
            crate::app::tray::reconcile_model_loaded_tray(&app, &state);
            let _ = app.emit(crate::app::events::MODEL_UNLOADED, ());
        }
        Some(gate)
    } else {
        None
    };
    let models_dir = crate::app::utils::get_models_dir().map_err(|e| format!("Failed to get models dir: {}", e))?;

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
    // Also when a delete stops halfway: some files may already be gone.
    struct InvalidateDownloaded;
    impl Drop for InvalidateDownloaded {
        fn drop(&mut self) {
            crate::app::state::invalidate_downloaded_models();
        }
    }
    let _invalidate = InvalidateDownloaded;

    for (i, file_spec) in config.files.iter().enumerate() {
        // Emit progress before each file deletion.
        let _ = app.emit(
            crate::app::events::DOWNLOAD_PROGRESS,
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
        // Finder and Explorer leave their own files in a folder that was
        // opened; those go too. Anything else keeps the folder, and the model
        // still counts as deleted (its files are gone).
        for junk in [".DS_Store", "Thumbs.db", "desktop.ini"] {
            let _ = std::fs::remove_file(base_dir.join(junk));
        }
        match std::fs::remove_dir(&base_dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty => {
                log::warn!("[DOWNLOAD] Left {}: it holds other files", base_dir.display());
            }
            Err(e) => return Err(format!("Could not delete {}: {e}", base_dir.display())),
        }
    }

    // Verification of other models is independent, including shared encoders.
    update_verified_store(|store| {
        store.remove(&model_id);
    });

    // Emit final progress so frontend can clean up.
    let _ = app.emit(
        crate::app::events::DOWNLOAD_PROGRESS,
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
mod tests;

#[cfg(test)]
mod download_integrity_tests;

#[cfg(test)]
mod delete_loaded_model_tests;

#[cfg(test)]
mod blocking_download_tests {
    /// The download runs as `download_model` runs it: a blocking-pool thread
    /// drives async work through the app's runtime (audit F17). This must not
    /// panic with "Cannot start a runtime from within a runtime".
    #[test]
    fn async_work_can_be_driven_from_a_blocking_pool_thread() {
        let answer = tauri::async_runtime::block_on(async {
            tauri::async_runtime::spawn_blocking(|| {
                tauri::async_runtime::block_on(async {
                    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                    7
                })
            })
            .await
            .unwrap()
        });
        assert_eq!(answer, 7);
    }
}
