//! Factory reset: clears the app's data now or on the next launch.
use crate::lock::Recover as _;
use crate::state::AudioState;
use crate::types::{ASREngine, AppState, HotkeyBinding};
use dirs::data_local_dir;
use std::fs;
use std::path::{Path, PathBuf};

fn factory_reset_marker_path() -> Result<std::path::PathBuf, String> {
    let app_data = data_local_dir().ok_or_else(|| "Could not find app data directory".to_string())?;
    Ok(app_data.join("taurscribe-factory-reset-pending"))
}

fn remove_path_with_retries(path: &Path) -> Result<(), String> {
    const MAX_ATTEMPTS: u32 = 10;

    if !path.exists() {
        return Ok(());
    }

    let is_dir = path.is_dir();
    let kind = if is_dir { "directory" } else { "file" };
    let mut last_error = None;

    for attempt in 1..=MAX_ATTEMPTS {
        let result = if is_dir {
            fs::remove_dir_all(path)
        } else {
            fs::remove_file(path)
        };

        match result {
            Ok(()) => return Ok(()),
            Err(_) if !path.exists() => return Ok(()),
            Err(err) => {
                last_error = Some(err);
                if attempt < MAX_ATTEMPTS {
                    std::thread::sleep(std::time::Duration::from_millis(200 * attempt as u64));
                }
            }
        }
    }

    let message = last_error
        .map(|err| err.to_string())
        .unwrap_or_else(|| "unknown error".to_string());
    Err(format!("Failed to remove {kind} at {}: {}", path.display(), message))
}

/// True for the app's own program files when `base` is the folder it was
/// installed in. The Windows installer puts taurscribe.exe and its DLLs in
/// %LOCALAPPDATA%\Taurscribe, the same folder as the app's data, and the
/// launch running the reset has them open, so deleting them always fails.
fn is_program_file(base: &Path, program_dir: Option<&Path>, entry: &Path) -> bool {
    let Some(program_dir) = program_dir else {
        return false;
    };
    let same = |a: &Path, b: &Path| match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };
    if !same(base, program_dir) || !entry.is_file() {
        return false;
    }
    entry
        .extension()
        .map(|ext| ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("dll"))
        .unwrap_or(false)
}

/// The folder holding the running executable.
fn program_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(Path::to_path_buf)
}

fn clear_app_data_root(base: &Path, program_dir: Option<&Path>) -> Result<(), String> {
    if !base.exists() {
        return Ok(());
    }
    // Deleting the whole folder would take uninstall.exe and any DLL not yet
    // loaded with it before failing on the running exe.
    if program_dir.is_some_and(|dir| fs::canonicalize(dir).ok() == fs::canonicalize(base).ok()) {
        return clear_app_data_root_runtime_safe(base, program_dir);
    }

    #[cfg(target_os = "windows")]
    {
        if let Err(root_err) = remove_path_with_retries(base) {
            log::warn!(
                "[RESET] Full directory delete failed for {}: {}. Falling back to entry-by-entry cleanup.",
                base.display(),
                root_err
            );
            clear_app_data_root_runtime_safe(base, program_dir)?;
            return Ok(());
        }
        return Ok(());
    }

    #[cfg(not(target_os = "windows"))]
    remove_path_with_retries(base)
}

fn clear_app_data_root_runtime_safe(base: &Path, program_dir: Option<&Path>) -> Result<(), String> {
    if !base.exists() {
        return Ok(());
    }

    let entries =
        fs::read_dir(base).map_err(|e| format!("Failed to read app data directory {}: {}", base.display(), e))?;

    for entry in entries {
        let entry = entry.map_err(|e| format!("Failed to inspect app data directory {}: {}", base.display(), e))?;
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();

        // WebView2 caches can remain locked briefly on Windows during reset /
        // relaunch. They are disposable, so we skip them instead of failing the
        // entire factory reset.
        if name.to_ascii_lowercase().starts_with("ebwebview") {
            continue;
        }
        if is_program_file(base, program_dir, &path) {
            continue;
        }

        remove_path_with_retries(&path)?;
    }

    // If only a skipped cache directory remains, don't fail the reset on
    // Windows just because the root folder itself still exists.
    #[cfg(target_os = "windows")]
    match fs::read_dir(base) {
        Ok(mut remaining) => {
            if remaining.next().is_none() {
                let _ = fs::remove_dir(base);
            }
        }
        Err(_) if !base.exists() => {}
        Err(err) => {
            return Err(format!(
                "Failed to verify app data directory {} after cleanup: {}",
                base.display(),
                err
            ));
        }
    }

    Ok(())
}

