//! The minute loop and the commands that start, point, and ask for a pass.
use super::{
    finish_pending_sync_folder, has_pending_sync_folder, load_config, recover_pending_sync_folder, save_config,
    switch_sync_folder, sync_pass, this_device, DeviceInfo, PassReport, SyncConfig,
};
use crate::app::error::{AppError, AppResult};
use crate::app::lock::Recover as _;
use rusqlite::Connection;
use serde::Serialize;
use std::path::Path;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;
use tauri::{AppHandle, Emitter};

/// How often the folder is checked when nothing asks sooner.
const INTERVAL: Duration = Duration::from_secs(60);

#[derive(Serialize, Clone, Debug, Default)]
pub struct SyncStatus {
    pub folder: Option<String>,
    pub include_audio: bool,
    pub running: bool,
    pub last_sync: Option<String>,
    pub last_error: Option<String>,
    pub last_report: Option<PassReport>,
    /// This computer's name and id.
    pub device: String,
    pub device_id: String,
    /// Every computer sharing the folder, this one first.
    pub devices: Vec<DeviceInfo>,
}

struct Runtime {
    status: Mutex<SyncStatus>,
    wake: Mutex<bool>,
    signal: Condvar,
    /// One pass at a time.
    pass_lock: Mutex<()>,
}

fn runtime() -> &'static Runtime {
    static RT: OnceLock<Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        let config = load_config();
        Runtime {
            status: Mutex::new(SyncStatus {
                folder: config.folder,
                include_audio: config.include_audio,
                device: this_device().name,
                device_id: this_device().id,
                ..Default::default()
            }),
            wake: Mutex::new(false),
            signal: Condvar::new(),
            pass_lock: Mutex::new(()),
        }
    })
}

fn status() -> SyncStatus {
    // Bound first: a guard in the call argument would stay locked while the DB opens.
    let snapshot = runtime().status.lock_or_recover().clone();
    with_devices(snapshot)
}

/// Adds the computers known here (names may have changed since).
fn with_devices(mut s: SyncStatus) -> SyncStatus {
    if let Ok(conn) = crate::meetings::commands::meetings::open_connection() {
        if let Ok(devices) = super::devices::known_devices(&conn, &this_device()) {
            s.devices = devices;
        }
    }
    s
}

/// Asks the background loop for a pass now.
pub fn request_sync() {
    let rt = runtime();
    *rt.wake.lock_or_recover() = true;
    rt.signal.notify_all();
}

fn finish_status(app: Option<&AppHandle>, snapshot: SyncStatus) -> SyncStatus {
    let snapshot = with_devices(snapshot);
    if let Some(app) = app {
        let _ = app.emit(crate::app::events::MEETING_SYNC_STATUS, &snapshot);
    }
    snapshot
}

fn update_status_config(s: &mut SyncStatus, folder: Option<String>, include_audio: bool, folder_changed: bool) {
    if folder_changed || s.folder != folder {
        s.last_sync = None;
        s.last_error = None;
        s.last_report = None;
    }
    s.folder = folder;
    s.include_audio = include_audio;
}

