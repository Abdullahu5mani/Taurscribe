//! Automatic updates from GitHub Releases.
//!
//! Every release publishes `latest.json`: the newest version, and for each
//! platform a download URL plus a signature made with the release's private
//! key. The app holds the matching public key (`plugins.updater.pubkey` in
//! tauri.conf.json), so it installs only files that key signed.
//!
//! Flow: a minute after start, and every six hours, ask for `latest.json`.
//! When it names a newer version, download it in the background and verify it.
//! - macOS: the new app replaces the old bundle on disk right away while this
//!   one keeps running; the next launch is the new version. The banner offers
//!   "Restart now".
//! - Windows: the installer can only run with the app closed, so the download
//!   waits in memory until the user presses "Restart to update".
//!
//! Nothing installs or restarts while a recording, its final pass or meeting
//! processing is running.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::app::lock::Recover as _;
use crate::app::state::AudioState;

/// Where releases announce themselves. In debug builds
/// `TAURSCRIBE_UPDATE_ENDPOINT` replaces it, so an update can be tested from a
/// local server.
const ENDPOINT: &str = "https://github.com/Abdullahu5mani/Taurscribe/releases/latest/download/latest.json";
const FIRST_CHECK: Duration = Duration::from_secs(60);
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum UpdateStatus {
    #[default]
    Idle,
    Checking,
    UpToDate {
        checked_at: i64,
    },
    /// Found, and waiting: automatic updates are off, or the app is busy.
    Available {
        version: String,
        notes: Option<String>,
    },
    Downloading {
        version: String,
        percent: Option<u8>,
    },
    /// Downloaded and verified. On macOS also already installed on disk.
    Ready {
        version: String,
        notes: Option<String>,
        installed: bool,
    },
    Error {
        message: String,
    },
    /// This copy is updated by hand (updates_supported), so it never checks.
    Unsupported,
}

static STATUS: Mutex<UpdateStatus> = Mutex::new(UpdateStatus::Idle);
/// The verified download, kept until it is installed (Windows) or restarted into.
static PENDING: Mutex<Option<(Update, Vec<u8>)>> = Mutex::new(None);
static RUNNING: AtomicBool = AtomicBool::new(false);

/// Holds `RUNNING` for one check. Dropping it (also when the check panics)
/// frees it, so a panic can't stop every later check.
pub(crate) struct CheckRunning(());

impl CheckRunning {
    pub(crate) fn try_start() -> Option<Self> {
        (!RUNNING.swap(true, Ordering::AcqRel)).then_some(Self(()))
    }
}

impl Drop for CheckRunning {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::Release);
    }
}
/// Set while an update is being installed ("Restart now", the macOS install
/// right after the download, or the install once the app is idle): only one
/// of them may install a given download.
static INSTALLING: AtomicBool = AtomicBool::new(false);

/// Holds `INSTALLING` for one install. Dropping it (also on a panic) frees it.
pub(crate) struct InstallClaim(());

impl InstallClaim {
    pub(crate) fn try_acquire() -> Option<Self> {
        INSTALLING
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self(()))
    }
}

impl Drop for InstallClaim {
    fn drop(&mut self) {
        INSTALLING.store(false, Ordering::Release);
    }
}

fn set_status(app: &AppHandle, status: UpdateStatus) {
    *STATUS.lock_or_recover() = status.clone();
    let _ = app.emit(crate::app::events::UPDATE_STATUS, status);
}

/// The key `latest.json` lists this build under. GPU flavors are separate
/// installers, so each gets its own key, e.g. `windows-x86_64-nvidia`.
pub fn update_target() -> String {
    let base = tauri_plugin_updater::target().unwrap_or_else(|| "unknown".into());
    match crate::speech::gpu::build_flavor() {
        "cpu" | "apple" => base,
        flavor => format!("{base}-{flavor}"),
    }
}

/// Work an install or restart would cut short.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct BusyWork {
    pub recording: bool,
    pub moving_storage: bool,
    pub transcribing_recording: bool,
    pub transcribing_file: bool,
    /// A meeting is processing or recorded meetings are queued for it.
    pub meeting_work: bool,
}

/// What to tell the user about `work`, most specific first. A storage move
/// also holds the recording transition, so it is named before that.
pub(crate) fn busy_message(work: BusyWork) -> Option<&'static str> {
    if work.recording {
        Some("Taurscribe is recording")
    } else if work.moving_storage {
        Some("Taurscribe is moving its data folder")
    } else if work.transcribing_recording {
        Some("A recording is still being transcribed")
    } else if work.transcribing_file {
        Some("A file is being transcribed")
    } else if work.meeting_work {
        Some("A meeting is still processing")
    } else {
        None
    }
}