/// Deletes CoreML encoder bundles (.mlmodelc) in the app's own models folder.
/// The bundles can hold locked sub-files on macOS that make deleting the
/// parent fail. A custom models folder (Storage) is left alone: the reset
/// promises not to touch it, and a symlinked default folder points at one.
fn remove_app_coreml_bundles(models_dir: &Path) {
    let is_real_dir = fs::symlink_metadata(models_dir).map(|m| m.is_dir()).unwrap_or(false);
    if !is_real_dir {
        return;
    }
    if let Ok(entries) = fs::read_dir(models_dir) {
        for entry in entries.filter_map(|e| e.ok()) {
            let path = entry.path();
            let is_bundle = entry.file_type().map(|t| t.is_dir()).unwrap_or(false)
                && entry.file_name().to_string_lossy().ends_with(".mlmodelc");
            if is_bundle {
                let _ = fs::remove_dir_all(&path);
                log::info!("[RESET] Removed CoreML encoder: {}", path.display());
            }
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct ResetManifest {
    managed_files: Vec<PathBuf>,
}

/// Custom storage may be shared with other files. Capture only the paths owned
/// by our database and model catalogue before resetting the storage mapping.
/// The registry id of a Whisper weights file, if the app manages it.
/// Registry ids use dashes where file names use dots ("ggml-base.en-q5_1.bin"
/// is "whisper-base-en-q5_1"), and the file must be one the model lists.
fn whisper_file_model_id(name: &str) -> Option<String> {
    let stem = name.strip_prefix("ggml-")?.strip_suffix(".bin")?;
    let id = format!("whisper-{}", stem.replace('.', "-"));
    let config = crate::commands::model_registry::get_model_config(&id)?;
    config.files.iter().any(|file| file.filename == name).then_some(id)
}

fn owned_recording_files(recordings: &Path) -> Result<Vec<PathBuf>, String> {
    let mut paths = Vec::new();
    for folder in ["audio", "snippets", "voicebank", "continuation"] {
        let entries = match fs::read_dir(recordings.join(folder)) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("Could not inspect {folder} before resetting: {e}")),
        };
        for entry in entries {
            let entry = entry.map_err(|e| e.to_string())?;
            if !entry.file_type().map_err(|e| e.to_string())?.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let owned = if folder == "continuation" {
                name == "pending.json"
                    || name
                        .strip_prefix("meeting_")
                        .and_then(|n| n.strip_suffix(".wav"))
                        .is_some_and(|id| id.parse::<i64>().is_ok())
            } else {
                name.starts_with("meeting_")
                    || name.starts_with("snippet_")
                    || name.starts_with("sample-")
                    || name.starts_with("voice-")
                    || name.starts_with("import_")
                    || (folder == "audio"
                        && name
                            .strip_prefix("dictation_")
                            .and_then(|name| name.strip_suffix(".wav"))
                            .is_some_and(|id| id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit())))
            };
            if owned {
                paths.push(entry.path());
            }
        }
    }
    Ok(paths)
}

