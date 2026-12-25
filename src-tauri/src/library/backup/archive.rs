//! Archive I/O for backups: estimating size, snapshotting SQLite, creating
//! and inspecting `.taurscribe` zip archives, and staging/publishing recordings.
use super::{
    count, db_path, merge_db, recordings_dir, scratch_dir, settings_path, table_exists, Estimate, Manifest, DB_ENTRY,
    EXTENSION, FORMAT, MANIFEST, RECORDINGS, SETTINGS_ENTRY, VOICE_TABLES,
};
use crate::app::error::{AppError, AppResult};
use rusqlite::Connection;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// Every file in the meetings folder worth keeping, with its path inside it
/// (`/`-separated). Unfinished recordings waiting to be continued are left out.
/// A folder that can't be read is an error, never "no recordings".
fn recording_files(root: &Path) -> std::io::Result<Vec<(String, PathBuf, u64)>> {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<(String, PathBuf, u64)>) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || (rel.is_empty() && name == "continuation") {
                continue;
            }
            let path = entry.path();
            let child = if rel.is_empty() { name } else { format!("{rel}/{name}") };
            match entry.file_type() {
                Ok(t) if t.is_dir() => walk(&path, &child, out)?,
                Ok(t) if t.is_file() => {
                    let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    out.push((child, path, size));
                }
                _ => {}
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(root, "", &mut out)?;
    out.sort();
    Ok(out)
}

/// Each recording's name in the backup, where it is, and its size.
type FilesToPack = Vec<(String, PathBuf, u64)>;

/// The recordings a backup of `conn`'s meetings packs from `root`, and how many
/// meetings' recordings aren't among them. When the folder can't be read (its
/// drive is unplugged) this fails: a backup that says "with recordings" but
/// holds none would only be noticed when it was needed.
pub(super) fn recordings_to_pack(conn: &Connection, root: &Path, custom_folder: bool) -> AppResult<(FilesToPack, u64)> {
    let referenced: Vec<PathBuf> = conn
        .prepare("SELECT audio_path FROM meetings WHERE audio_path IS NOT NULL AND audio_path<>''")?
        .query_map([], |r| Ok(PathBuf::from(r.get::<_, String>(0)?)))?
        .collect::<Result<_, _>>()?;
    let files = match recording_files(root) {
        Ok(files) => files,
        // The default folder is only made with the first recording.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !custom_folder && referenced.is_empty() => Vec::new(),
        Err(e) => {
            return Err(format!(
                "The recordings folder {} can't be opened ({e}). Connect its drive, or turn off Include recordings to back up without them.",
                root.display()
            )
            .into())
        }
    };
    let packed: std::collections::HashSet<&Path> = files.iter().map(|f| f.1.as_path()).collect();
    let missing = referenced
        .iter()
        .filter(|path| !packed.contains(path.as_path()))
        .count() as u64;
    Ok((files, missing))
}

/// Files to pack from outside `root` (an earlier recordings folder). The
/// snapshot's paths are changed to where the backup holds them, inside
/// `root`, so a restore finds them like the rest.
fn pack_from_elsewhere(snap: &Path, root: &Path) -> AppResult<FilesToPack> {
    let conn = Connection::open(snap)?;
    let outside = crate::library::recordings_elsewhere::recordings_outside(&conn, root)?;
    if outside.is_empty() {
        return Ok(Vec::new());
    }
    // Stands in for `root` meanwhile: an earlier folder may contain it.
    let stand_in = Path::new("/taurscribe-recordings");
    merge_db::rehome_all(&conn, &root.to_string_lossy(), stand_in)?;
    let mut folders: Vec<&Path> = outside.iter().filter_map(|file| file.parent()).collect();
    // The deepest first: a folder's path also starts with its parent's.
    folders.sort_by_key(|dir| (std::cmp::Reverse(dir.components().count()), dir.to_path_buf()));
    folders.dedup();
    let mut files = Vec::new();
    for (i, dir) in folders.into_iter().enumerate() {
        let name = format!("earlier-folder-{}", i + 1);
        merge_db::rehome_all(&conn, &dir.to_string_lossy(), &stand_in.join(&name))?;
        for file in outside.iter().filter(|file| file.parent() == Some(dir)) {
            let Some(file_name) = file.file_name() else { continue };
            let size = std::fs::metadata(file).map(|m| m.len()).unwrap_or(0);
            files.push((format!("{name}/{}", file_name.to_string_lossy()), file.clone(), size));
        }
    }
    merge_db::rehome_all(&conn, &stand_in.to_string_lossy(), root)?;
    Ok(files)
}

