//! Backing up the whole app to one file, and restoring it.
//!
//! A backup (`.taurscribe`) is a zip holding:
//! - `manifest.json`: when, from which computer, and what's inside;
//! - `data/transcript_history.db`: a consistent snapshot of the database
//!   (meetings, transcripts, notes, dictations, and optionally speaker
//!   profiles), with each row's computer filled in so it still says where it
//!   was made after it moves;
//! - `settings/settings.json`: the app's settings;
//! - `recordings/…`: the meetings folder's audio and speaker clips, if chosen.
//!
//! Models aren't included (they download again), and neither is anything that
//! belongs to one computer: its id, storage folders or sync folder.
//!
//! Restoring either adds what's missing here (meetings by their session id,
//! dictations by their sync id or text and time, speakers by name), or
//! replaces this computer's data and settings with the backup's. Replacing
//! first saves a backup of the current data and settings, and swaps the files
//! in when the app restarts, before anything has the database open.
use crate::app::error::AppResult;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Emitter, Manager};

mod archive;
mod merge_db;
mod replace_restore;

pub use archive::{create, estimate, inspect};
pub use replace_restore::apply_pending_restore;

#[cfg(test)]
use archive::{create_from_parts, recordings_to_pack, safe_relative, snapshot};
#[cfg(test)]
use merge_db::{merge, rehome_value};
#[cfg(test)]
use replace_restore::{
    apply_pending_restore_with, finish_restore, finish_restore_with, move_file_with, RestoreJournal, READY_MARKER,
};

/// Bumped only for changes an older app couldn't read.
const FORMAT: u32 = 1;
const MANIFEST: &str = "manifest.json";
const DB_ENTRY: &str = "data/transcript_history.db";
const SETTINGS_ENTRY: &str = "settings/settings.json";
const RECORDINGS: &str = "recordings/";
pub const EXTENSION: &str = "taurscribe";

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Manifest {
    pub format: u32,
    pub app_version: String,
    pub created_at: String,
    pub device_id: String,
    pub device_name: String,
    pub platform: String,
    /// The meetings folder on the computer that made it, so paths can be
    /// pointed at this computer's.
    pub recordings_dir: String,
    pub includes_audio: bool,
    pub includes_voices: bool,
    pub includes_settings: bool,
    pub meetings: u64,
    pub dictations: u64,
    pub speakers: u64,
    pub audio_files: u64,
    pub audio_bytes: u64,
    /// Recordings that belong in it but weren't in the folder when it was made.
    #[serde(default)]
    pub audio_missing: u64,
    #[serde(default)]
    pub oldest: Option<String>,
    #[serde(default)]
    pub newest: Option<String>,
}

/// What a backup would hold, for the choices before making one.
#[derive(Serialize, Debug)]
pub struct Estimate {
    pub meetings: u64,
    pub dictations: u64,
    pub speakers: u64,
    pub audio_files: u64,
    pub audio_bytes: u64,
    pub data_bytes: u64,
}

#[derive(Serialize, Debug, Default, PartialEq)]
pub struct RestoreReport {
    pub meetings_added: u64,
    pub meetings_skipped: u64,
    pub dictations_added: u64,
    pub dictations_skipped: u64,
    pub speakers_added: u64,
    pub files_copied: u64,
    /// Replacing: where the data and settings from before were saved.
    pub safety_backup: Option<String>,
    /// Replacing: the app restarts to swap the files in.
    pub restart: bool,
    /// Adding: the meetings that are new here, so lists can show them arrive.
    pub meeting_ids: Vec<i64>,
}

#[derive(Serialize, Clone)]
struct Progress {
    done: u64,
    total: u64,
}

/// Columns holding files in the meetings folder: plain paths, JSON lists of
/// them, or speaker-merge undo records (turns with their clips).
const PATH_COLUMNS: [(&str, &str); 10] = [
    ("meetings", "audio_path"),
    ("meeting_turns", "snippet_path"),
    ("meeting_turns", "candidate_snippets"),
    ("meeting_bookmarks", "recording_path"),
    ("speaker_vault", "snippet_path"),
    ("speaker_vault", "candidate_snippets"),
    ("speaker_voiceprints", "clip_path"),
    ("transcriptions", "review_audio_path"),
    ("meeting_speaker_merges", "turns_json"),
    ("voice_file_prints", "path"),
];

