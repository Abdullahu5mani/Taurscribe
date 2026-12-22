//! Where Taurscribe keeps its large files.
//!
//! Two areas can live outside the app data folder (for example on an external
//! drive): downloaded **models** and **recordings** (meeting audio, speaker
//! snippets, continuation buffers). The choice is stored in
//! `<data_local>/Taurscribe/storage.json`; the history database, settings and
//! temporary dictation audio always stay in the app data folder.

use crate::lock::{Recover as _, RecoverRw as _};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};
use tauri::{AppHandle, Emitter};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Area {
    Models,
    Recordings,
}

impl Area {
    fn default_leaf(self) -> &'static str {
        match self {
            Area::Models => "models",
            Area::Recordings => "meetings",
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StorageConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    models_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recordings_dir: Option<PathBuf>,
}

impl StorageConfig {
    fn get(&self, area: Area) -> Option<&PathBuf> {
        match area {
            Area::Models => self.models_dir.as_ref(),
            Area::Recordings => self.recordings_dir.as_ref(),
        }
    }
    fn set(&mut self, area: Area, dir: Option<PathBuf>) {
        match area {
            Area::Models => self.models_dir = dir,
            Area::Recordings => self.recordings_dir = dir,
        }
    }
}

/// `<data_local>/Taurscribe` — the app data folder.
pub fn app_data_root() -> Result<PathBuf, String> {
    crate::test_profile::data_dir()
}

fn config_path() -> Result<PathBuf, String> {
    Ok(app_data_root()?.join("storage.json"))
}

fn config() -> &'static RwLock<Option<StorageConfig>> {
    static CONFIG: OnceLock<RwLock<Option<StorageConfig>>> = OnceLock::new();
    CONFIG.get_or_init(|| RwLock::new(None))
}

fn load_config() -> StorageConfig {
    if let Some(cfg) = config().read_or_recover().as_ref() {
        return cfg.clone();
    }
    let cfg = config_path()
        .ok()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str::<StorageConfig>(&s).ok())
        .unwrap_or_default();
    *config().write_or_recover() = Some(cfg.clone());
    cfg
}

fn save_config(cfg: &StorageConfig) -> Result<(), String> {
    let path = config_path()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
    }
    let json = serde_json::to_string_pretty(cfg).map_err(|e| e.to_string())?;
    write_atomic(&path, json.as_bytes()).map_err(|e| format!("Could not save storage settings: {e}"))?;
    *config().write_or_recover() = Some(cfg.clone());
    Ok(())
}

/// Replaces `path` whole or not at all: an interrupted write leaves the old file.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_atomic_with(path, bytes, false)
}

/// `write_atomic` for files holding secrets (keys): readable by this user only
/// (0600 on Unix), from the moment the file exists.
pub(crate) fn write_atomic_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_atomic_with(path, bytes, true)
}

fn write_atomic_with(path: &Path, bytes: &[u8], private: bool) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let tmp = parent.join(format!(".taurscribe-{:032x}.tmp", rand::random::<u128>()));
    let result = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        #[cfg(not(unix))]
        let _ = private;
        let mut f = options.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

pub fn default_dir(area: Area) -> Result<PathBuf, String> {
    Ok(app_data_root()?.join(area.default_leaf()))
}

/// Returns `(path, is_custom)` for `area` without creating any directories.
pub(crate) fn configured_dir(area: Area) -> Result<(PathBuf, bool), String> {
    match load_config().get(area) {
        Some(dir) => Ok((dir.clone(), true)),
        None => Ok((default_dir(area)?, false)),
    }
}

/// True when `path` is usable (always true for the default folder; for a custom
/// folder, either the folder exists or its volume is mounted).
pub(crate) fn area_available(path: &Path, is_custom: bool) -> bool {
    !is_custom || path.exists() || drive_present(path)
}

/// The folder currently used for `area` (custom if set, else the default). Not created.
pub fn current_dir(area: Area) -> Result<PathBuf, String> {
    Ok(configured_dir(area)?.0)
}

/// The folder for `area`, created if needed. A custom folder whose drive is
/// missing gives a clear error instead of silently creating a new folder.
pub fn resolve_dir(area: Area) -> Result<PathBuf, String> {
    let (dir, is_custom) = configured_dir(area)?;
    if !area_available(&dir, is_custom) {
        return Err(format!(
            "The {} folder {} isn't available. Is the drive connected?",
            match area {
                Area::Models => "models",
                Area::Recordings => "recordings",
            },
            dir.display()
        ));
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("Failed to create {}: {e}", dir.display()))?;
    Ok(dir)
}