/// Why installing or restarting must wait, if it must.
pub fn busy_reason(app: &AppHandle) -> Option<&'static str> {
    let state = app.state::<AudioState>();
    let importing = crate::meetings::commands::meeting_import::get_meeting_import_status()
        .ok()
        .flatten()
        .is_some_and(|s| s.get("running").and_then(|v| v.as_bool()).unwrap_or(false));
    let recording = state.recording_handle.lock_or_recover().is_some();
    busy_message(BusyWork {
        recording,
        moving_storage: crate::library::storage::move_in_progress(),
        transcribing_recording: state.recording_transition_active(),
        transcribing_file: crate::files::commands::file_transcription::file_job_active(),
        // Recorded meetings waiting in the queue don't show as an import.
        meeting_work: importing || !crate::meetings::meeting_job::idle(),
    })
}

/// Whether this install can update itself. Linux releases publish no updater
/// files (a .deb or .tar.gz is updated by hand), and a Windows portable copy
/// (no `uninstall.exe` beside the exe) would run the NSIS installer into
/// %LOCALAPPDATA% instead of updating its own folder.
pub(crate) fn updates_supported_for(os: &str, exe_dir: Option<&std::path::Path>) -> bool {
    match os {
        "macos" => true,
        "windows" => exe_dir.is_some_and(|dir| !is_portable_windows_install(dir)),
        _ => false,
    }
}

/// A Windows copy run from an unzipped folder rather than installed by NSIS,
/// which puts `uninstall.exe` next to the app.
pub(crate) fn is_portable_windows_install(exe_dir: &std::path::Path) -> bool {
    !exe_dir.join("uninstall.exe").is_file()
}

pub fn updates_supported() -> bool {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(std::path::Path::to_path_buf));
    updates_supported_for(std::env::consts::OS, exe_dir.as_deref())
}

/// Settings → About → "Install updates automatically" (`auto_update`, on unless turned off).
fn auto_install_enabled() -> bool {
    crate::app::settings_file::read_settings()
        .and_then(|s| s.get("auto_update").and_then(|v| v.as_bool()))
        .unwrap_or(true)
}

/// The test endpoint from `TAURSCRIBE_UPDATE_ENDPOINT`, honoured only in debug
/// builds: in a release an environment variable must not be able to point
/// update checks (version, platform, GPU flavor) and downloads elsewhere.
pub(crate) fn endpoint_override(debug_build: bool, env: Option<String>) -> Option<String> {
    env.filter(|_| debug_build).filter(|url| !url.trim().is_empty())
}

fn updater(app: &AppHandle) -> Result<tauri_plugin_updater::Updater, String> {
    // Windows: `install` starts the installer and ends the process with
    // `exit(0)`, skipping RunEvent::Exit. Do what that handler does first
    // (stop Syncthing, drop the CLI endpoint, restore the clipboard and
    // audio, unload the models), then Tauri's own cleanup.
    let exiting = app.clone();
    let mut builder = app.updater_builder().target(update_target()).on_before_exit(move || {
        crate::release_outside_resources();
        crate::cleanup_before_exit(&exiting);
        exiting.cleanup_before_exit();
    });
    if let Some(url) = endpoint_override(cfg!(debug_assertions), std::env::var("TAURSCRIBE_UPDATE_ENDPOINT").ok()) {
        let url = url
            .parse()
            .map_err(|e| format!("bad TAURSCRIBE_UPDATE_ENDPOINT: {e}"))?;
        builder = builder.endpoints(vec![url]).map_err(|e| e.to_string())?;
    } else {
        builder = builder
            .endpoints(vec![ENDPOINT.parse().expect("valid URL")])
            .map_err(|e| e.to_string())?;
    }
    builder.build().map_err(|e| e.to_string())
}

/// One full check: ask, and if there is something newer, download and
/// (when allowed) install it. `manual` means the user pressed "Check now",
/// which downloads even with automatic updates off.
pub async fn check_and_fetch(app: &AppHandle, manual: bool) -> Result<UpdateStatus, String> {
    let Some(running) = CheckRunning::try_start() else {
        return Ok(STATUS.lock_or_recover().clone());
    };
    let result = check_inner(app, manual).await;
    drop(running);
    if let Err(message) = &result {
        log::warn!("[UPDATE] {message}");
        set_status(
            app,
            UpdateStatus::Error {
                message: message.clone(),
            },
        );
    }
    result
}

