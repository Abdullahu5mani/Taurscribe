//! Moving storage areas (copy/hard-link, verification, journal, and SQLite path rewriting).

use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use super::{app_data_root, current_dir, disk_info, same_device, same_place, write_atomic, Area};

/// Written before a recordings move rewrites the paths in the database, and
/// removed once the new folder is saved in storage.json. If the app stops in
/// between, the next start puts the database paths back: the files are still
/// in the old folder, which is only emptied after the switch is saved.
#[derive(Debug, Serialize, Deserialize, PartialEq)]
pub(super) struct MoveJournal {
    pub(super) old: PathBuf,
    pub(super) new: PathBuf,
}

pub(super) fn journal_path() -> Result<PathBuf, String> {
    Ok(app_data_root()?.join("storage-move.json"))
}

/// Rewrites the database paths from `entry.old` to `entry.new`, then saves the
/// folder switch. If saving fails the paths are put back, so the database
/// always matches the folder in use.
pub(super) fn publish_recordings_move(
    journal: &Path,
    entry: &MoveJournal,
    rewrite: &mut dyn FnMut(&Path, &Path) -> Result<(), String>,
    save: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let json = serde_json::to_vec(entry).map_err(|e| e.to_string())?;
    write_atomic(journal, &json).map_err(|e| format!("Could not start the move: {e}"))?;
    // The rewrite is one transaction: on failure nothing changed.
    if let Err(e) = rewrite(&entry.old, &entry.new) {
        let _ = std::fs::remove_file(journal);
        return Err(e);
    }
    if let Err(e) = save() {
        match rewrite(&entry.new, &entry.old) {
            Ok(()) => {
                let _ = std::fs::remove_file(journal);
            }
            Err(undo) => log::warn!("[STORAGE] Could not put recording paths back ({undo}); retrying at next start"),
        }
        return Err(e);
    }
    let _ = std::fs::remove_file(journal);
    Ok(())
}

/// Finishes a recordings move the app was stopped in the middle of (see
/// MoveJournal). `in_use` is the recordings folder storage.json names now.
pub(super) fn recover_recordings_move(
    journal: &Path,
    in_use: &Path,
    rewrite: &mut dyn FnMut(&Path, &Path) -> Result<(), String>,
) -> Result<(), String> {
    let Ok(text) = std::fs::read_to_string(journal) else {
        return Ok(());
    };
    let entry: MoveJournal =
        serde_json::from_str(&text).map_err(|e| format!("Unreadable {}: {e}", journal.display()))?;
    // Saved already: the move had finished. Otherwise undo the path rewrite.
    if !same_place(in_use, &entry.new) {
        rewrite(&entry.new, &entry.old)?;
        log::info!(
            "[STORAGE] Undid an interrupted move of recordings to {}",
            entry.new.display()
        );
    }
    std::fs::remove_file(journal).map_err(|e| e.to_string())
}

/// Called at startup, before recordings are used.
pub fn recover_interrupted_move() {
    let result = journal_path().and_then(|journal| {
        let in_use = current_dir(Area::Recordings)?;
        recover_recordings_move(&journal, &in_use, &mut |from, to| rewrite_recording_paths(from, to))
    });
    if let Err(e) = result {
        log::warn!("[STORAGE] Could not finish an interrupted recordings move: {e}");
    }
}

#[derive(Clone, Serialize)]
pub(super) struct MoveProgress {
    pub(super) area: Area,
    pub(super) done_bytes: u64,
    pub(super) total_bytes: u64,
}

pub(super) struct MovePlan {
    pub(super) old: PathBuf,
    pub(super) new: PathBuf,
    /// Total bytes to copy when files must be moved; `None` for config-only switches.
    pub(super) copy_bytes: Option<u64>,
    pub(super) stays: Stays,
}

/// Which entries of the folder being moved stay where they are: the other
/// area's, when the two keep their files in one folder or one inside the other.
#[derive(Debug, Default, Clone)]
pub(super) struct Stays {
    /// Both areas use this folder; each owns its own top-level entries.
    shared: Option<(PathBuf, Area)>,
    /// The other area's folder, somewhere inside the one moving.
    nested: Option<PathBuf>,
}

impl Stays {
    fn holds(&self, path: &Path) -> bool {
        self.nested.as_deref() == Some(path)
            || self.shared.as_ref().is_some_and(|(root, moving)| {
                path.parent() == Some(root.as_path())
                    && path
                        .file_name()
                        .is_some_and(|name| is_recording_entry(name) != (*moving == Area::Recordings))
            })
    }
}