/// What a backup made now would hold.
pub fn estimate() -> AppResult<Estimate> {
    let conn = crate::meetings::commands::meetings::open_connection()?;
    // Only a size to show; making the backup reports a folder it can't read.
    let root = recordings_dir()?;
    let mut files = recording_files(&root).unwrap_or_default();
    for file in crate::library::recordings_elsewhere::recordings_outside(&conn, &root)? {
        let size = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
        files.push((String::new(), file, size));
    }
    let db = db_path()?;
    let data_bytes = ["", "-wal"]
        .iter()
        .filter_map(|s| std::fs::metadata(format!("{}{s}", db.display())).ok())
        .map(|m| m.len())
        .sum();
    Ok(Estimate {
        meetings: count(&conn, "meetings")?,
        dictations: count(&conn, "transcriptions")?,
        speakers: count(&conn, "speaker_vault")?,
        audio_files: files.len() as u64,
        audio_bytes: files.iter().map(|f| f.2).sum(),
        data_bytes,
    })
}

/// A consistent copy of the database at `dst`, ready to travel.
pub(super) fn snapshot(dst: &Path, include_voices: bool) -> AppResult<Manifest> {
    let conn = crate::meetings::commands::meetings::open_connection()?;
    conn.execute("VACUUM INTO ?1", [dst.to_string_lossy()])?;
    drop(conn);
    let snap = Connection::open(dst)?;
    let me = crate::library::meeting_sync::this_device();
    crate::library::meeting_sync::prepare_snapshot(&snap)?;
    if !include_voices {
        for table in VOICE_TABLES {
            if table_exists(&snap, table)? {
                snap.execute(&format!("DELETE FROM {table}"), [])?;
            }
        }
    }
    let range: (Option<String>, Option<String>) = snap
        .query_row(
            "SELECT min(c), max(c) FROM (SELECT created_at c FROM meetings UNION ALL SELECT created_at FROM transcriptions)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap_or((None, None));
    let manifest = Manifest {
        format: FORMAT,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        created_at: chrono::Utc::now().to_rfc3339(),
        device_name: snap
            .query_row("SELECT name FROM sync_devices WHERE id=?1", [&me.id], |r| r.get(0))
            .unwrap_or(me.name.clone()),
        device_id: me.id,
        platform: me.platform,
        recordings_dir: recordings_dir()?.to_string_lossy().into_owned(),
        includes_voices: include_voices,
        meetings: count(&snap, "meetings")?,
        dictations: count(&snap, "transcriptions")?,
        speakers: count(&snap, "speaker_vault")?,
        oldest: range.0,
        newest: range.1,
        ..Default::default()
    };
    snap.execute_batch("VACUUM")?;
    Ok(manifest)
}

static RUNNING: AtomicBool = AtomicBool::new(false);

/// Held while a backup is made. One at a time: they read the same library and
/// could be aimed at the same file.
pub(super) struct Claim(());

impl Claim {
    pub(super) fn take() -> AppResult<Self> {
        if RUNNING.swap(true, Ordering::AcqRel) {
            return Err("A backup is already being made. Wait for it to finish, then try again.".into());
        }
        Ok(Self(()))
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::Release);
    }
}

