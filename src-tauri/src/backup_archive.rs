//! Archive I/O for backups: estimating size, snapshotting SQLite, creating
//! and inspecting `.taurscribe` zip archives, and staging/publishing recordings.
use super::{
    count, db_path, recordings_dir, scratch_dir, settings_path, table_exists, Estimate, Manifest, DB_ENTRY,
    EXTENSION, FORMAT, MANIFEST, RECORDINGS, SETTINGS_ENTRY, VOICE_TABLES,
};
use crate::error::{AppError, AppResult};
use rusqlite::Connection;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

/// Every file in the meetings folder worth keeping, with its path inside it
/// (`/`-separated). Unfinished recordings waiting to be continued are left out.
fn recording_files(root: &Path) -> Vec<(String, PathBuf, u64)> {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<(String, PathBuf, u64)>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || (rel.is_empty() && name == "continuation") {
                continue;
            }
            let path = entry.path();
            let child = if rel.is_empty() { name } else { format!("{rel}/{name}") };
            match entry.file_type() {
                Ok(t) if t.is_dir() => walk(&path, &child, out),
                Ok(t) if t.is_file() => {
                    let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                    out.push((child, path, size));
                }
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(root, "", &mut out);
    out.sort();
    out
}

/// What a backup made now would hold.
pub fn estimate() -> AppResult<Estimate> {
    let conn = crate::commands::meetings::open_connection()?;
    let files = recording_files(&recordings_dir()?);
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
    let conn = crate::commands::meetings::open_connection()?;
    conn.execute("VACUUM INTO ?1", [dst.to_string_lossy()])?;
    drop(conn);
    let snap = Connection::open(dst)?;
    let me = crate::meeting_sync::this_device();
    crate::meeting_sync::prepare_snapshot(&snap)?;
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

/// Packages a prepared database snapshot, optional settings file, and recording
/// files into `path`, writing via a `.partial` sibling so failures never leave
/// a half-written backup under the target name.
pub(super) fn create_from_parts(
    path: &Path,
    snap: &Path,
    mut manifest: Manifest,
    settings: Option<&Path>,
    files: &[(String, PathBuf, u64)],
    progress: &dyn Fn(u64, u64),
) -> AppResult<Manifest> {
    let partial = path.with_extension(format!("{EXTENSION}.partial"));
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
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            let meta = f.metadata()?;
            if !meta.is_file() {
                return Err(std::io::Error::other(format!("Recording is not a regular file: {}", file.display())).into());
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
    let work = scratch_dir("backup")?;
    let result = (|| -> AppResult<Manifest> {
        let snap = work.join("transcript_history.db");
        let mut manifest = snapshot(&snap, include_voices)?;
        let files = if include_audio {
            recording_files(&recordings_dir()?)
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

/// What's in a backup, without opening the rest of it.
pub fn inspect(path: &Path) -> AppResult<Manifest> {
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path)?)
        .map_err(|_| AppError::from("That file isn't a Taurscribe backup."))?;
    let mut text = String::new();
    zip.by_name(MANIFEST)
        .map_err(|_| AppError::from("That file isn't a Taurscribe backup."))?
        .read_to_string(&mut text)?;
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
    let names: Vec<(usize, String, u64)> = (0..zip.len())
        .filter_map(|i| {
            let f = zip.by_index(i).ok()?;
            let rel = f.name().ok()?.strip_prefix(RECORDINGS)?.to_string();
            (!f.is_dir()).then_some((i, rel, f.size()))
        })
        .collect();
    let total: u64 = names.iter().map(|n| n.2).sum();
    let mut done = 0;
    let mut copied = 0;
    for (i, rel, size) in names {
        done += size;
        let Some(rel) = safe_relative(&rel) else { continue };
        if live.join(&rel).exists() {
            continue;
        }
        let target = dest.join(&rel);
        copy_to_file_atomic(&mut zip.by_index(i)?, &target)?;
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