/// What the app keeps at the top of a recordings folder; anything else in a
/// shared folder goes with the models.
fn is_recording_entry(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy().to_ascii_lowercase();
    ["audio", "snippets", "voicebank", "continuation"].contains(&name.as_str()) || name.starts_with("earlier-folder-")
}

/// The names leading from `outer` down to `inner`; empty when they're one folder.
fn names_below(inner: &Path, outer: &Path) -> Option<Vec<std::ffi::OsString>> {
    // By identity, so another spelling of the same folder counts.
    let same = |a: &Path, b: &Path| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if let (Ok(a), Ok(b)) = (std::fs::metadata(a), std::fs::metadata(b)) {
                return (a.dev(), a.ino()) == (b.dev(), b.ino());
            }
        }
        same_place(a, b)
    };
    let inner = inner.canonicalize().unwrap_or_else(|_| inner.to_path_buf());
    let mut at = inner.as_path();
    let mut names = Vec::new();
    while !same(at, outer) {
        names.push(at.file_name()?.to_os_string());
        at = at.parent()?;
    }
    names.reverse();
    Some(names)
}

/// Works out what a move of `area`'s files from `old` leaves for the other
/// area in `other`, refusing layouts where the two can't be told apart.
fn stays_behind(area: Area, old: &Path, other: &Path) -> Result<Stays, String> {
    let mut stays = Stays::default();
    if let Some(below) = names_below(other, old) {
        match below.first() {
            None => stays.shared = Some((old.to_path_buf(), area)),
            Some(first) if area == Area::Recordings && is_recording_entry(first) => {
                return Err(
                    "The models folder is among these recordings, so they can't be moved apart. Move the models first."
                        .into(),
                )
            }
            Some(_) => stays.nested = Some(below.iter().fold(old.to_path_buf(), |path, name| path.join(name))),
        }
    } else if area == Area::Models
        && names_below(old, other).is_some_and(|below| below.first().is_some_and(|first| is_recording_entry(first)))
    {
        return Err("This folder also holds recordings. Change the models folder without moving files.".into());
    }
    Ok(stays)
}

/// The size of what a move takes, links aside.
fn moving_size(dir: &Path, stays: &Stays) -> u64 {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| !stays.holds(&entry.path()))
        .map(|entry| match entry.file_type() {
            Ok(t) if t.is_dir() => moving_size(&entry.path(), stays),
            Ok(t) if t.is_file() => entry.metadata().map(|m| m.len()).unwrap_or(0),
            _ => 0,
        })
        .sum()
}

/// A link is neither copied nor followed, so a move that met one would leave
/// its files behind while saying they had moved.
fn refuse_link(path: &Path) -> Result<(), String> {
    Err(format!(
        "{} is a link to somewhere else, so it can't be moved. Replace it with what it points to, or change the \
         folder without moving files.",
        path.display()
    ))
}

/// Why `dir` can't hold Taurscribe's files, if it can't. Recordings are
/// readable by the app's web view, and a move deletes the old folder's files
/// afterwards, so a whole drive, the home folder, a hidden settings folder
/// (such as ~/.ssh) or a system folder is refused.
pub(super) fn unsuitable_folder(dir: &Path, home: Option<&Path>, app_root: Option<&Path>) -> Option<String> {
    use std::path::Component;
    if dir
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Some("Pick a folder path without . or .. in it.".into());
    }
    // "/", "D:\\" and, on a Mac, "/Volumes/Drive".
    let whole_drive =
        dir.parent().is_none() || (cfg!(target_os = "macos") && dir.parent() == Some(Path::new("/Volumes")));
    if whole_drive {
        return Some("Pick or create a folder on that drive rather than the whole drive.".into());
    }
    if home == Some(dir) {
        return Some("Pick or create a folder inside your home folder rather than the home folder itself.".into());
    }
    if let Some(home) = home {
        if let Ok(rest) = dir.strip_prefix(home) {
            if rest
                .components()
                .next()
                .is_some_and(|c| c.as_os_str().to_string_lossy().starts_with('.'))
            {
                return Some("Pick a folder that isn't a hidden settings folder.".into());
            }
        }
    }
    if app_root == Some(dir) {
        return Some("Pick a folder other than Taurscribe's own data folder.".into());
    }
    const SYSTEM: &[&str] = if cfg!(windows) {
        &[
            "C:\\Windows",
            "C:\\Program Files",
            "C:\\Program Files (x86)",
            "C:\\ProgramData",
        ]
    } else if cfg!(target_os = "macos") {
        &[
            "/System",
            "/Library",
            "/Applications",
            "/usr",
            "/bin",
            "/sbin",
            "/etc",
            "/private/etc",
            "/dev",
            "/cores",
        ]
    } else {
        &[
            "/etc", "/usr", "/bin", "/sbin", "/boot", "/dev", "/proc", "/sys", "/lib", "/lib64", "/var/lib", "/root",
        ]
    };
    let system = SYSTEM.iter().any(|root| {
        let root = Path::new(root);
        if cfg!(windows) {
            let (d, r) = (
                dir.to_string_lossy().to_lowercase(),
                root.to_string_lossy().to_lowercase(),
            );
            d == r || d.starts_with(&format!("{r}\\"))
        } else {
            dir.starts_with(root)
        }
    });
    if system {
        return Some("Pick a folder outside the system folders.".into());
    }
    None
}

