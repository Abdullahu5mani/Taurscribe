//! Crash-safe "Replace" restore staging, journaling, and startup application.
use super::{archive, db_path, pending_dir, safety_dir, settings_path, stamp, SETTINGS_ENTRY};
use crate::app::error::AppResult;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Written last into a staged replace folder before it is published to `pending_dir()`.
pub(super) const READY_MARKER: &str = ".ready";

/// Written before the first rename of a replace, and removed once the live
/// database and settings are in place. The next start finishes or undoes from it.
#[derive(Serialize, Deserialize)]
pub(super) struct RestoreJournal {
    pub(super) aside: PathBuf,
    pub(super) live_db: PathBuf,
    pub(super) staged_db: PathBuf,
    pub(super) live_settings: Option<PathBuf>,
    pub(super) staged_settings: Option<PathBuf>,
    pub(super) staged_recordings: Option<PathBuf>,
    pub(super) recordings: PathBuf,
    pub(super) pending: PathBuf,
}

fn restore_journal_path() -> AppResult<PathBuf> {
    Ok(crate::library::storage::app_data_root()?.join("restore-journal.json"))
}

pub(super) fn write_restore_journal(path: &Path, journal: &RestoreJournal) -> AppResult<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    crate::library::storage::write_atomic(path, &serde_json::to_vec(journal)?)?;
    Ok(())
}

fn remove_restore_file(path: &Path) -> AppResult<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn db_sidecar(base: &Path, suffix: &str) -> PathBuf {
    PathBuf::from(format!("{}{suffix}", base.display()))
}

/// Stages all files for a "Replace" restore inside `work/pending`, writes the
/// ready marker last, and atomically renames the completed folder to `pending_dir()`.
pub(super) fn stage_replace(
    src: &Connection,
    zip: &mut zip::ZipArchive<std::fs::File>,
    work: &Path,
    live_recordings: &Path,
    includes_audio: bool,
    progress: &dyn Fn(u64, u64),
) -> AppResult<u64> {
    let staged = work.join("pending");
    std::fs::create_dir_all(&staged)?;
    let files_copied = if includes_audio {
        archive::stage_recordings(zip, &staged.join("recordings"), live_recordings, progress)?
    } else {
        0
    };
    src.execute(
        "VACUUM INTO ?1",
        [staged.join("transcript_history.db").to_string_lossy()],
    )?;
    if let Ok(f) = zip.by_name(SETTINGS_ENTRY) {
        let mut f = archive::capped_entry(f, archive::MAX_SETTINGS_BYTES)?;
        let mut out = std::fs::File::create(staged.join("settings.json"))?;
        std::io::copy(&mut f, &mut out)?;
        out.sync_all()?;
    }
    crate::library::storage::write_atomic(&staged.join(READY_MARKER), b"ready")?;
    let pending = pending_dir()?;
    match std::fs::remove_dir_all(&pending) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    std::fs::rename(&staged, &pending)?;
    Ok(files_copied)
}

/// Moves a file via `rename`, falling back to atomic copy+sync+rename + unlink
/// when source and destination span volumes (e.g. AppData\Local vs Roaming).
pub(super) fn move_file_with(
    from: &Path,
    to: &Path,
    rename: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> AppResult<()> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match rename(from, to) {
        Ok(()) => Ok(()),
        Err(_) => {
            let mut src = std::fs::File::open(from)?;
            archive::copy_to_file_atomic(&mut src, to)?;
            remove_restore_file(from)?;
            Ok(())
        }
    }
}

fn fs_rename(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::rename(from, to)
}

fn move_file_or_copy(from: &Path, to: &Path) -> AppResult<()> {
    move_file_with(from, to, fs_rename)
}

fn restore_db_from_aside(journal: &RestoreJournal) -> AppResult<()> {
    let saved = journal.aside.join("transcript_history.db");
    if !saved.is_file() {
        return Err("The backup restore stopped before the database was in place.".into());
    }
    for suffix in ["", "-wal", "-shm"] {
        remove_restore_file(&db_sidecar(&journal.live_db, suffix))?;
    }
    std::fs::rename(&saved, &journal.live_db)?;
    for suffix in ["-wal", "-shm"] {
        let from = journal.aside.join(format!("transcript_history.db{suffix}"));
        if from.exists() {
            std::fs::rename(&from, db_sidecar(&journal.live_db, suffix))?;
        }
    }
    Ok(())
}