/// True when the volume that would hold `path` is mounted.
fn drive_present(path: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        // /Volumes/<Name>/... → the volume root must exist.
        let mut comps = path.components();
        let first_two: PathBuf = comps.by_ref().take(3).collect();
        if path.starts_with("/Volumes") {
            return first_two.exists();
        }
        true
    }
    #[cfg(target_os = "windows")]
    {
        path.components()
            .next()
            .map(|c| PathBuf::from(c.as_os_str()).join("\\").exists())
            .unwrap_or(false)
    }
    #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
    {
        // An unmounted drive leaves its empty mount point behind on the root
        // disk, so only the custom folder itself (checked by the caller) counts.
        let _ = path;
        false
    }
}

fn nearest_existing(path: &Path) -> Option<PathBuf> {
    let mut p = path.to_path_buf();
    loop {
        if p.exists() {
            return Some(p);
        }
        if !p.pop() {
            return None;
        }
    }
}

/// True when both folders are on the same volume, so a move between them can
/// hard-link files instead of copying them.
fn same_device(a: &Path, b: &Path) -> bool {
    let (Some(a), Some(b)) = (nearest_existing(a), nearest_existing(b)) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        matches!((std::fs::metadata(&a), std::fs::metadata(&b)), (Ok(x), Ok(y)) if x.dev() == y.dev())
    }
    #[cfg(windows)]
    {
        let root = |p: &Path| {
            let p = p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
            p.components()
                .next()
                .map(|c| c.as_os_str().to_string_lossy().to_ascii_uppercase())
        };
        matches!((root(&a), root(&b)), (Some(x), Some(y)) if x == y)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (a, b);
        false
    }
}

pub(crate) fn same_place(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// True when `path` is on a different drive than the system/home drive.
pub fn is_other_drive(path: &Path) -> bool {
    let Some(existing) = nearest_existing(path) else {
        return false;
    };
    let existing = existing.canonicalize().unwrap_or(existing);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let Some(home) = dirs::home_dir() else {
            return false;
        };
        match (std::fs::metadata(&existing), std::fs::metadata(&home)) {
            (Ok(a), Ok(b)) => a.dev() != b.dev(),
            _ => false,
        }
    }
    #[cfg(windows)]
    {
        let system = std::env::var("SystemDrive")
            .unwrap_or_else(|_| "C:".into())
            .to_ascii_uppercase();
        let s = existing
            .to_string_lossy()
            .trim_start_matches(r"\\?\")
            .to_ascii_uppercase();
        !s.starts_with(&system)
    }
}

fn disk_info(path: &Path) -> (Option<u64>, Option<String>, bool) {
    let Some(existing) = nearest_existing(path) else {
        return (None, None, false);
    };
    let existing = existing.canonicalize().unwrap_or(existing);
    let Ok(disks) = sysinfo::Disks::new_with_refreshed_list() else {
        return (None, None, false);
    };
    let best = disks
        .iter()
        .filter(|d| existing.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len());
    match best {
        Some(d) => (
            Some(d.available_space()),
            Some(d.name().to_string_lossy().into_owned()).filter(|n| !n.is_empty()),
            d.is_removable(),
        ),
        None => (None, None, false),
    }
}

fn dir_size(path: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    entries
        .filter_map(|e| e.ok())
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => dir_size(&e.path()),
            Ok(t) if t.is_file() => e.metadata().map(|m| m.len()).unwrap_or(0),
            _ => 0,
        })
        .sum()
}

#[derive(Serialize)]
pub struct StorageAreaInfo {
    pub area: Area,
    pub path: String,
    pub default_path: String,
    pub is_custom: bool,
    /// On a different drive than the system drive (external, second disk, network).
    pub is_other_drive: bool,
    pub is_removable: bool,
    /// The folder's drive is connected (always true for the default folder).
    pub available: bool,
    pub used_bytes: u64,
    pub free_bytes: Option<u64>,
    pub drive_name: Option<String>,
}

fn area_info(area: Area) -> Result<StorageAreaInfo, String> {
    let (path, is_custom) = configured_dir(area)?;
    let default_path = default_dir(area)?;
    let available = area_available(&path, is_custom);
    let (free_bytes, drive_name, is_removable) = if available {
        disk_info(&path)
    } else {
        (None, None, false)
    };
    Ok(StorageAreaInfo {
        area,
        path: path.to_string_lossy().into_owned(),
        default_path: default_path.to_string_lossy().into_owned(),
        is_custom,
        is_other_drive: available && is_other_drive(&path),
        is_removable,
        available,
        used_bytes: if available { dir_size(&path) } else { 0 },
        free_bytes,
        drive_name,
    })
}

#[tauri::command]
pub async fn get_storage_locations() -> Result<Vec<StorageAreaInfo>, String> {
    tauri::async_runtime::spawn_blocking(|| Ok(vec![area_info(Area::Models)?, area_info(Area::Recordings)?]))
        .await
        .map_err(|e| e.to_string())?
}