fn custom_reset_manifest() -> Result<ResetManifest, String> {
    let mut managed_files = Vec::new();
    let recordings = crate::storage::current_dir(crate::storage::Area::Recordings)?;
    let default_recordings = crate::storage::default_dir(crate::storage::Area::Recordings)?;
    if recordings != default_recordings {
        if !recordings.exists() {
            return Err("Reconnect the custom recordings drive before resetting app data".into());
        }
        let conn = crate::commands::meetings::open_connection()?;
        for (table, column, json) in [
            ("meetings", "audio_path", false),
            ("transcriptions", "review_audio_path", false),
            ("meeting_turns", "snippet_path", false),
            ("meeting_turns", "candidate_snippets", true),
            ("speaker_vault", "snippet_path", false),
            ("speaker_vault", "candidate_snippets", true),
            ("speaker_voiceprints", "clip_path", false),
        ] {
            let Ok(mut statement) = conn.prepare(&format!("SELECT {column} FROM {table} WHERE {column} IS NOT NULL"))
            else {
                continue;
            };
            let rows = statement
                .query_map([], |row| row.get::<_, String>(0))
                .map_err(|e| e.to_string())?;
            for value in rows {
                let value = value.map_err(|e| e.to_string())?;
                let paths = if json {
                    serde_json::from_str::<Vec<String>>(&value).unwrap_or_default()
                } else {
                    vec![value]
                };
                for path in paths {
                    let path = PathBuf::from(path);
                    if path.starts_with(&recordings) && path.is_file() {
                        managed_files.push(path);
                    }
                }
            }
        }
    }
    if recordings != default_recordings {
        managed_files.extend(owned_recording_files(&recordings)?);
    }
    let models = crate::storage::current_dir(crate::storage::Area::Models)?;
    if models != crate::storage::default_dir(crate::storage::Area::Models)? {
        if !models.exists() {
            return Err("Reconnect the custom models drive before resetting app data".into());
        }
        for entry in fs::read_dir(&models).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let known = whisper_file_model_id(&name).is_some()
                || (!name.starts_with("ggml-") && crate::commands::model_registry::get_model_config(&name).is_some())
                || matches!(
                    name.as_str(),
                    "flowscribe_v3" | "speaker" | "diarization-nemotron3" | "verified.json"
                )
                || name.ends_with(".downloading")
                || (name.starts_with("ggml-") && name.ends_with("-encoder.mlmodelc"));
            if known {
                managed_files.push(entry.path());
            }
        }
    }
    managed_files.sort();
    managed_files.dedup();
    Ok(ResetManifest { managed_files })
}

/// Runs a pending factory reset: clears the app's folders under `local` (and
/// `roaming`, where settings.json lives on Windows), then removes `marker`.
/// On failure the marker stays, so the reset retries on the next launch.
fn run_pending_factory_reset(
    marker: &Path,
    local: &Path,
    roaming: Option<&Path>,
    program_dir: Option<&Path>,
) -> Result<bool, String> {
    if !marker.exists() {
        return Ok(false);
    }
    let manifest = fs::read(marker)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<ResetManifest>(&bytes).ok())
        .unwrap_or_default();
    for path in &manifest.managed_files {
        remove_path_with_retries(path)?;
    }
    log::info!("[RESET] Pending factory reset detected. Clearing app data before startup...");
    for name in ["Taurscribe", "taurscribe"] {
        remove_app_coreml_bundles(&local.join(name).join("models"));
        clear_app_data_root(&local.join(name), program_dir)?;
    }
    if let Some(roaming) = roaming {
        for name in ["taurscribe", "Taurscribe"] {
            let _ = clear_app_data_root(&roaming.join(name), program_dir);
        }
    }
    remove_path_with_retries(marker)?;
    log::info!("[RESET] Factory reset completed successfully.");
    Ok(true)
}