async fn check_inner(app: &AppHandle, manual: bool) -> Result<UpdateStatus, String> {
    // Already downloaded: nothing more to fetch.
    if matches!(*STATUS.lock_or_recover(), UpdateStatus::Ready { .. }) {
        return Ok(STATUS.lock_or_recover().clone());
    }
    set_status(app, UpdateStatus::Checking);
    let target = update_target();
    log::info!(
        "[UPDATE] Checking for updates ({target}, now {})",
        env!("CARGO_PKG_VERSION")
    );
    let checked = match updater(app)?.check().await {
        Ok(found) => found,
        // The newest published release has no latest.json (one from before
        // the updater): nothing to update to, so not an error to show.
        Err(tauri_plugin_updater::Error::ReleaseNotFound) => {
            log::info!("[UPDATE] The latest release has no update file yet");
            None
        }
        // latest.json has no entry for this build (a flavor or platform that
        // release didn't publish): nothing to install, not an error to show.
        Err(tauri_plugin_updater::Error::TargetNotFound(_) | tauri_plugin_updater::Error::TargetsNotFound(_)) => {
            log::info!("[UPDATE] The latest release has no update for {target}");
            None
        }
        Err(e) => return Err(format!("Couldn't check for updates: {e}")),
    };
    let Some(update) = checked else {
        log::info!("[UPDATE] Up to date");
        let status = UpdateStatus::UpToDate {
            checked_at: chrono::Utc::now().timestamp(),
        };
        set_status(app, status.clone());
        return Ok(status);
    };
    let version = update.version.clone();
    let notes = update.body.clone();
    log::info!("[UPDATE] {version} is available");
    if !manual && !auto_install_enabled() {
        let status = UpdateStatus::Available { version, notes };
        set_status(app, status.clone());
        return Ok(status);
    }

    // Unknown until the server says how big the download is (it may not).
    set_status(
        app,
        UpdateStatus::Downloading {
            version: version.clone(),
            percent: None,
        },
    );
    let mut received = 0usize;
    let mut last_percent = 0u8;
    let progress_app = app.clone();
    let progress_version = version.clone();
    // `download` checks the signature against the built-in public key and
    // fails on any mismatch, so `bytes` is known-good.
    let mut bytes = update
        .download(
            move |chunk, total| {
                received += chunk;
                let percent = total
                    .filter(|t| *t > 0)
                    .map(|t| ((received as u64 * 100) / t).min(100) as u8);
                if percent.is_some_and(|p| p >= last_percent + 5) {
                    last_percent = percent.unwrap_or(0);
                    set_status(
                        &progress_app,
                        UpdateStatus::Downloading {
                            version: progress_version.clone(),
                            percent,
                        },
                    );
                }
            },
            || {},
        )
        .await
        .map_err(|e| format!("The update didn't download: {e}"))?;
    log::info!(
        "[UPDATE] Downloaded and verified {version} ({} MB)",
        bytes.len() / 1_000_000
    );

    // macOS: swapping the bundle on disk doesn't touch the running copy, so do
    // it now unless something is being recorded (a crash mid-swap would leave
    // a half-written app while you work).
    let mut installed = false;
    if cfg!(target_os = "macos") && busy_reason(app).is_none() {
        // Skipped while "Restart now" is installing the same update.
        if let Some(claim) = InstallClaim::try_acquire() {
            // Unpacking 150+ MB is blocking work: not on an async worker.
            let installing = update.clone();
            let (result, returned) = tauri::async_runtime::spawn_blocking(move || {
                let _claim = claim;
                let result = installing.install(&bytes);
                (result, bytes)
            })
            .await
            .map_err(|e| format!("The update didn't install: {e}"))?;
            bytes = returned;
            result.map_err(|e| format!("The update didn't install: {e}"))?;
            installed = true;
            log::info!("[UPDATE] Installed {version}; it runs from the next launch");
        }
    }
    // Kept only while it still has to be installed: once installed (macOS),
    // the 100-300 MB download would just sit in memory until exit.
    if !installed {
        *PENDING.lock_or_recover() = Some((update, bytes));
    }
    let status = UpdateStatus::Ready {
        version,
        notes,
        installed,
    };
    set_status(app, status.clone());
    Ok(status)
}

/// Install (if not done yet) and restart into the new version. Blocking:
/// `install_update` runs it off the main thread and the async workers.
pub fn install_and_restart(app: &AppHandle) -> Result<(), String> {
    if let Some(reason) = busy_reason(app) {
        return Err(format!("{reason}. Try again when it's done."));
    }
    // One install at a time: the download is taken out of PENDING by
    // whoever holds the claim, so it can't be installed twice.
    let _claim = InstallClaim::try_acquire().ok_or("The update is already being installed. Try again in a moment.")?;
    let installed = matches!(*STATUS.lock_or_recover(), UpdateStatus::Ready { installed: true, .. });
    if !installed {
        let (update, bytes) = PENDING
            .lock_or_recover()
            .take()
            .ok_or("No update has been downloaded")?;
        log::info!("[UPDATE] Installing {} and restarting", update.version);
        // Windows: this starts the installer and exits the app.
        if let Err(e) = update.install(&bytes) {
            // Kept for another try.
            *PENDING.lock_or_recover() = Some((update, bytes));
            return Err(format!("The update didn't install: {e}"));
        }
    }
    log::info!("[UPDATE] Restarting into the new version");
    // Through RunEvent::Exit, so the exit cleanup runs (`restart()` called
    // on the main thread skipped it).
    app.request_restart();
    Ok(())
}