/// Allow the effective recordings folder, including disposable test profiles.
/// The static scope only covers the normal application's default folder.
pub fn allow_recordings_in_asset_scope(app: &AppHandle) {
    use tauri::Manager;
    if let Ok(dir) = resolve_dir(Area::Recordings) {
        if let Err(e) = app.asset_protocol_scope().allow_directory(&dir, true) {
            log::warn!("[STORAGE] Could not allow {} for playback: {e}", dir.display());
        }
        // Beside the start: it reads the library, and an earlier folder may be
        // on a slow or sleeping drive.
        let app = app.clone();
        std::thread::spawn(move || crate::recordings_elsewhere::allow_playback(&app, &dir));
    }
}

/// Set while `set_storage_location` runs, so work it blocks (file jobs, which
/// wait on the recording transition it holds) can say why.
static MOVE_IN_PROGRESS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// True while a storage folder is being switched or moved.
pub fn move_in_progress() -> bool {
    MOVE_IN_PROGRESS.load(std::sync::atomic::Ordering::SeqCst)
}

struct MoveInProgress;

impl Drop for MoveInProgress {
    fn drop(&mut self) {
        MOVE_IN_PROGRESS.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Keeps a recordings folder move and background meeting work (sync passes,
/// startup maintenance) apart. Work started meanwhile would write into the old
/// folder after it was copied, leaving files and DB paths behind.
pub struct RecordingsGate {
    state: std::sync::Mutex<RecordingsGateState>,
    changed: std::sync::Condvar,
}

struct RecordingsGateState {
    workers: usize,
    moving: bool,
}

pub struct RecordingsMoveGuard<'a>(&'a RecordingsGate);
pub struct RecordingsWorkGuard<'a>(&'a RecordingsGate);

static RECORDINGS_GATE: RecordingsGate = RecordingsGate::new();

impl RecordingsGate {
    const fn new() -> Self {
        Self {
            state: std::sync::Mutex::new(RecordingsGateState {
                workers: 0,
                moving: false,
            }),
            changed: std::sync::Condvar::new(),
        }
    }

    /// Fails while background work is using the folder, like the models move.
    fn begin_move(&self) -> Result<RecordingsMoveGuard<'_>, String> {
        let mut state = self.state.lock_or_recover();
        if state.workers > 0 {
            return Err("Meetings are being synced or tidied up. Try again in a moment.".into());
        }
        state.moving = true;
        Ok(RecordingsMoveGuard(self))
    }

    /// Waits for a running move to finish, then keeps moves out until dropped.
    fn hold(&self) -> RecordingsWorkGuard<'_> {
        let mut state = self.state.lock_or_recover();
        while state.moving {
            state = self.changed.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state.workers += 1;
        RecordingsWorkGuard(self)
    }
}

impl Drop for RecordingsMoveGuard<'_> {
    fn drop(&mut self) {
        self.0.state.lock_or_recover().moving = false;
        self.0.changed.notify_all();
    }
}

impl Drop for RecordingsWorkGuard<'_> {
    fn drop(&mut self) {
        self.0.state.lock_or_recover().workers -= 1;
        self.0.changed.notify_all();
    }
}

/// Held by background work that reads or writes the recordings folder.
pub fn hold_recordings_folder() -> RecordingsWorkGuard<'static> {
    RECORDINGS_GATE.hold()
}