/// Set when this launch finished a factory reset, until the page has cleared
/// the webview's own storage (which lives outside the app's data folders).
static RESET_THIS_LAUNCH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// True when this launch finished a pending reset. Runs before the log file
/// is open (the reset would delete it), so the caller logs the outcome.
pub fn perform_pending_factory_reset_on_startup() -> Result<bool, String> {
    if crate::test_profile::identifier()?.is_some() {
        return Ok(false);
    }
    let marker_path = factory_reset_marker_path()?;
    let app_data = data_local_dir().ok_or_else(|| "Could not find app data directory".to_string())?;
    let program = program_dir();
    let done = run_pending_factory_reset(&marker_path, &app_data, dirs::data_dir().as_deref(), program.as_deref())?;
    if done {
        RESET_THIS_LAUNCH.store(true, std::sync::atomic::Ordering::Release);
    }
    Ok(done)
}

/// True once, on the first call after a launch that finished a factory reset.
#[tauri::command]
pub fn take_factory_reset_completed() -> bool {
    RESET_THIS_LAUNCH.swap(false, std::sync::atomic::Ordering::AcqRel)
}

/// Unloads loaded models, resets in-memory runtime state, updates the tray/overlay,
/// and removes CoreML encoder bundles off the async worker thread.
fn unload_and_reset_runtime(state: &AudioState, app: &tauri::AppHandle) {
    if let Ok(mut whisper) = state.whisper.lock() {
        whisper.unload();
    }
    if let Ok(mut granite) = state.granite.lock() {
        granite.unload();
    }
    if let Ok(mut cohere) = state.cohere.lock() {
        cohere.unload();
    }
    if let Ok(mut llm) = state.llm.lock() {
        *llm = None;
    }
    if let Ok(mut transcript) = state.session_transcript.lock() {
        transcript.clear();
    }
    if let Ok(mut last_recording_path) = state.last_recording_path.lock() {
        *last_recording_path = None;
    }
    if let Ok(mut active_engine) = state.active_engine.lock() {
        *active_engine = ASREngine::Whisper;
    }
    if let Ok(mut selected_input_device) = state.selected_input_device.lock() {
        *selected_input_device = None;
    }
    if let Ok(mut hotkey_config) = state.hotkey_config.write() {
        *hotkey_config = HotkeyBinding::default();
    }
    if let Ok(mut close_behavior) = state.close_behavior.lock() {
        *close_behavior = crate::types::CloseBehavior::Tray;
    }
    state
        .hotkey_suppressed
        .store(false, std::sync::atomic::Ordering::Relaxed);
    state
        .recording_paused
        .store(false, std::sync::atomic::Ordering::Relaxed);

    let _ = crate::system_audio::unmute();
    state.model_loaded.store(false, std::sync::atomic::Ordering::Relaxed);
    let _ = crate::tray::update_tray_icon(app, AppState::Ready);
    crate::tray::update_tray_model_item(app, false);
    crate::overlay::hide(app);

    // Delete CoreML encoder bundles now, while the engines are unloaded: they
    // can have locked sub-files on macOS that survive the full wipe.
    if let Ok(models_dir) = crate::storage::default_dir(crate::storage::Area::Models) {
        remove_app_coreml_bundles(&models_dir);
    }
}