/// Validates target path, writability, containment, free space, and filename
/// conflicts before any loaded models are unloaded or any files are copied.
/// `sharing` is the area moving and the other area's folder.
pub(super) fn prepare_location_switch(
    old: PathBuf,
    new: PathBuf,
    move_files: bool,
    sharing: Option<(Area, &Path)>,
) -> Result<MovePlan, String> {
    if new.as_os_str().is_empty() || !new.is_absolute() {
        return Err("Pick a full folder path.".into());
    }
    let home = dirs::home_dir();
    let app_root = app_data_root().ok();
    for candidate in std::iter::once(new.clone()).chain(new.canonicalize().ok()) {
        if let Some(reason) = unsuitable_folder(&candidate, home.as_deref(), app_root.as_deref()) {
            return Err(reason);
        }
    }
    std::fs::create_dir_all(&new).map_err(|e| format!("Can't use {}: {e}", new.display()))?;
    let probe = new.join(".taurscribe-write-test");
    std::fs::write(&probe, b"ok").map_err(|e| format!("Taurscribe can't write to {}: {e}", new.display()))?;
    let _ = std::fs::remove_file(&probe);

    let copying = move_files && old.exists() && !same_place(&old, &new);
    let mut stays = Stays::default();
    let copy_bytes = if copying {
        if new
            .canonicalize()
            .ok()
            .zip(old.canonicalize().ok())
            .is_some_and(|(n, o)| n.starts_with(&o))
        {
            return Err("The new folder can't be inside the current one.".into());
        }
        if old
            .canonicalize()
            .ok()
            .zip(new.canonicalize().ok())
            .is_some_and(|(o, n)| o.starts_with(&n))
        {
            return Err("The new folder can't contain the current one.".into());
        }
        if let Some((area, other)) = sharing {
            stays = stays_behind(area, &old, other)?;
        }
        let total = moving_size(&old, &stays);
        // On the same volume files are hard-linked and need no space.
        if let (false, (Some(free), _, _)) = (same_device(&old, &new), disk_info(&new)) {
            if free < total {
                return Err(format!(
                    "Not enough space: {:.1} GB needed, {:.1} GB free.",
                    total as f64 / 1e9,
                    free as f64 / 1e9
                ));
            }
        }
        Mover::check_conflicts(&old, &new, &stays)?;
        Some(total)
    } else {
        None
    };

    Ok(MovePlan {
        old,
        new,
        copy_bytes,
        stays,
    })
}

/// Runs preflight validation before unloading models, applies the switch while
/// `guards` are held, drops `guards`, and only then publishes unload events.
#[allow(clippy::too_many_arguments)]
pub(super) fn run_guarded_location_switch<G, T>(
    guards: G,
    old: PathBuf,
    new: PathBuf,
    move_files: bool,
    sharing: Option<(Area, &Path)>,
    unload_for_copy: impl FnOnce(&G) -> Result<(bool, bool), String>,
    apply: impl FnOnce(MovePlan) -> Result<T, String>,
    on_unloaded: impl FnOnce(bool, bool),
) -> Result<T, String> {
    let mut asr_unloaded = false;
    let mut llm_unloaded = false;
    let result = (|| {
        let plan = prepare_location_switch(old, new, move_files, sharing)?;
        if plan.copy_bytes.is_some() {
            let (asr, llm) = unload_for_copy(&guards)?;
            asr_unloaded = asr;
            llm_unloaded = llm;
        }
        apply(plan)
    })();
    // Native unload happened even if copying failed. Publish it after all
    // exclusion is released so the UI can reload from the effective folder.
    drop(guards);
    on_unloaded(asr_unloaded, llm_unloaded);
    result
}