/// Removes what a backup to `path` that was cut off by a quit left beside it.
fn remove_leftover_partials(path: &Path) {
    let (Some(dir), Some(stem)) = (path.parent(), path.file_stem().and_then(|s| s.to_str())) else {
        return;
    };
    let suffix = format!(".{EXTENSION}.partial");
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let leftover = name
            .to_str()
            .and_then(|n| n.strip_prefix(stem)?.strip_suffix(&suffix))
            .is_some_and(|tag| {
                tag.strip_prefix('.')
                    .is_some_and(|tag| tag.len() == 8 && tag.chars().all(|c| c.is_ascii_hexdigit()))
            });
        if leftover {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Packages a prepared database snapshot, optional settings file, and recording
/// files into `path`, writing via a `.partial` sibling of its own so failures
/// never leave a half-written backup under the target name.
pub(super) fn create_from_parts(
    path: &Path,
    snap: &Path,
    mut manifest: Manifest,
    settings: Option<&Path>,
    files: &[(String, PathBuf, u64)],
    progress: &dyn Fn(u64, u64),
) -> AppResult<Manifest> {
    let partial = path.with_extension(format!("{:08x}.{EXTENSION}.partial", rand::random::<u32>()));
    let result = (|| -> AppResult<Manifest> {
        let db_bytes = std::fs::metadata(snap)?.len();
        let estimated_audio: u64 = files.iter().map(|f| f.2).sum();
        let total = estimated_audio + db_bytes;

        let mut zip = zip::ZipWriter::new(std::fs::File::create(&partial)?);
        let packed = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        let mut done = 0u64;
        zip.start_file(DB_ENTRY, packed.large_file(db_bytes >= u32::MAX as u64))?;
        std::io::copy(&mut std::fs::File::open(snap)?, &mut zip)?;
        done += db_bytes;
        progress(done, total);
        if let Some(settings) = settings {
            zip.start_file(SETTINGS_ENTRY, packed)?;
            std::io::copy(&mut std::fs::File::open(settings)?, &mut zip)?;
        }
        let mut audio_files = 0u64;
        let mut audio_bytes = 0u64;
        for (rel, file, _size) in files {
            // Open before starting the zip entry so a missing or unreadable file
            // never produces a 0-byte audio entry in the archive.
            let mut f = match std::fs::File::open(file) {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    manifest.audio_missing += 1;
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            let meta = f.metadata()?;
            if !meta.is_file() {
                return Err(
                    std::io::Error::other(format!("Recording is not a regular file: {}", file.display())).into(),
                );
            }
            let actual_size = meta.len();
            // Audio is compressed already; storing it is as small and much faster.
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored)
                .large_file(actual_size >= u32::MAX as u64);
            zip.start_file(format!("{RECORDINGS}{rel}"), opts)?;
            let written = std::io::copy(&mut f, &mut zip)?;
            audio_files += 1;
            audio_bytes += written;
            done += written;
            progress(done, total);
        }
        manifest.audio_files = audio_files;
        manifest.audio_bytes = audio_bytes;
        zip.start_file(MANIFEST, packed)?;
        zip.write_all(&serde_json::to_vec_pretty(&manifest)?)?;
        zip.finish()?.sync_all()?;
        std::fs::rename(&partial, path)?;
        Ok(manifest)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    result
}

/// Writes a backup to `path`: written beside it first, so a failure never
/// leaves half a backup under the real name.
pub fn create(
    path: &Path,
    include_audio: bool,
    include_voices: bool,
    progress: &dyn Fn(u64, u64),
) -> AppResult<Manifest> {
    create_claimed(&Claim::take()?, path, include_audio, include_voices, progress)
}

/// [`create`], for a caller that already holds the claim.
pub(super) fn create_claimed(
    _claim: &Claim,
    path: &Path,
    include_audio: bool,
    include_voices: bool,
    progress: &dyn Fn(u64, u64),
) -> AppResult<Manifest> {
    remove_leftover_partials(path);
    let work = scratch_dir("backup")?;
    let result = (|| -> AppResult<Manifest> {
        let snap = work.join("transcript_history.db");
        let mut manifest = snapshot(&snap, include_voices)?;
        let files = if include_audio {
            let (root, custom_folder) =
                crate::library::storage::configured_dir(crate::library::storage::Area::Recordings)?;
            let conn = crate::meetings::commands::meetings::open_connection()?;
            let (mut files, missing) = recordings_to_pack(&conn, &root, custom_folder)?;
            let elsewhere = pack_from_elsewhere(&snap, &root)?;
            let meetings: std::collections::HashSet<PathBuf> = conn
                .prepare("SELECT audio_path FROM meetings WHERE audio_path IS NOT NULL")?
                .query_map([], |r| Ok(PathBuf::from(r.get::<_, String>(0)?)))?
                .collect::<Result<_, _>>()?;
            let found = elsewhere.iter().filter(|f| meetings.contains(&f.1)).count() as u64;
            manifest.audio_missing = missing.saturating_sub(found);
            files.extend(elsewhere);
            files
        } else {
            Vec::new()
        };
        let settings = settings_path().ok().filter(|p| p.is_file());
        manifest.includes_audio = include_audio;
        manifest.includes_settings = settings.is_some();
        create_from_parts(path, &snap, manifest, settings.as_deref(), &files, progress)
    })();
    let _ = std::fs::remove_dir_all(&work);
    result
}

/// The largest manifest.json and settings.json a backup may hold. Both are a
/// few KB; a bigger one is damaged or built to exhaust memory.
pub(super) const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
pub(super) const MAX_SETTINGS_BYTES: u64 = 4 * 1024 * 1024;
/// Deflate can't expand data more than about 1032 times.
const MAX_EXPANSION: u64 = 1100;

/// A reader that fails once more than `left` bytes come out of it, so an
/// archive entry can't unpack into more than it may.
pub(super) struct Capped<R> {
    inner: R,
    left: u64,
}

impl<R: Read> Capped<R> {
    pub(super) fn new(inner: R, limit: u64) -> Self {
        Self { inner, left: limit }
    }
}

impl<R: Read> Read for Capped<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        // One byte past the limit is enough to tell it's too long.
        let want = usize::try_from(self.left.saturating_add(1))
            .unwrap_or(usize::MAX)
            .min(buf.len());
        let n = self.inner.read(&mut buf[..want])?;
        if n as u64 > self.left {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "A file in that backup is larger than it should be.",
            ));
        }
        self.left -= n as u64;
        Ok(n)
    }
}