pub(super) fn finish_restore_with(
    journal: &RestoreJournal,
    journal_path: &Path,
    mut rename_db: impl FnMut(&Path, &Path) -> std::io::Result<()>,
    mut move_settings: impl FnMut(&Path, &Path) -> AppResult<()>,
) -> AppResult<()> {
    std::fs::create_dir_all(&journal.aside)?;
    if journal.staged_db.is_file() {
        let aside_db = journal.aside.join("transcript_history.db");
        if aside_db.exists() {
            // A prior attempt already archived the original DB into aside/.
            // Remove any post-failure stub at live_db instead of overwriting aside/.
            for suffix in ["", "-wal", "-shm"] {
                remove_restore_file(&db_sidecar(&journal.live_db, suffix))?;
            }
        } else {
            // The database and its -wal/-shm move together: if one can't, the
            // ones already moved go back, so the app never starts without its data.
            let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
            for suffix in ["", "-wal", "-shm"] {
                let from = db_sidecar(&journal.live_db, suffix);
                if from.exists() {
                    let to = journal.aside.join(format!("transcript_history.db{suffix}"));
                    if let Err(e) = std::fs::rename(&from, &to) {
                        for (from, to) in moved.iter().rev() {
                            if let Err(rb) = std::fs::rename(to, from) {
                                log::error!("[BACKUP] Could not put {} back: {rb}", from.display());
                            }
                        }
                        return Err(e.into());
                    }
                    moved.push((from, to));
                }
            }
        }
        if let Err(e) = rename_db(&journal.staged_db, &journal.live_db) {
            if aside_db.is_file() {
                match restore_db_from_aside(journal) {
                    // Rolled back: this restore must not run again at the next
                    // start, over whatever is recorded meanwhile.
                    Ok(()) => abandon_restore(journal, journal_path),
                    Err(rb) => log::error!("[BACKUP] Could not roll back live database after swap failure: {rb}"),
                }
            }
            return Err(e.into());
        }
    } else if !journal.live_db.exists() {
        // The live database was set aside and the staged one never landed.
        restore_db_from_aside(journal)?;
        return clear_restore_staging(journal, journal_path);
    }
    if let (Some(staged), Some(live)) = (&journal.staged_settings, &journal.live_settings) {
        if staged.is_file() {
            let aside_settings = journal.aside.join("settings.json");
            if aside_settings.exists() {
                remove_restore_file(live)?;
            } else if live.exists() {
                move_settings(live, &aside_settings)?;
            }
            if let Some(parent) = live.parent() {
                std::fs::create_dir_all(parent)?;
            }
            if let Err(e) = move_settings(staged, live) {
                if !live.exists() && aside_settings.is_file() {
                    if let Err(rb) = move_settings(&aside_settings, live) {
                        log::error!("[BACKUP] Could not roll back settings.json after swap failure: {rb}");
                    }
                }
                return Err(e);
            }
        }
    }
    if let Some(staged) = &journal.staged_recordings {
        archive::publish_recordings(staged, &journal.recordings)?;
    }
    clear_restore_staging(journal, journal_path)
}

pub(super) fn finish_restore(journal: &RestoreJournal, journal_path: &Path) -> AppResult<()> {
    finish_restore_with(journal, journal_path, fs_rename, move_file_or_copy)
}

/// Drops a restore that failed and was rolled back, so the next start doesn't
/// replay it over whatever is recorded meanwhile. The staged copy stays (no
/// longer marked ready) until the next restore replaces it; the failure is logged.
fn abandon_restore(journal: &RestoreJournal, journal_path: &Path) {
    log::error!("[BACKUP] Restoring the backup failed; this computer's data was put back and the restore was dropped");
    if let Err(e) = remove_restore_file(&journal.pending.join(READY_MARKER)) {
        log::error!("[BACKUP] Could not unmark the failed restore: {e}");
    }
    // Still marked (its folder can't be changed): move it out of the way.
    if is_pending_ready(&journal.pending) {
        let parked = journal
            .pending
            .with_file_name(format!("restore-failed-{:016x}", rand::random::<u64>()));
        if let Err(e) = std::fs::rename(&journal.pending, &parked) {
            log::error!("[BACKUP] Could not set the failed restore aside: {e}");
        }
    }
    if let Err(e) = remove_restore_file(journal_path) {
        log::error!("[BACKUP] Could not remove the failed restore's journal: {e}");
    }
}

fn clear_restore_staging(journal: &RestoreJournal, journal_path: &Path) -> AppResult<()> {
    match std::fs::remove_dir_all(&journal.pending) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    remove_restore_file(journal_path)
}

pub(super) fn is_pending_ready(pending: &Path) -> bool {
    pending.join(READY_MARKER).is_file() && pending.join("transcript_history.db").is_file()
}

pub(super) fn apply_pending_restore_with(
    journal_path: &Path,
    pending: &Path,
    build_journal: impl FnOnce() -> AppResult<RestoreJournal>,
) -> AppResult<bool> {
    let have_journal = journal_path.is_file();
    let have_pending = is_pending_ready(pending);
    if !have_journal && !have_pending {
        return Ok(false);
    }
    if have_journal {
        let journal: RestoreJournal = serde_json::from_slice(&std::fs::read(journal_path)?)?;
        finish_restore(&journal, journal_path)?;
        return Ok(true);
    }
    let journal = build_journal()?;
    write_restore_journal(journal_path, &journal)?;
    finish_restore(&journal, journal_path)?;
    Ok(true)
}

/// At startup, before anything opens the database: swaps in a backup that
/// "Replace" staged. What it replaces is kept under `backups/`.
pub fn apply_pending_restore() {
    let Ok(journal_path) = restore_journal_path() else {
        return;
    };
    let Ok(pending) = pending_dir() else {
        return;
    };
    let result = apply_pending_restore_with(&journal_path, &pending, || {
        let settings = pending.join("settings.json");
        let staged_settings = settings.is_file().then_some(settings);
        let recordings_staged = pending.join("recordings");
        let staged_recordings = recordings_staged.is_dir().then_some(recordings_staged);
        Ok(RestoreJournal {
            aside: safety_dir()?.join(format!("Replaced {}", stamp())),
            live_db: db_path()?,
            staged_db: pending.join("transcript_history.db"),
            live_settings: staged_settings.as_ref().map(|_| settings_path()).transpose()?,
            staged_settings,
            staged_recordings: staged_recordings.clone(),
            recordings: if staged_recordings.is_some() {
                crate::library::storage::resolve_dir(crate::library::storage::Area::Recordings)?
            } else {
                PathBuf::new()
            },
            pending: pending.clone(),
        })
    });
    match result {
        Ok(true) => log::info!("[BACKUP] Restored a backup; the replaced data is in backups/"),
        Ok(false) => {}
        Err(e) => log::error!("[BACKUP] Could not finish restoring a backup: {e}"),
    }
}
