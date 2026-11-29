//! The minute loop and the commands that start, point, and ask for a pass.
use super::{
    load_config, recover_pending_sync_folder, save_config, switch_sync_folder, sync_pass, this_device, DeviceInfo,
    PassReport, SyncConfig,
};
use crate::error::{AppError, AppResult};
use crate::lock::Recover as _;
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
    with_devices(runtime().status.lock_or_recover().clone())
}

/// Adds the computers known here (names may have changed since).
fn with_devices(mut s: SyncStatus) -> SyncStatus {
    if let Ok(conn) = crate::commands::meetings::open_connection() {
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

fn run_pass(app: Option<&AppHandle>) -> SyncStatus {
    let rt = runtime();
    let _one = rt.pass_lock.lock_or_recover();
    let config = load_config();
    let Some(folder) = config.folder.clone() else {
        return status();
    };
    {
        let mut s = rt.status.lock_or_recover();
        s.running = true;
        s.folder = config.folder.clone();
        s.include_audio = config.include_audio;
    }
    if let Some(app) = app {
        let _ = app.emit(crate::events::MEETING_SYNC_STATUS, status());
    }
    let result = crate::commands::meetings::open_connection().and_then(|conn| {
        let recordings = crate::commands::meetings::get_meetings_dir()?;
        sync_pass(&conn, Path::new(&folder), config.include_audio, &recordings)
    });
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
                    let _ = app.emit(crate::events::MEETINGS_SYNCED, &report);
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
    let snapshot = with_devices(snapshot);
    if let Some(app) = app {
        let _ = app.emit(crate::events::MEETING_SYNC_STATUS, &snapshot);
    }
    snapshot
}

/// Syncs once a minute, and whenever [`request_sync`] asks, while a folder is set.
pub fn start_background_sync(app: AppHandle) {
    use tauri::Listener;
    recover_pending_sync_folder();
    // A meeting just finished saving: send it now rather than within the minute.
    app.listen(crate::events::MEETING_PROCESSING_COMPLETE, |_| request_sync());
    std::thread::spawn(move || {
        // Let startup settle before the first pass.
        std::thread::sleep(Duration::from_secs(5));
        loop {
            if load_config().folder.is_some() {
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

#[tauri::command]
pub fn get_meeting_sync() -> SyncStatus {
    status()
}

/// Sets (or, with no folder, turns off) the sync folder. A new folder starts
/// fresh: this computer's meetings are written to it and its meetings come in.
#[tauri::command]
pub async fn set_meeting_sync(folder: Option<String>, include_audio: bool) -> AppResult<SyncStatus> {
    tauri::async_runtime::spawn_blocking(move || {
        let folder = folder.map(|f| f.trim().to_string()).filter(|f| !f.is_empty());
        if let Some(f) = &folder {
            let path = Path::new(f);
            if !path.is_absolute() || !path.is_dir() {
                return Err(AppError::from("Choose an existing folder to sync with."));
            }
            let data = crate::storage::app_data_root()?;
            if path.starts_with(&data) || data.starts_with(path) {
                return Err("Choose a folder outside Taurscribe's own data folder.".into());
            }
            let probe = path.join(format!(".taurscribe-write-test-{:08x}", rand::random::<u32>()));
            std::fs::write(&probe, b"ok").map_err(|e| format!("Taurscribe can't write to that folder: {e}"))?;
            let _ = std::fs::remove_file(probe);
        }
        let rt = runtime();
        let _one = rt.pass_lock.lock_or_recover();
        let previous = load_config();
        if previous.folder != folder {
            switch_sync_folder(&crate::commands::meetings::open_connection()?, folder.clone(), include_audio)?;
        } else {
            save_config(&SyncConfig {
                folder: folder.clone(),
                include_audio,
            })?;
        }
        let mut s = rt.status.lock_or_recover();
        s.folder = folder;
        s.include_audio = include_audio;
        if previous.folder != s.folder {
            s.last_sync = None;
            s.last_error = None;
            s.last_report = None;
        }
        Ok(s.clone())
    })
    .await?
    .inspect(|_| request_sync())
}

/// Renames a computer (this one or another) for every computer sharing the folder.
#[tauri::command]
pub async fn rename_sync_device(id: String, name: String) -> AppResult<SyncStatus> {
    tauri::async_runtime::spawn_blocking(move || {
        let folder = load_config().folder.ok_or("Turn on syncing to name computers.")?;
        super::devices::rename_device(
            &crate::commands::meetings::open_connection()?,
            Path::new(&folder),
            &id,
            &name,
            &this_device(),
        )?;
        Ok::<_, AppError>(status())
    })
    .await?
}

/// Gives a computer a color for every computer sharing the folder, so you can
/// tell where something was made at a glance; `None` uses the automatic one.
#[tauri::command]
pub async fn set_sync_device_color(id: String, color: Option<String>) -> AppResult<SyncStatus> {
    tauri::async_runtime::spawn_blocking(move || {
        let folder = load_config()
            .folder
            .ok_or("Turn on syncing to give computers colors.")?;
        super::devices::color_device(
            &crate::commands::meetings::open_connection()?,
            Path::new(&folder),
            &id,
            color.as_deref(),
            &this_device(),
        )?;
        Ok::<_, AppError>(status())
    })
    .await?
}

/// Points syncing at `folder` (one-click setup's shared folder), keeping the
/// recordings choice. A different folder starts fresh, as with the picker.
pub fn use_folder(folder: &Path) -> AppResult<()> {
    let rt = runtime();
    let _one = rt.pass_lock.lock_or_recover();
    let previous = load_config();
    let folder = Some(folder.to_string_lossy().into_owned());
    if previous.folder != folder {
        switch_sync_folder(
            &crate::commands::meetings::open_connection()?,
            folder.clone(),
            previous.include_audio,
        )?;
    } else {
        save_config(&SyncConfig {
            folder: folder.clone(),
            include_audio: previous.include_audio,
        })?;
    }
    rt.status.lock_or_recover().folder = folder;
    drop(_one);
    request_sync();
    Ok(())
}

#[tauri::command]
pub async fn sync_meetings_now(app: AppHandle) -> AppResult<SyncStatus> {
    Ok(tauri::async_runtime::spawn_blocking(move || run_pass(Some(&app))).await?)
}