/// Speaker profiles and voiceprints: left out unless asked for.
const VOICE_TABLES: [&str; 5] = [
    "speaker_vault",
    "speaker_voiceprints",
    "speaker_rejections",
    "my_voice",
    "voice_file_prints",
];

fn db_path() -> AppResult<PathBuf> {
    Ok(crate::library::storage::app_data_root()?.join("transcript_history.db"))
}

fn settings_path() -> AppResult<PathBuf> {
    Ok(crate::app::test_profile::settings_dir()?.join("settings.json"))
}

fn recordings_dir() -> AppResult<PathBuf> {
    Ok(crate::library::storage::current_dir(
        crate::library::storage::Area::Recordings,
    )?)
}

fn scratch_dir(what: &str) -> AppResult<PathBuf> {
    let dir = crate::library::storage::app_data_root()?
        .join("temp")
        .join(format!("{what}-{:016x}", rand::random::<u64>()));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn pending_dir() -> AppResult<PathBuf> {
    Ok(crate::library::storage::app_data_root()?.join("restore-pending"))
}

fn safety_dir() -> AppResult<PathBuf> {
    Ok(crate::library::storage::app_data_root()?.join("backups"))
}

fn stamp() -> String {
    chrono::Local::now().format("%Y-%m-%d %H.%M.%S").to_string()
}

fn table_exists(conn: &Connection, table: &str) -> AppResult<bool> {
    match conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1",
        [table],
        |_| Ok(()),
    ) {
        Ok(()) => Ok(true),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn count(conn: &Connection, table: &str) -> AppResult<u64> {
    if !table_exists(conn, table)? {
        return Ok(0);
    }
    let n: i64 = conn.query_row(&format!("SELECT count(*) FROM \"{table}\""), [], |r| r.get(0))?;
    Ok(n as u64)
}

fn columns(conn: &Connection, table: &str) -> AppResult<Vec<String>> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info(\"{table}\")"))?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Whether the database at `path` can no longer be read as one.
fn is_damaged(path: &Path) -> bool {
    use rusqlite::{ErrorCode, OpenFlags};
    let check = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .and_then(|conn| conn.query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0)));
    match check {
        Ok(result) => result != "ok",
        Err(e) => matches!(
            e.sqlite_error_code(),
            Some(ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt)
        ),
    }
}

/// Restores `path`: "add" (keep everything here, add what's missing) or
/// "replace" (this computer's data and settings become the backup's, after
/// the app restarts).
pub fn restore(path: &Path, replace: bool, progress: &dyn Fn(u64, u64)) -> AppResult<RestoreReport> {
    let manifest = inspect(path)?;
    let work = scratch_dir("restore")?;
    let result = (|| -> AppResult<RestoreReport> {
        let mut zip = zip::ZipArchive::new(std::fs::File::open(path)?)?;
        let incoming = work.join("transcript_history.db");
        std::io::copy(
            &mut archive::capped_entry(zip.by_name(DB_ENTRY)?, u64::MAX)?,
            &mut std::fs::File::create(&incoming)?,
        )?;
        let root = crate::library::storage::resolve_dir(crate::library::storage::Area::Recordings)?;
        let mut report = RestoreReport::default();
        let staged_audio = work.join("recordings");
        if !replace && manifest.includes_audio {
            report.files_copied = archive::stage_recordings(&mut zip, &staged_audio, &root, progress)?;
        }
        if replace {
            let safety = safety_dir()?;
            std::fs::create_dir_all(&safety)?;
            let saved = safety.join(format!("Before restoring {}.{EXTENSION}", stamp()));
            // Claimed out here: "a backup is already running" must stop the
            // restore, not read as a damaged library below.
            let claim = archive::Claim::take()?;
            match archive::create_claimed(&claim, &saved, false, true, &|_, _| {}) {
                Ok(_) => report.safety_backup = Some(saved.to_string_lossy().into_owned()),
                // A damaged library is when a backup is needed most. Nothing can
                // be read from it to back up; the restore keeps the file itself.
                Err(e) if is_damaged(&db_path()?) => {
                    log::error!("[BACKUP] This library is damaged ({e}); restoring without a safety backup");
                }
                Err(e) => return Err(e),
            }
        }
        // Brings an older backup's tables up to this version.
        let src = crate::library::db::open_app_db(&incoming)?;
        if replace {
            merge_db::rehome_all(&src, &manifest.recordings_dir, &root)?;
            crate::library::meeting_sync::clear_sync_cursors(&src)?;
            report.files_copied =
                replace_restore::stage_replace(&src, &mut zip, &work, &root, manifest.includes_audio, progress)?;
            report.meetings_added = manifest.meetings;
            report.dictations_added = manifest.dictations;
            report.speakers_added = manifest.speakers;
            report.restart = true;
        } else {
            let dst = crate::meetings::commands::meetings::open_connection()?;
            let merged = merge_db::merge(&src, &dst, &manifest.recordings_dir, &root)?;
            if manifest.includes_audio {
                archive::publish_recordings(&staged_audio, &root)?;
            }
            report = RestoreReport {
                files_copied: report.files_copied,
                ..merged
            };
        }
        Ok(report)
    })();
    let _ = std::fs::remove_dir_all(&work);
    result
}