pub(super) struct Mover<'a> {
    pub(super) on_progress: &'a dyn Fn(u64, u64),
    pub(super) total: u64,
    pub(super) done: u64,
    pub(super) last_emit: Instant,
    /// Destinations proven identical to their source (linked, copied and
    /// compared, or already there and equal): their sources can be removed
    /// without reading both files again.
    pub(super) verified: std::collections::HashSet<PathBuf>,
    pub(super) stays: Stays,
}

impl<'a> Mover<'a> {
    pub(super) fn new(on_progress: &'a dyn Fn(u64, u64), total: u64) -> Self {
        Self {
            on_progress,
            total,
            done: 0,
            last_emit: Instant::now(),
            verified: Default::default(),
            stays: Default::default(),
        }
    }

    fn advance(&mut self, bytes: u64) {
        self.done += bytes;
        if self.last_emit.elapsed().as_millis() >= 150 || self.done >= self.total {
            self.last_emit = Instant::now();
            (self.on_progress)(self.done, self.total);
        }
    }

    pub(super) fn copy_file(&mut self, src: &Path, dst: &Path) -> Result<(), String> {
        let tmp = dst.with_extension(format!("taurscribe-moving-{:016x}", rand::random::<u64>()));
        let mut input = std::fs::File::open(src).map_err(|e| format!("Could not read {}: {e}", src.display()))?;
        let mut output = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .map_err(|e| format!("Could not write {}: {e}", tmp.display()))?;
        let result = (|| -> Result<(), String> {
            let mut buf = vec![0u8; 4 << 20];
            loop {
                let n = input
                    .read(&mut buf)
                    .map_err(|e| format!("Read failed for {}: {e}", src.display()))?;
                if n == 0 {
                    break;
                }
                output
                    .write_all(&buf[..n])
                    .map_err(|e| format!("Write failed for {}: {e}", dst.display()))?;
                self.advance(n as u64);
            }
            // Keep the modified time: Align's word timings and the sync cache
            // key recordings by size and modified time.
            if let Ok(modified) = input.metadata().and_then(|m| m.modified()) {
                let _ = output.set_modified(modified);
            }
            output
                .sync_all()
                .map_err(|e| format!("Could not flush {}: {e}", dst.display()))?;
            drop(output);
            if !files_equal(src, &tmp)? {
                return Err(format!(
                    "Copy of {} did not match the original; the original was kept.",
                    src.display()
                ));
            }
            if dst.exists() {
                return Err(format!(
                    "{} appeared during the move; both files were kept.",
                    dst.display()
                ));
            }
            std::fs::rename(&tmp, dst).map_err(|e| format!("Could not finish {}: {e}", dst.display()))?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result
    }

    /// Check all destination names before writing anything.
    pub(super) fn check_conflicts(src: &Path, dst: &Path, stays: &Stays) -> Result<(), String> {
        for entry in std::fs::read_dir(src).map_err(|e| format!("Could not read {}: {e}", src.display()))? {
            let entry = entry.map_err(|e| e.to_string())?;
            let from = entry.path();
            let to = dst.join(entry.file_name());
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            if stays.holds(&from) {
                continue;
            }
            if kind.is_symlink() {
                refuse_link(&from)?;
            }
            if kind.is_dir() {
                if to.exists() && !to.is_dir() {
                    return Err(format!(
                        "{} is a file where a folder is needed; no files were moved.",
                        to.display()
                    ));
                }
                Self::check_conflicts(&from, &to, stays)?;
            } else if kind.is_file() && to.exists() && !files_equal(&from, &to)? {
                return Err(format!(
                    "{} already contains a different file; no files were moved.",
                    to.display()
                ));
            }
        }
        Ok(())
    }

    /// Copy and verify every file. Source files stay put until configuration and
    /// database paths are committed, so a failed migration leaves them usable.
    pub(super) fn copy_contents(&mut self, src: &Path, dst: &Path) -> Result<(), String> {
        std::fs::create_dir_all(dst).map_err(|e| format!("Could not create {}: {e}", dst.display()))?;
        let entries = std::fs::read_dir(src).map_err(|e| format!("Could not read {}: {e}", src.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("Could not read an entry in {}: {e}", src.display()))?;
            let from = entry.path();
            let to = dst.join(entry.file_name());
            let ft = entry.file_type().map_err(|e| e.to_string())?;
            if self.stays.holds(&from) {
                continue;
            }
            if ft.is_symlink() {
                refuse_link(&from)?;
            }
            if ft.is_dir() {
                self.copy_contents(&from, &to)?;
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
            if to.exists() {
                if files_equal(&from, &to)? {
                    self.verified.insert(to);
                    self.advance(len);
                    continue;
                }
                return Err(format!(
                    "{} already contains a different file; neither file was overwritten.",
                    to.display()
                ));
            }
            // Same volume: a second name for the file is instant and needs no
            // copy; the source name is removed once the switch is committed.
            if std::fs::hard_link(&from, &to).is_err() {
                self.copy_file(&from, &to)?;
            } else {
                self.advance(len);
            }
            self.verified.insert(to);
        }
        Ok(())
    }
}

pub(super) fn remove_verified_sources(
    src: &Path,
    dst: &Path,
    verified: &std::collections::HashSet<PathBuf>,
    stays: &Stays,
) -> Result<(), String> {
    for entry in std::fs::read_dir(src).map_err(|e| format!("Could not read {}: {e}", src.display()))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let kind = entry.file_type().map_err(|e| e.to_string())?;
        // Not even an empty folder of the other area's is removed.
        if stays.holds(&from) {
            continue;
        }
        if kind.is_dir() {
            remove_verified_sources(&from, &to, verified, stays)?;
            let _ = std::fs::remove_dir(&from);
        } else if kind.is_file() && verified.contains(&to) {
            std::fs::remove_file(&from).map_err(|e| format!("Could not remove {}: {e}", from.display()))?;
        }
    }
    Ok(())
}

fn files_equal(a: &Path, b: &Path) -> Result<bool, String> {
    let mut left = std::fs::File::open(a).map_err(|e| format!("Could not read {}: {e}", a.display()))?;
    let mut right = std::fs::File::open(b).map_err(|e| format!("Could not read {}: {e}", b.display()))?;
    let len = left.metadata().map_err(|e| e.to_string())?.len();
    if len != right.metadata().map_err(|e| e.to_string())?.len() {
        return Ok(false);
    }
    // Small files (snippet WAVs) don't need 4 MiB buffers.
    let cap = (len as usize).clamp(1, 4 << 20);
    let mut a_buf = vec![0u8; cap];
    let mut b_buf = vec![0u8; cap];
    loop {
        let n = left.read(&mut a_buf).map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(true);
        }
        right.read_exact(&mut b_buf[..n]).map_err(|e| e.to_string())?;
        if a_buf[..n] != b_buf[..n] {
            return Ok(false);
        }
    }
}

fn relocated_path(value: &str, old: &Path, new: &Path) -> Option<String> {
    Path::new(value).strip_prefix(old).ok().map(|relative| {
        if relative.as_os_str().is_empty() {
            new.to_string_lossy().into_owned()
        } else {
            new.join(relative).to_string_lossy().into_owned()
        }
    })
}

/// Recordings keep absolute paths in the history database; point only paths
/// inside the old directory at the new one. Update every column in one transaction.
fn relocated_path_list(value: &str, old: &Path, new: &Path) -> Result<Option<String>, String> {
    if value.trim().is_empty() {
        return Ok(None);
    }
    let mut paths: Vec<String> = serde_json::from_str(value).map_err(|e| format!("Invalid sample paths: {e}"))?;
    let mut changed = false;
    for path in &mut paths {
        if let Some(next) = relocated_path(path, old, new) {
            *path = next;
            changed = true;
        }
    }
    if changed {
        Ok(Some(serde_json::to_string(&paths).map_err(|e| e.to_string())?))
    } else {
        Ok(None)
    }
}

fn relocated_merge_paths(value: &str, old: &Path, new: &Path) -> Result<Option<String>, String> {
    let mut turns: Vec<serde_json::Value> =
        serde_json::from_str(value).map_err(|e| format!("Invalid merge snapshot: {e}"))?;
    let mut changed = false;
    for turn in &mut turns {
        if let Some(path) = turn
            .get("snippet_path")
            .and_then(|v| v.as_str())
            .and_then(|p| relocated_path(p, old, new))
        {
            turn["snippet_path"] = path.into();
            changed = true;
        }
        // The undo record stores candidate_snippets as an encoded JSON string.
        if let Some(paths) = turn.get("candidate_snippets").and_then(|v| v.as_str()) {
            if let Some(next) = relocated_path_list(paths, old, new)? {
                turn["candidate_snippets"] = next.into();
                changed = true;
            }
        }
    }
    if changed {
        Ok(Some(serde_json::to_string(&turns).map_err(|e| e.to_string())?))
    } else {
        Ok(None)
    }
}

/// A recording key, `<path>:<size>:<modified ns>` (Align's word timings and
/// the sync cache), for the same recording at its new path. When the file at
/// the new path is the one the key described, the key takes its modified
/// time, in case the move changed it; otherwise only the path changes, so a
/// stale key stays stale.
pub(super) fn relocated_audio_key(value: &str, old: &Path, new: &Path) -> Option<String> {
    let mut parts = value.rsplitn(3, ':');
    let (modified, size, path) = (parts.next()?, parts.next()?, parts.next()?);
    if modified.is_empty() || size.is_empty() || !modified.bytes().chain(size.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let moved = relocated_path(path, old, new)?;
    let key_of = |p: &str| -> Option<(u64, u128)> {
        let meta = std::fs::metadata(p).ok()?;
        let time = meta
            .modified()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_nanos();
        Some((meta.len(), time))
    };
    let still_valid = key_of(path).is_some_and(|(len, time)| len.to_string() == size && time.to_string() == modified);
    match key_of(&moved) {
        Some((len, time)) if still_valid && len.to_string() == size => Some(format!("{moved}:{len}:{time}")),
        _ => Some(format!("{moved}:{size}:{modified}")),
    }
}

pub(super) fn rewrite_recording_paths_in_db(
    conn: &mut rusqlite::Connection,
    old: &Path,
    new: &Path,
) -> Result<(), String> {
    use rusqlite::OptionalExtension;
    // Immediate: it reads every row and then writes, so it must hold the write
    // lock from the start instead of failing at the first write.
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let columns = [
        ("meetings", "audio_path", "path"),
        ("transcriptions", "review_audio_path", "path"),
        ("meeting_turns", "snippet_path", "path"),
        ("meeting_turns", "candidate_snippets", "paths"),
        ("speaker_vault", "snippet_path", "path"),
        ("speaker_vault", "candidate_snippets", "paths"),
        ("speaker_voiceprints", "clip_path", "path"),
        ("voice_file_prints", "path", "path"),
        ("meeting_speaker_merges", "turns_json", "turns"),
        // Keys that start with the recording's path.
        ("meeting_word_timings", "audio_key", "key"),
        ("meeting_sync_state", "audio_key", "key"),
    ];
    for (table, column, kind) in columns {
        let table_exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [table],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        if table_exists.is_none() {
            continue;
        }
        let has_column = {
            let mut stmt = tx
                .prepare(&format!("PRAGMA table_info({table})"))
                .map_err(|e| e.to_string())?;
            let columns = stmt
                .query_map([], |row| row.get::<_, String>(1))
                .map_err(|e| e.to_string())?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|e| e.to_string())?;
            columns.iter().any(|name| name == column)
        };
        if !has_column {
            continue;
        }
        let rows: Vec<(i64, String)> = {
            let mut stmt = tx
                .prepare(&format!(
                    "SELECT rowid, {column} FROM {table} WHERE {column} IS NOT NULL"
                ))
                .map_err(|e| e.to_string())?;
            let collected = stmt
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(|e| e.to_string())?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(|e| e.to_string())?;
            collected
        };
        for (rowid, value) in rows {
            let replacement = match kind {
                "paths" => relocated_path_list(&value, old, new)?,
                "turns" => relocated_merge_paths(&value, old, new)?,
                "key" => relocated_audio_key(&value, old, new),
                _ => relocated_path(&value, old, new),
            };
            if let Some(replacement) = replacement {
                tx.execute(
                    &format!("UPDATE {table} SET {column} = ?1 WHERE rowid = ?2"),
                    rusqlite::params![replacement, rowid],
                )
                .map_err(|e| format!("Could not update {table}.{column}: {e}"))?;
            }
        }
    }
    tx.commit().map_err(|e| format!("Could not save recording paths: {e}"))
}

pub(super) fn rewrite_recording_paths(old: &Path, new: &Path) -> Result<(), String> {
    let db = app_data_root()?.join("transcript_history.db");
    if !db.exists() {
        return Ok(());
    }
    let mut conn = rusqlite::Connection::open(&db).map_err(|e| e.to_string())?;
    crate::library::db::configure(&conn)?;
    rewrite_recording_paths_in_db(&mut conn, old, new)
}