/// Point `area` at `path` (None = back to the default folder). With
/// `move_files`, existing files are moved across first.
#[tauri::command]
pub async fn set_storage_location(
    app: AppHandle,
    state: tauri::State<'_, crate::state::AudioState>,
    area: Area,
    path: Option<String>,
    move_files: bool,
) -> Result<StorageAreaInfo, String> {
    let _recording_transition = state.begin_recording_transition()?;
    MOVE_IN_PROGRESS.store(true, std::sync::atomic::Ordering::SeqCst);
    let _move_in_progress = MoveInProgress;
    if state.recording_handle.lock_or_recover().is_some() {
        return Err("Stop the current recording before changing where files are stored.".into());
    }
    // Held until the move is done: a download started meanwhile would write into
    // the old folder and be left behind there.
    let _models_move = if area == Area::Models {
        Some(crate::commands::downloader::begin_models_move()?)
    } else {
        None
    };
    let _recordings_move = if area == Area::Recordings {
        Some(RECORDINGS_GATE.begin_move()?)
    } else {
        None
    };
    // Also held until the switch is done: a model loaded (or unloaded) meanwhile
    // would open files in a folder that is being copied or removed.
    let models_gate = if area == Area::Models {
        Some(
            state
                .begin_exclusive_model_operation()
                .map_err(|_| "A model is loading or in use. Try again in a moment.".to_string())?,
        )
    } else {
        None
    };
    let models_state = (*state).clone();
    let llm = state.llm.clone();
    tauri::async_runtime::spawn_blocking(move || {
        // Keep exclusion inside the worker too: if the command future is
        // cancelled, spawn_blocking still runs to completion.
        let guards = (
            models_gate,
            _models_move,
            _recordings_move,
            _recording_transition,
            _move_in_progress,
        );
        let old = current_dir(area)?;
        let new = match &path {
            Some(p) => PathBuf::from(p),
            None => default_dir(area)?,
        };
        let other_area = match area {
            Area::Models => Area::Recordings,
            Area::Recordings => Area::Models,
        };
        let other = current_dir(other_area)?;
        move_ops::run_guarded_location_switch(
            guards,
            old,
            new,
            move_files,
            Some((area, other.as_path())),
            |(models_gate, _, _, _, _)| {
                if area != Area::Models {
                    return Ok((false, false));
                }
                let asr_unloaded = if let Some(gate) = models_gate {
                    // Loaded weights keep their files open (and locked on Windows).
                    !models_state.unload_all_loaded_asr_exclusive(gate)?.is_empty()
                } else {
                    false
                };
                let engine = llm.lock_or_recover().take();
                let llm_unloaded = engine.is_some();
                drop(engine); // release FlowScribe's mapped weights before moving files
                Ok((asr_unloaded, llm_unloaded))
            },
            |plan| {
                let copying = plan.copy_bytes.is_some();
                let mut verified = std::collections::HashSet::new();
                if let Some(total) = plan.copy_bytes {
                    let emit = |done_bytes, total_bytes| {
                        let _ = app.emit(
                            crate::events::STORAGE_MOVE_PROGRESS,
                            move_ops::MoveProgress {
                                area,
                                done_bytes,
                                total_bytes,
                            },
                        );
                    };
                    let mut mover = move_ops::Mover::new(&emit, total);
                    mover.stays = plan.stays.clone();
                    mover.copy_contents(&plan.old, &plan.new)?;
                    verified = std::mem::take(&mut mover.verified);
                }

                let mut cfg = load_config();
                let is_default = same_place(&plan.new, &default_dir(area)?);
                cfg.set(area, if is_default { None } else { Some(plan.new.clone()) });
                if copying && area == Area::Recordings {
                    let entry = move_ops::MoveJournal {
                        old: plan.old.clone(),
                        new: plan.new.clone(),
                    };
                    move_ops::publish_recordings_move(
                        &move_ops::journal_path()?,
                        &entry,
                        &mut |from, to| move_ops::rewrite_recording_paths(from, to),
                        || save_config(&cfg),
                    )?;
                } else {
                    save_config(&cfg)?;
                }
                if copying {
                    if let Err(e) = move_ops::remove_verified_sources(&plan.old, &plan.new, &verified, &plan.stays) {
                        log::warn!("[STORAGE] Files were switched but old copies could not all be removed: {e}");
                    }
                }
                if area == Area::Recordings {
                    allow_recordings_in_asset_scope(&app);
                }
                if area == Area::Models {
                    if let Err(e) = crate::watcher::start_models_watcher(app.clone()) {
                        log::warn!("[STORAGE] Could not watch the new models folder: {e}");
                    }
                    let _ = app.emit(crate::events::MODELS_CHANGED, ());
                }
                area_info(area)
            },
            |asr_unloaded, llm_unloaded| {
                if asr_unloaded {
                    crate::tray::reconcile_model_loaded_tray(&app, &models_state);
                    let _ = app.emit(crate::events::MODEL_UNLOADED, ());
                }
                if llm_unloaded {
                    let _ = app.emit(crate::events::GRAMMAR_LLM_UNLOADED, ());
                }
            },
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Opens the folder `area` uses in the file manager. Async so a slow or
/// sleeping drive doesn't stall the main thread.
#[tauri::command]
pub async fn open_storage_location(app: AppHandle, area: Area) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let dir = tauri::async_runtime::spawn_blocking(move || resolve_dir(area))
        .await
        .map_err(|e| e.to_string())??;
    app.opener()
        .open_path(dir.to_string_lossy().as_ref(), None::<&str>)
        .map_err(|e| format!("Failed to open folder: {e}"))
}

#[path = "storage_move.rs"]
mod move_ops;
#[path = "storage_speed.rs"]
pub(crate) mod speed;
#[path = "storage_usage.rs"]
pub(crate) mod usage;

pub use move_ops::recover_interrupted_move;
pub use speed::{measure_storage_speed, SpeedResult};
pub use usage::{get_storage_breakdown, StorageBreakdown};

#[cfg(test)]
#[path = "storage_tests.rs"]
mod tests;