/// Deletes all persisted app data (models, settings, history, temp) and relaunches.
/// This is a full "factory reset".
#[tauri::command]
pub async fn factory_reset_app_data(
    app: tauri::AppHandle,
    state: tauri::State<'_, AudioState>,
) -> Result<bool, String> {
    if crate::test_profile::identifier()?.is_some() {
        return Err(
            "Factory reset is disabled in disposable harness profiles; remove the profile after the app exits".into(),
        );
    }
    if state.recording_handle.lock_or_recover().is_some() {
        return Err("Stop the current recording before running a factory reset.".to_string());
    }

    if super::file_transcription::file_job_active() {
        return Err("Wait for file transcription to finish before resetting.".into());
    }
    let _transition = state.begin_recording_transition()?;
    let _operation = state.begin_exclusive_model_operation()?;
    let manifest = tauri::async_runtime::spawn_blocking(custom_reset_manifest)
        .await
        .map_err(|e| format!("Factory reset manifest task failed: {e}"))??;

    // Signal any in-progress downloads to cancel so they clean up partial files
    // before the process is killed by app.restart().
    crate::commands::downloader::cancel_all_downloads();
    // Async wait: blocking here would hold one of the runtime's worker threads.
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;

    let state_for_reset = state.inner().clone();
    let app_for_reset = app.clone();
    let restart_needed = tauri::async_runtime::spawn_blocking(move || -> Result<bool, String> {
        unload_and_reset_runtime(&state_for_reset, &app_for_reset);

        if cfg!(debug_assertions) {
            let app_data = data_local_dir().ok_or_else(|| "Could not find app data directory".to_string())?;
            for path in &manifest.managed_files {
                remove_path_with_retries(path)?;
            }
            for name in ["Taurscribe", "taurscribe"] {
                clear_app_data_root_runtime_safe(&app_data.join(name), program_dir().as_deref())?;
            }
            return Ok(false);
        }

        let marker_path = factory_reset_marker_path()?;
        fs::write(&marker_path, serde_json::to_vec(&manifest).map_err(|e| e.to_string())?).map_err(|e| {
            format!(
                "Failed to create factory reset marker at {}: {}",
                marker_path.display(),
                e
            )
        })?;
        Ok(true)
    })
    .await
    .map_err(|e| format!("Factory reset cleanup task failed: {e}"))??;

    if !restart_needed {
        return Ok(false);
    }

    // On Windows, app.restart() spawns the new process before exiting, so the new
    // instance starts while tauri-plugin-single-instance's mutex is still held by
    // the current process. The new instance sees an existing instance, sends a focus
    // signal, and immediately exits — so the app just closes with nothing happening.
    //
    // Fix: use a hidden PowerShell helper that waits for this process to fully exit
    // (releasing the single-instance mutex) before spawning the new instance.
    // Use the full system path — Tauri apps run with a restricted PATH on Windows.
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let exe = std::env::current_exe().map_err(|e| format!("Failed to get current exe path: {}", e))?;
        let pid = std::process::id();
        let exe_str = exe.to_string_lossy().replace('\'', "''");
        let script = format!(
            "while (Get-Process -Id {} -ErrorAction SilentlyContinue) {{ Start-Sleep -Milliseconds 100 }}; Start-Process -FilePath '{}'",
            pid, exe_str
        );
        // Resolve powershell.exe via %SYSTEMROOT% — never rely on PATH in packaged apps.
        let sysroot = std::env::var("SYSTEMROOT").unwrap_or_else(|_| r"C:\Windows".to_string());
        let powershell = format!(r"{}\System32\WindowsPowerShell\v1.0\powershell.exe", sysroot);
        std::process::Command::new(&powershell)
            .args([
                "-WindowStyle",
                "Hidden",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &script,
            ])
            .creation_flags(0x08000000) // CREATE_NO_WINDOW
            .spawn()
            .map_err(|e| format!("Failed to spawn restart helper: {}", e))?;
        // exit() skips RunEvent::Exit, so release what it would: a Syncthing
        // helper left running keeps files open in the folder the next
        // launch's reset deletes, and that reset then fails part way.
        crate::release_outside_resources();
        std::process::exit(0);
    }
    #[cfg(not(target_os = "windows"))]
    app.restart();
}

#[cfg(test)]
mod factory_reset_tests {
    use super::*;

