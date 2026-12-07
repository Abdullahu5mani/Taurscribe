use super::download_error_and_cleanup;
use super::super::model_registry::{get_model_config, ModelConfig};
use super::staging::{
    begin_finish_cancel_flag, clean_download_staging, copy_cancellable, delete_model_files,
    download_staging_dir, progress_due, publish_staged_files, verify_archive_hash, StagedDownload,
};
use super::verify::{
    active_files, active_fingerprint, fingerprint_is_empty, update_verified_store,
    VerifiedEntry,
};
use futures_util::StreamExt;
use reqwest::Client;
use std::fs::File;
use std::io::{Read, Write};
use std::time::Duration;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, Emitter};
use zip::ZipArchive;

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

pub(super) fn copy_local_model_file(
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

/// Creates a file to download into. On failure the error goes through `fail`
/// (which cleans up the model's other files and tells the UI) rather than
/// straight back to the caller.
pub(super) fn create_download_file(path: &std::path::Path, fail: impl FnOnce(&str) -> String) -> Result<File, String> {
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

async fn resolve_expected_hash(
    pinned_sha: &str,
    is_hf_repo: bool,
    filename: &str,
    fetch_hf_sha: impl std::future::Future<Output = Option<String>>,
    fail: impl FnOnce(&str) -> String,
) -> Result<String, String> {
    if !pinned_sha.is_empty() {
        return Ok(pinned_sha.to_string());
    }
    if is_hf_repo {
        return fetch_hf_sha
            .await
            .filter(|hash| !hash.is_empty())
            .ok_or_else(|| {
                fail(&format!(
                    "Download failed — could not fetch verification hash for {}",
                    filename
                ))
            });
    }
    Ok(String::new())
}

#[allow(clippy::too_many_arguments)]
fn emit_download_progress(
    app: &AppHandle,
    request_id: Option<&str>,
    model_id: &str,
    total_bytes: u64,
    downloaded_bytes: u64,
    status: &str,
    current_file: u32,
    total_files: u32,
) {
    let _ = app.emit(
        crate::events::DOWNLOAD_PROGRESS,
        super::DownloadProgressPayload {
            request_id: request_id.map(str::to_owned),
            error: None,
            model_id: model_id.to_string(),
            total_bytes,
            downloaded_bytes,
            status: status.to_string(),
            current_file,
            total_files,
        },
    );
}

pub(super) async fn download_model_inner(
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

    let fail = |message: &str| download_error_and_cleanup(&config, &base_dir, message);

    // ── Download phase ────────────────────────────────────────────────────────
    for (i, file_spec) in active.iter().enumerate() {
        let is_zip = file_spec.remote_path.ends_with(".zip");
        let download_path = if is_zip {
            base_dir.join(format!("{}.zip", file_spec.filename))
        } else {
            base_dir.join(file_spec.filename)
        };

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
                emit_download_progress(
                    app,
                    request_id,
                    model_id,
                    total,
                    bytes,
                    "copying",
                    (i + 1) as u32,
                    files_count as u32,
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
            emit_download_progress(
                app,
                request_id,
                model_id,
                copied,
                copied,
                "copying",
                (i + 1) as u32,
                files_count as u32,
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
                    emit_download_progress(
                        app,
                        request_id,
                        model_id,
                        total_size,
                        downloaded,
                        "downloading",
                        (i + 1) as u32,
                        files_count as u32,
                    );
                }
            }
            drop(file);
        }

        if is_zip {
            let archive_bytes = std::fs::metadata(&download_path).map_err(|e| e.to_string())?.len();
            let emit_hash = |bytes| {
                emit_download_progress(
                    app,
                    request_id,
                    model_id,
                    archive_bytes,
                    bytes,
                    "verifying",
                    (i + 1) as u32,
                    files_count as u32,
                );
            };
            emit_hash(0);
            let expected = resolve_expected_hash(
                file_spec.sha1,
                is_hf_repo,
                file_spec.filename,
                fetch_hf_lfs_sha256(&client, config.repo, config.branch, file_spec.remote_path),
                |msg| fail(msg),
            )
            .await?;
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
            emit_download_progress(
                app,
                request_id,
                model_id,
                0,
                0,
                "extracting",
                (i + 1) as u32,
                files_count as u32,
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
                            emit_download_progress(
                                app,
                                request_id,
                                model_id,
                                total_extracted,
                                bytes,
                                "extracting",
                                (i + 1) as u32,
                                files_count as u32,
                            );
                            last_extracted = bytes;
                            last_extract_at = std::time::Instant::now();
                        }
                    })
                    .map_err(|e| zip_fail(format!("Failed to write extracted file: {}", e)))?;
                }
                // Includes progress within large entries, not just completed files.
                emit_download_progress(
                    app,
                    request_id,
                    model_id,
                    total_extracted,
                    extracted,
                    "extracting",
                    (i + 1) as u32,
                    files_count as u32,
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
        let expected_hash = resolve_expected_hash(
            file_spec.sha1,
            is_hf_repo,
            file_spec.filename,
            fetch_hf_lfs_sha256(&client, config.repo, config.branch, file_spec.remote_path),
            |msg| fail(msg),
        )
        .await?;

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
        emit_download_progress(
            app,
            request_id,
            model_id,
            total_verify_bytes,
            verified_bytes,
            "verifying",
            (i + 1) as u32,
            files_count as u32,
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
                emit_download_progress(
                    app,
                    request_id,
                    model_id,
                    total_verify_bytes,
                    verified_bytes,
                    "verifying",
                    (i + 1) as u32,
                    files_count as u32,
                );
            }
        }

        // Final emit for this file at 100% of bytes processed so far.
        emit_download_progress(
            app,
            request_id,
            model_id,
            total_verify_bytes,
            verified_bytes,
            "verifying",
            (i + 1) as u32,
            files_count as u32,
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

    update_verified_store(|store| {
        store.insert(
            model_id.to_string(),
            VerifiedEntry {
                fingerprint: computed_fp,
                verified_at: now,
                archive_hashes_checked: true,
            },
        );
    });

    log::info!("[VERIFY] {} — all files verified ✅", model_id);

    Ok(format!("Downloaded and verified {:?}", destination))
}

#[cfg(test)]
mod tests {
    use super::resolve_expected_hash;

    #[tokio::test]
    async fn unpinned_hf_file_fails_when_lfs_hash_lookup_returns_none() {
        let mut failed_message = None;
        let err = resolve_expected_hash("", true, "model.bin", async { None }, |msg| {
            failed_message = Some(msg.to_string());
            format!("cleaned: {msg}")
        })
        .await
        .unwrap_err();
        assert!(err.starts_with("cleaned:"));
        assert!(failed_message.unwrap().contains("model.bin"));
    }

    #[tokio::test]
    async fn unpinned_hf_file_uses_lfs_hash_and_non_hf_keeps_empty_skip() {
        async fn unused_fetch() -> Option<String> {
            unreachable!("should not fetch")
        }

        let hash = "a".repeat(64);
        let expected = resolve_expected_hash(
            "",
            true,
            "model.bin",
            {
                let hash = hash.clone();
                async move { Some(hash) }
            },
            |_| unreachable!(),
        )
        .await
        .unwrap();
        assert_eq!(expected, hash);

        let non_hf = resolve_expected_hash("", false, "model.bin", unused_fetch(), |_| unreachable!())
            .await
            .unwrap();
        assert!(non_hf.is_empty());

        let pinned = resolve_expected_hash("deadbeef", true, "model.bin", unused_fetch(), |_| unreachable!())
            .await
            .unwrap();
        assert_eq!(pinned, "deadbeef");
    }
}