pub(super) fn run_pass(app: Option<&AppHandle>) -> SyncStatus {
    let rt = runtime();
    let _one = rt.pass_lock.lock_or_recover();
    if !has_pending_sync_folder() && load_config().folder.is_none() {
        return status();
    }
    // A pass writes audio and DB paths under the recordings folder.
    let _recordings = crate::library::storage::hold_recordings_folder();
    let conn = match crate::meetings::commands::meetings::open_connection().and_then(|conn| {
        finish_pending_sync_folder(&conn)?;
        Ok(conn)
    }) {
        Ok(conn) => conn,
        Err(e) => {
            log::warn!("[SYNC] {e}");
            let snapshot = {
                let mut s = rt.status.lock_or_recover();
                s.running = false;
                s.last_error = Some(e.to_string());
                s.clone()
            };
            return finish_status(app, snapshot);
        }
    };
    let config = load_config();
    let Some(folder) = config.folder.clone() else {
        let snapshot = {
            let mut s = rt.status.lock_or_recover();
            update_status_config(&mut s, None, config.include_audio, false);
            s.clone()
        };
        return finish_status(app, snapshot);
    };
    {
        let mut s = rt.status.lock_or_recover();
        update_status_config(&mut s, config.folder.clone(), config.include_audio, false);
        s.running = true;
    }
    if let Some(app) = app {
        let _ = app.emit(crate::app::events::MEETING_SYNC_STATUS, status());
    }
    let result = crate::meetings::commands::meetings::get_meetings_dir()
        .and_then(|recordings| sync_pass(&conn, Path::new(&folder), config.include_audio, &recordings));
    let snapshot = {
        let mut s = rt.status.lock_or_recover();
        s.running = false;
        match result {
            Ok(report) => {
                if report.exported
                    + report.imported
                    + report.updated
                    + report.removed
                    + report.dictations_sent
                    + report.dictations_received
                    + report.dictations_removed
                    > 0
                {
                    log::info!(
                        "[SYNC] wrote {}, added {}, updated {}, removed {}, conflicts {}",
                        report.exported,
                        report.imported,
                        report.updated,
                        report.removed,
                        report.conflicts
                    );
                }
                if let Some(app) = app.filter(|_| {
                    !report.changed_ids.is_empty() || !report.removed_ids.is_empty() || report.changed_dictations
                }) {
                    let _ = app.emit(crate::app::events::MEETINGS_SYNCED, &report);
                }
                s.last_sync = Some(chrono::Utc::now().to_rfc3339());
                s.last_error = None;
                s.last_report = Some(report);
            }
            Err(e) => {
                log::warn!("[SYNC] {e}");
                s.last_error = Some(e.to_string());
            }
        }
        s.clone()
    };
    finish_status(app, snapshot)
}

/// Syncs once a minute, and whenever [`request_sync`] asks, while a folder is set.
pub fn start_background_sync(app: AppHandle) {
    use tauri::Listener;
    recover_pending_sync_folder();
    // A meeting just finished saving: send it now rather than within the minute.
    app.listen(crate::app::events::MEETING_PROCESSING_COMPLETE, |_| request_sync());
    std::thread::spawn(move || {
        // Let startup settle before the first pass.
        std::thread::sleep(Duration::from_secs(5));
        loop {
            if load_config().folder.is_some() || has_pending_sync_folder() {
                run_pass(Some(&app));
            }
            let rt = runtime();
            let mut woke = rt.wake.lock_or_recover();
            if !*woke {
                woke = rt
                    .signal
                    .wait_timeout(woke, INTERVAL)
                    .map(|(g, _)| g)
                    .unwrap_or_else(|e| e.into_inner().0);
            }
            *woke = false;
        }
    });
}

/// Async so opening the database for the computers list stays off the main thread.
#[tauri::command]
pub async fn get_meeting_sync() -> SyncStatus {
    tauri::async_runtime::spawn_blocking(status).await.unwrap_or_else(|e| {
        log::warn!("[SYNC] Could not read the sync status: {e}");
        runtime().status.lock_or_recover().clone()
    })
}

fn apply_sync_config(folder: Option<String>, include_audio: Option<bool>) -> AppResult<SyncStatus> {
    let rt = runtime();
    let _one = rt.pass_lock.lock_or_recover();
    let previous = load_config();
    let include_audio = include_audio.unwrap_or(previous.include_audio);
    let folder_changed = previous.folder != folder;
    if folder_changed {
        switch_sync_folder(
            &crate::meetings::commands::meetings::open_connection()?,
            folder.clone(),
            include_audio,
        )?;
    } else {
        save_config(&SyncConfig {
            folder: folder.clone(),
            include_audio,
        })?;
    }
    let snapshot = {
        let mut s = rt.status.lock_or_recover();
        update_status_config(&mut s, folder, include_audio, folder_changed);
        s.clone()
    };
    drop(_one);
    request_sync();
    Ok(with_devices(snapshot))
}