/// Start the background checks. Release builds only: a dev build would
/// always see the published version as "newer" or "older" than its own.
pub fn start(app: &AppHandle) {
    if cfg!(debug_assertions) && std::env::var("TAURSCRIBE_UPDATE_ENDPOINT").is_err() {
        return;
    }
    // Linux (no updater files are published) and Windows portable copies.
    if !updates_supported() {
        log::info!("[UPDATE] Automatic updates aren't available for this install");
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_CHECK).await;
        loop {
            let _ = check_and_fetch(&app, false).await;
            // macOS: an update found while recording waits for the app to be idle.
            install_when_idle(&app).await;
            tokio::time::sleep(CHECK_EVERY).await;
        }
    });
}

async fn install_when_idle(app: &AppHandle) {
    if !cfg!(target_os = "macos") {
        return;
    }
    for _ in 0..(CHECK_EVERY.as_secs() / 30) {
        let waiting = matches!(*STATUS.lock_or_recover(), UpdateStatus::Ready { installed: false, .. });
        if !waiting {
            return;
        }
        if busy_reason(app).is_none() {
            // "Restart now" is installing it already.
            let Some(_claim) = InstallClaim::try_acquire() else {
                return;
            };
            let Some((update, bytes)) = PENDING.lock_or_recover().take() else {
                return;
            };
            let (version, notes) = (update.version.clone(), update.body.clone());
            let installed = tauri::async_runtime::spawn_blocking(move || {
                let result = update.install(&bytes);
                (result, update, bytes)
            })
            .await;
            let Ok((result, update, bytes)) = installed else {
                set_status(
                    app,
                    UpdateStatus::Error {
                        message: "The update didn't install".into(),
                    },
                );
                return;
            };
            match result {
                Ok(()) => {
                    log::info!("[UPDATE] Installed {version} now that the app is idle");
                    set_status(
                        app,
                        UpdateStatus::Ready {
                            version,
                            notes,
                            installed: true,
                        },
                    );
                }
                Err(e) => {
                    *PENDING.lock_or_recover() = Some((update, bytes));
                    set_status(
                        app,
                        UpdateStatus::Error {
                            message: format!("The update didn't install: {e}"),
                        },
                    );
                }
            }
            return;
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
    }
}

/// What Settings shows: a copy that can't update itself would otherwise read as
/// idle for ever, as if a check were on its way.
pub(crate) fn status_for(supported: bool, status: UpdateStatus) -> UpdateStatus {
    if supported {
        status
    } else {
        UpdateStatus::Unsupported
    }
}

#[tauri::command]
pub fn get_update_status() -> UpdateStatus {
    status_for(updates_supported(), STATUS.lock_or_recover().clone())
}

#[tauri::command]
pub async fn check_for_update(app: AppHandle) -> Result<UpdateStatus, String> {
    if !updates_supported() {
        let status = UpdateStatus::Error {
            message: "This copy of Taurscribe can't update itself. Download the new version from the releases page."
                .into(),
        };
        set_status(&app, status.clone());
        return Ok(status);
    }
    check_and_fetch(&app, true).await
}

#[tauri::command]
pub async fn install_update(app: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || install_and_restart(&app))
        .await
        .map_err(|e| format!("The update didn't install: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_update_target_names_the_platform_and_gpu_flavor() {
        let target = update_target();
        let base = tauri_plugin_updater::target().unwrap();
        assert!(target.starts_with(&base), "{target}");
        if matches!(crate::speech::gpu::build_flavor(), "cpu" | "apple") {
            assert_eq!(target, base);
        } else {
            assert_eq!(target, format!("{base}-{}", crate::speech::gpu::build_flavor()));
        }
    }

    #[test]
    fn a_copy_that_cannot_update_itself_reports_that() {
        assert_eq!(status_for(false, UpdateStatus::Idle), UpdateStatus::Unsupported);
        assert_eq!(status_for(true, UpdateStatus::Idle), UpdateStatus::Idle);
        let json = serde_json::to_value(UpdateStatus::Unsupported).unwrap();
        assert_eq!(json["state"], "unsupported");
    }

    #[test]
    fn status_reaches_the_frontend_tagged_by_state() {
        let ready = UpdateStatus::Ready {
            version: "0.2.1".into(),
            notes: None,
            installed: true,
        };
        let json = serde_json::to_value(ready).unwrap();
        assert_eq!(json["state"], "ready");
        assert_eq!(json["version"], "0.2.1");
        assert_eq!(json["installed"], true);
    }
}