fn emit_progress(app: &AppHandle) -> impl Fn(u64, u64) + '_ {
    let last = std::sync::Mutex::new(std::time::Instant::now() - std::time::Duration::from_secs(1));
    move |done, total| {
        let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
        if last.elapsed().as_millis() >= 150 || done >= total {
            *last = std::time::Instant::now();
            let _ = app.emit(crate::app::events::BACKUP_PROGRESS, Progress { done, total });
        }
    }
}

fn recording_now(app: &AppHandle) -> bool {
    app.try_state::<crate::app::state::AudioState>()
        .is_some_and(|s| s.recording_handle.lock().map(|h| h.is_some()).unwrap_or(false))
}

#[tauri::command]
pub async fn backup_estimate() -> AppResult<Estimate> {
    tauri::async_runtime::spawn_blocking(estimate).await?
}

/// Saves a backup to `path` (from the save dialog).
#[tauri::command]
pub async fn backup_create(
    app: AppHandle,
    path: String,
    include_audio: bool,
    include_voices: bool,
) -> AppResult<Manifest> {
    tauri::async_runtime::spawn_blocking(move || {
        // A recordings move meanwhile would leave the backup reading a folder being emptied.
        let _recordings = crate::library::storage::hold_recordings_folder();
        create(Path::new(&path), include_audio, include_voices, &emit_progress(&app))
    })
    .await?
}

#[tauri::command]
pub async fn backup_inspect(path: String) -> AppResult<Manifest> {
    tauri::async_runtime::spawn_blocking(move || inspect(Path::new(&path))).await?
}

/// Restores a backup. `mode` is "add" or "replace"; replacing restarts the app.
#[tauri::command]
pub async fn backup_restore(app: AppHandle, path: String, mode: String) -> AppResult<RestoreReport> {
    let replace = match mode.as_str() {
        "add" => false,
        "replace" => true,
        _ => return Err("Choose whether to add the backup or replace what's here.".into()),
    };
    if recording_now(&app) {
        return Err("Stop recording first, then restore.".into());
    }
    // Replacing restarts the app: no recording may start from here until then.
    let no_recording = match app.try_state::<crate::app::state::AudioState>().filter(|_| replace) {
        Some(state) => {
            let guard = state.begin_recording_transition()?;
            if recording_now(&app) {
                return Err("Stop recording first, then restore.".into());
            }
            Some(guard)
        }
        None => None,
    };
    let handle = app.clone();
    let report = tauri::async_runtime::spawn_blocking(move || {
        // Restored audio must land in the recordings folder in use after any move.
        let _recordings = crate::library::storage::hold_recordings_folder();
        restore(Path::new(&path), replace, &emit_progress(&handle))
    })
    .await??;
    if report.restart {
        let app = app.clone();
        std::thread::spawn(move || {
            let _no_recording = no_recording;
            std::thread::sleep(std::time::Duration::from_millis(1200));
            app.restart();
        });
    } else {
        // Lists reload and show what arrived; new meetings go to the sync folder.
        let _ = app.emit(
            crate::app::events::MEETINGS_SYNCED,
            crate::library::meeting_sync::restore_synced(report.meeting_ids.clone(), report.dictations_added as usize),
        );
        crate::library::meeting_sync::request_sync();
    }
    Ok(report)
}

#[cfg(test)]
mod tests;