    #[test]
    fn custom_reset_removes_retained_dictations_and_preserves_unrelated_audio() {
        let root = std::env::temp_dir().join(format!("reset-dictation-{}", rand::random::<u64>()));
        let custom = root.join("custom");
        let audio = custom.join("audio");
        fs::create_dir_all(&audio).unwrap();
        // A retained dictation can outlive its history row after a failed save.
        let dictation = audio.join("dictation_0123456789abcdef0123456789abcdef.wav");
        let unrelated = audio.join("dictation_notes.wav");
        let malformed = audio.join("dictation_0123456789abcdef0123456789abcdef.mp3");
        for path in [&dictation, &unrelated, &malformed] {
            fs::write(path, b"fixture").unwrap();
        }
        let manifest = ResetManifest {
            managed_files: owned_recording_files(&custom).unwrap(),
        };
        assert!(manifest.managed_files.contains(&dictation));
        assert!(!manifest.managed_files.contains(&unrelated));
        assert!(!manifest.managed_files.contains(&malformed));
        let marker = root.join("reset.json");
        fs::write(&marker, serde_json::to_vec(&manifest).unwrap()).unwrap();
        run_pending_factory_reset(&marker, &root.join("local"), None, None).unwrap();
        assert!(!dictation.exists());
        assert!(unrelated.exists());
        assert!(malformed.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn custom_reset_includes_retained_call_audio_but_preserves_unrelated_files() {
        let root = std::env::temp_dir().join(format!("reset-continuation-{}", rand::random::<u64>()));
        let custom = root.join("custom");
        let continuation = custom.join("continuation");
        fs::create_dir_all(&continuation).unwrap();
        let wav = continuation.join("meeting_7.wav");
        let pending = continuation.join("pending.json");
        let unrelated = continuation.join("meeting_notes.wav");
        for path in [&wav, &pending, &unrelated] {
            fs::write(path, b"fixture").unwrap();
        }
        let manifest = ResetManifest {
            managed_files: owned_recording_files(&custom).unwrap(),
        };
        assert!(manifest.managed_files.contains(&wav));
        assert!(manifest.managed_files.contains(&pending));
        assert!(!manifest.managed_files.contains(&unrelated));
        let marker = root.join("reset.json");
        fs::write(&marker, serde_json::to_vec(&manifest).unwrap()).unwrap();
        run_pending_factory_reset(&marker, &root.join("local"), None, None).unwrap();
        assert!(!wav.exists());
        assert!(!pending.exists());
        assert!(unrelated.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn english_only_whisper_files_are_recognised_as_app_managed() {
        assert_eq!(
            whisper_file_model_id("ggml-base.en-q5_1.bin").as_deref(),
            Some("whisper-base-en-q5_1")
        );
        assert_eq!(
            whisper_file_model_id("ggml-small.en.bin").as_deref(),
            Some("whisper-small-en")
        );
        assert_eq!(whisper_file_model_id("ggml-tiny.bin").as_deref(), Some("whisper-tiny"));
        assert_eq!(
            whisper_file_model_id("ggml-large-v3-turbo-q5_0.bin").as_deref(),
            Some("whisper-large-v3-turbo-q5_0")
        );
        // Not a file the registry lists: the user's own file stays.
        assert_eq!(whisper_file_model_id("ggml-my-finetune.bin"), None);
        assert_eq!(whisper_file_model_id("notes.txt"), None);
    }

    /// A fresh folder, deleted when dropped.
    struct Scratch(std::path::PathBuf);
    impl Scratch {
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn tempdir() -> Scratch {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("taurscribe-reset-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn tree(root: &Path) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
        let local = root.join("local");
        let roaming = root.join("roaming");
        let marker = local.join("taurscribe-factory-reset-pending");
        for dir in [
            local.join("Taurscribe/models/ggml-base.en-encoder.mlmodelc/weights"),
            local.join("Taurscribe/meetings"),
            local.join("OtherApp"),
            roaming.join("taurscribe"),
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(local.join("Taurscribe/history.db"), b"rows").unwrap();
        fs::write(local.join("OtherApp/keep.txt"), b"keep").unwrap();
        fs::write(roaming.join("taurscribe/settings.json"), b"{}").unwrap();
        (local, roaming, marker)
    }

    #[test]
    fn reset_manifest_removes_managed_custom_data_and_preserves_unrelated_files() {
        let tmp = tempdir();
        let (local, roaming, marker) = tree(tmp.path());
        let custom = tmp.path().join("custom");
        fs::create_dir_all(&custom).unwrap();
        let managed = custom.join("sample-owned.wav");
        let unrelated = custom.join("keep.wav");
        fs::write(&managed, b"owned").unwrap();
        fs::write(&unrelated, b"original").unwrap();
        let manifest = ResetManifest {
            managed_files: vec![managed.clone()],
        };
        fs::write(&marker, serde_json::to_vec(&manifest).unwrap()).unwrap();
        assert!(run_pending_factory_reset(&marker, &local, Some(&roaming), None).unwrap());
        assert!(!managed.exists());
        assert_eq!(fs::read(unrelated).unwrap(), b"original");
        assert!(!marker.exists());
    }

    #[test]
    fn a_pending_reset_clears_only_the_apps_folders_then_the_marker() {
        let tmp = tempdir();
        let (local, roaming, marker) = tree(tmp.path());
        fs::write(&marker, b"pending").unwrap();

        assert!(run_pending_factory_reset(&marker, &local, Some(&roaming), None).unwrap());
        assert!(!local.join("Taurscribe").exists(), "app data deleted");
        assert!(!roaming.join("taurscribe").exists(), "settings deleted");
        assert!(!marker.exists(), "marker removed");
        assert_eq!(
            fs::read(local.join("OtherApp/keep.txt")).unwrap(),
            b"keep",
            "other apps untouched"
        );
    }

    #[test]
    fn without_a_marker_nothing_is_deleted() {
        let tmp = tempdir();
        let (local, roaming, marker) = tree(tmp.path());
        assert!(!run_pending_factory_reset(&marker, &local, Some(&roaming), None).unwrap());
        assert!(local.join("Taurscribe/history.db").exists());
        assert!(roaming.join("taurscribe/settings.json").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_reset_never_reaches_through_a_symlinked_models_folder() {
        // The user's setup: Taurscribe/models is a symlink to a folder on
        // another drive. The reset removes the link, never what it points to.
        let tmp = tempdir();
        let (local, roaming, marker) = tree(tmp.path());
        let ssd = tmp.path().join("ssd-models");
        fs::create_dir_all(ssd.join("ggml-large-encoder.mlmodelc")).unwrap();
        fs::write(ssd.join("ggml-large.bin"), b"model").unwrap();
        fs::remove_dir_all(local.join("Taurscribe/models")).unwrap();
        std::os::unix::fs::symlink(&ssd, local.join("Taurscribe/models")).unwrap();
        fs::write(&marker, b"pending").unwrap();

        run_pending_factory_reset(&marker, &local, Some(&roaming), None).unwrap();
        assert!(!local.join("Taurscribe").exists());
        assert!(ssd.join("ggml-large.bin").exists(), "model on the other drive kept");
        assert!(
            ssd.join("ggml-large-encoder.mlmodelc").exists(),
            "CoreML bundle on the other drive kept"
        );
    }

    #[test]
    fn coreml_bundles_are_removed_only_from_a_real_app_folder() {
        let tmp = tempdir();
        let models = tmp.path().join("models");
        fs::create_dir_all(models.join("a-encoder.mlmodelc")).unwrap();
        fs::write(models.join("a.bin"), b"model").unwrap();
        remove_app_coreml_bundles(&models);
        assert!(!models.join("a-encoder.mlmodelc").exists());
        assert!(models.join("a.bin").exists());
        remove_app_coreml_bundles(&tmp.path().join("missing")); // no panic
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_reset_keeps_the_marker_so_it_retries() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempdir();
        let (local, roaming, marker) = tree(tmp.path());
        fs::write(&marker, b"pending").unwrap();
        let locked = local.join("Taurscribe/meetings");
        fs::write(locked.join("m.db"), b"x").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();

        let result = run_pending_factory_reset(&marker, &local, Some(&roaming), None);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(result.is_err(), "an undeletable folder is reported");
        assert!(marker.exists(), "marker kept for the next launch");
    }
    #[test]
    fn a_reset_keeps_the_program_installed_in_the_data_folder() {
        // The Windows installer's layout: the program sits in the data folder.
        let tmp = tempdir();
        let (local, roaming, marker) = tree(tmp.path());
        let app = local.join("Taurscribe");
        for file in ["taurscribe.exe", "uninstall.exe", "ggml-cuda.dll", "llama.dll"] {
            fs::write(app.join(file), b"program").unwrap();
        }
        fs::create_dir_all(app.join("logs")).unwrap();
        fs::write(app.join("logs/taurscribe.log"), b"log").unwrap();
        fs::write(&marker, b"pending").unwrap();

        assert!(run_pending_factory_reset(&marker, &local, Some(&roaming), Some(&app)).unwrap());
        for file in ["taurscribe.exe", "uninstall.exe", "ggml-cuda.dll", "llama.dll"] {
            assert!(app.join(file).exists(), "{file} kept");
        }
        assert!(!app.join("history.db").exists(), "history deleted");
        assert!(!app.join("meetings").exists(), "meetings deleted");
        assert!(!app.join("models").exists(), "models deleted");
        assert!(!app.join("logs").exists(), "logs deleted");
        assert!(!roaming.join("taurscribe").exists(), "settings deleted");
        assert!(!marker.exists(), "marker removed");
    }

    #[test]
    fn program_files_are_kept_only_in_the_program_folder() {
        let tmp = tempdir();
        let (local, roaming, marker) = tree(tmp.path());
        let app = local.join("Taurscribe");
        fs::write(app.join("stray.dll"), b"x").unwrap();
        let elsewhere = tmp.path().join("Program Files/Taurscribe");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::write(&marker, b"pending").unwrap();

        assert!(run_pending_factory_reset(&marker, &local, Some(&roaming), Some(&elsewhere)).unwrap());
        assert!(!app.exists(), "a DLL in a data-only folder is not the program");
    }
}

#[cfg(test)]
mod exit_cleanup_tests {
    /// The Windows branch of `factory_reset_app_data` can't run on macOS, so
    /// this reads it: it ends the process with `std::process::exit(0)`, which
    /// skips `RunEvent::Exit`. It must release what that handler releases
    /// (a Syncthing helper left running holds files the next reset deletes).
    /// sync_setup's tests check that stopping the helper ends its process.
    #[test]
    fn the_windows_reset_exit_releases_what_the_exit_handler_does() {
        let source = include_str!("reset.rs");
        let body = &source[source.find("pub async fn factory_reset_app_data").unwrap()..];
        let windows = &body[body.find("#[cfg(target_os = \"windows\")]").unwrap()..];
        let exit = windows.find("std::process::exit(0)").expect("Windows branch exits the process");
        let lib = include_str!("../lib.rs");
        let run_exit = &lib[lib.find("tauri::RunEvent::Exit =>").unwrap()..];
        assert!(run_exit[..200].contains("release_outside_resources()"), "the Exit handler releases them");
        let helper = &lib[lib.find("pub(crate) fn release_outside_resources()").unwrap()..];
        assert!(helper[..200].contains("sync_setup::stop()"), "releasing stops the sync helper");
        assert!(
            windows[..exit].contains("crate::release_outside_resources()"),
            "the Windows reset exits without releasing the sync helper and CLI endpoint"
        );
    }

    #[test]
    fn factory_reset_runs_manifest_and_model_teardown_via_spawn_blocking() {
        let source = include_str!("reset.rs");
        let body = &source[source.find("pub async fn factory_reset_app_data").unwrap()..];
        let body = &body[..body.find("#[cfg(test)]").unwrap()];
        assert!(
            body.contains("spawn_blocking(custom_reset_manifest)"),
            "custom_reset_manifest must run off the async worker"
        );
        let spawn = body
            .find("spawn_blocking(move ||")
            .expect("factory reset must run teardown inside spawn_blocking");
        let unload = body
            .find("unload_and_reset_runtime(")
            .expect("factory reset must call unload_and_reset_runtime");
        assert!(
            spawn < unload,
            "model unload and state reset must run inside spawn_blocking"
        );
    }
}