/// Sets (or, with no folder, turns off) the sync folder. A new folder starts
/// fresh: this computer's meetings are written to it and its meetings come in.
/// Turning off, or back on for the same folder, keeps what was synced.
#[tauri::command]
pub async fn set_meeting_sync(folder: Option<String>, include_audio: bool) -> AppResult<SyncStatus> {
    tauri::async_runtime::spawn_blocking(move || {
        let folder = folder.map(|f| f.trim().to_string()).filter(|f| !f.is_empty());
        if let Some(f) = &folder {
            let path = Path::new(f);
            if !path.is_absolute() || !path.is_dir() {
                return Err(AppError::from("Choose an existing folder to sync with."));
            }
            // Compared as resolved paths: a link, `..` or /var vs /private/var
            // must not get the live database or recordings folder synced.
            let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
            let chosen = canon(path);
            let mut own = vec![crate::library::storage::app_data_root()?];
            for area in [
                crate::library::storage::Area::Recordings,
                crate::library::storage::Area::Models,
            ] {
                if let Ok(dir) = crate::library::storage::current_dir(area) {
                    own.push(dir);
                }
            }
            for data in own.iter().map(|d| canon(d)) {
                if chosen.starts_with(&data) || data.starts_with(&chosen) {
                    return Err("Choose a folder outside Taurscribe's own data folder.".into());
                }
            }
            let probe = path.join(format!(".taurscribe-write-test-{:08x}", rand::random::<u32>()));
            std::fs::write(&probe, b"ok").map_err(|e| format!("Taurscribe can't write to that folder: {e}"))?;
            let _ = std::fs::remove_file(probe);
        }
        let status = apply_sync_config(folder.clone(), Some(include_audio))?;
        if let Some(f) = &folder {
            crate::library::sync_setup::folder_chosen(Path::new(f))?;
        }
        Ok(status)
    })
    .await?
}

async fn edit_sync_device(
    missing_folder_error: &'static str,
    edit: impl FnOnce(&Connection, &Path, &DeviceInfo) -> AppResult<()> + Send + 'static,
) -> AppResult<SyncStatus> {
    tauri::async_runtime::spawn_blocking(move || {
        let _one = runtime().pass_lock.lock_or_recover();
        let folder = load_config().folder.ok_or(missing_folder_error)?;
        let conn = crate::meetings::commands::meetings::open_connection()?;
        edit(&conn, Path::new(&folder), &this_device())?;
        Ok::<_, AppError>(status())
    })
    .await?
}

/// Renames a computer (this one or another) for every computer sharing the folder.
#[tauri::command]
pub async fn rename_sync_device(id: String, name: String) -> AppResult<SyncStatus> {
    edit_sync_device("Turn on syncing to name computers.", move |conn, folder, me| {
        super::devices::rename_device(conn, folder, &id, &name, me)
    })
    .await
}

/// Gives a computer a color for every computer sharing the folder, so you can
/// tell where something was made at a glance; `None` uses the automatic one.
#[tauri::command]
pub async fn set_sync_device_color(id: String, color: Option<String>) -> AppResult<SyncStatus> {
    edit_sync_device("Turn on syncing to give computers colors.", move |conn, folder, me| {
        super::devices::color_device(conn, folder, &id, color.as_deref(), me)
    })
    .await
}

/// Points syncing at `folder` (one-click setup's shared folder), keeping the
/// recordings choice. A different folder starts fresh, as with the picker.
pub fn use_folder(folder: &Path) -> AppResult<()> {
    apply_sync_config(Some(folder.to_string_lossy().into_owned()), None)?;
    Ok(())
}

#[tauri::command]
pub async fn sync_meetings_now(app: AppHandle) -> AppResult<SyncStatus> {
    Ok(tauri::async_runtime::spawn_blocking(move || run_pass(Some(&app))).await?)
}