/// An archive entry, reading no more than its header says it holds, and only
/// when that is something its compressed bytes could hold (a zip bomb says otherwise).
pub(super) fn capped_entry<R: Read>(
    entry: zip::read::ZipFile<'_, R>,
    max: u64,
) -> AppResult<Capped<zip::read::ZipFile<'_, R>>> {
    let declared = entry.size();
    let possible = entry
        .compressed_size()
        .saturating_mul(MAX_EXPANSION)
        .saturating_add(64 * 1024);
    if declared > possible {
        return Err("That backup is damaged: a file in it is larger than it could be.".into());
    }
    Ok(Capped::new(entry, declared.min(max)))
}

/// What's in a backup, without opening the rest of it.
pub fn inspect(path: &Path) -> AppResult<Manifest> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path)?)
        .map_err(|_| AppError::from("That file isn't a Taurscribe backup."))?;
    let mut text = String::new();
    let entry = zip
        .by_name(MANIFEST)
        .map_err(|_| AppError::from("That file isn't a Taurscribe backup."))?;
    Capped::new(entry, MAX_MANIFEST_BYTES)
        .read_to_string(&mut text)
        .map_err(|_| AppError::from("That backup's description is damaged."))?;
    let manifest: Manifest =
        serde_json::from_str(&text).map_err(|_| AppError::from("That backup's description is damaged."))?;
    if manifest.format > FORMAT {
        return Err("This backup was made by a newer version of Taurscribe. Update the app, then restore it.".into());
    }
    if zip.by_name(DB_ENTRY).is_err() {
        return Err("That backup is missing its data.".into());
    }
    Ok(manifest)
}

/// A file's place inside the meetings folder, refusing anything that would
/// land outside it.
pub(super) fn safe_relative(rel: &str) -> Option<PathBuf> {
    let path = Path::new(rel);
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::Normal(p) => out.push(p),
            _ => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

/// Writes `reader` to a unique sibling temp file, fsyncs, and renames into `target`.
pub(super) fn copy_to_file_atomic(reader: &mut dyn Read, target: &Path) -> AppResult<()> {
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let name = target.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let partial = target.with_file_name(format!("{name}.restoring-{:016x}", rand::random::<u64>()));
    let write_result = (|| -> AppResult<()> {
        let mut out = std::fs::File::create(&partial)?;
        std::io::copy(reader, &mut out)?;
        out.sync_all()?;
        drop(out);
        std::fs::rename(&partial, target)?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    write_result
}

/// Copies the backup's recordings into `dest`, skipping a file that is already
/// in the live meetings folder. Nothing is published there yet.
pub(super) fn stage_recordings(
    zip: &mut zip::ZipArchive<std::fs::File>,
    dest: &Path,
    live: &Path,
    progress: &dyn Fn(u64, u64),
) -> AppResult<u64> {
    // Paths that would land outside the folder are dropped before their
    // (untrusted) sizes count toward anything.
    let names: Vec<(usize, PathBuf, u64)> = (0..zip.len())
        .filter_map(|i| {
            let f = zip.by_index(i).ok()?;
            let rel = safe_relative(f.name().ok()?.strip_prefix(RECORDINGS)?)?;
            (!f.is_dir()).then_some((i, rel, f.size()))
        })
        .collect();
    let total = names
        .iter()
        .try_fold(0u64, |sum, n| sum.checked_add(n.2))
        .ok_or("That backup is damaged: its recordings add up to more than any disk holds.")?;
    let mut done = 0u64;
    let mut copied = 0;
    for (i, rel, size) in names {
        done = done.saturating_add(size);
        if live.join(&rel).exists() {
            continue;
        }
        let target = dest.join(&rel);
        copy_to_file_atomic(&mut capped_entry(zip.by_index(i)?, u64::MAX)?, &target)?;
        copied += 1;
        progress(done, total);
    }
    Ok(copied)
}

/// Puts staged recordings into the live meetings folder. A file already there
/// is left alone. Tries an instant same-filesystem rename before copying bytes.
pub(super) fn publish_recordings(staged: &Path, live: &Path) -> AppResult<()> {
    fn walk(dir: &Path, rel: &Path, live: &Path) -> AppResult<()> {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Ok(());
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with('.') {
                continue;
            }
            let path = entry.path();
            let child = rel.join(&name);
            if path.is_dir() {
                walk(&path, &child, live)?;
            } else if path.is_file() {
                let target = live.join(&child);
                if target.exists() {
                    continue;
                }
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                if std::fs::rename(&path, &target).is_err() {
                    let mut src = std::fs::File::open(&path)?;
                    copy_to_file_atomic(&mut src, &target)?;
                }
            }
        }
        Ok(())
    }
    if staged.is_dir() {
        walk(staged, Path::new(""), live)?;
    }
    Ok(())
}
