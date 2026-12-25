//! Settings → About: how much disk Taurscribe uses.
use serde::Serialize;
use std::path::{Path, PathBuf};

/// What Taurscribe takes on disk, for Settings → About.
#[derive(Serialize)]
pub struct StorageBreakdown {
    /// The installed program (the .app bundle, or the program files on Windows).
    pub app_bytes: u64,
    /// Everything in the models folder, downloaded models and leftovers.
    pub models_bytes: u64,
    /// Meeting recordings, snippets and voice samples.
    pub recordings_bytes: u64,
    /// History database, logs, temporary files and settings.
    pub data_bytes: u64,
}

fn is_data_top_file(lower_name: &str) -> bool {
    lower_name.ends_with(".db")
        || lower_name.ends_with(".db-wal")
        || lower_name.ends_with(".db-shm")
        || lower_name.ends_with(".json")
}

fn is_app_top_file(lower_name: &str) -> bool {
    !is_data_top_file(lower_name)
        && [".exe", ".dll", ".pak", ".dat", ".bin"]
            .iter()
            .any(|ext| lower_name.ends_with(ext))
}

pub(crate) fn app_dir_bytes(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                .filter(|e| {
                    let name = e.file_name().to_string_lossy().to_ascii_lowercase();
                    is_app_top_file(&name)
                })
                .map(|e| e.metadata().map(|m| m.len()).unwrap_or(0))
                .sum()
        })
        .unwrap_or(0)
}

/// Linux program files have no extension to go by. An AppImage is one file; a
/// package puts the program in `bin` and its libraries in folders of its own
/// beside that; a plain build folder keeps them next to the program.
pub(crate) fn linux_app_bytes(exe: &Path, appimage: Option<&Path>) -> u64 {
    let file_size = |path: &Path| std::fs::metadata(path).ok().filter(|m| m.is_file()).map(|m| m.len());
    if let Some(size) = appimage.and_then(file_size) {
        return size;
    }
    let Some(dir) = exe.parent() else { return 0 };
    let mut total = file_size(exe).unwrap_or(0);
    // In a `bin` folder the neighbours are other programs'.
    if dir.file_name().is_none_or(|name| name != "bin") {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".so") || name.contains(".so.") {
                total += file_size(&entry.path()).unwrap_or(0);
            }
        }
    }
    let mut counted: Vec<PathBuf> = Vec::new();
    for own in ["lib/Taurscribe", "lib/taurscribe", "share/taurscribe"] {
        let Some(path) = dir.parent().map(|prefix| prefix.join(own)) else {
            break;
        };
        if path.is_dir() && !counted.iter().any(|seen| super::same_place(seen, &path)) {
            total += super::dir_size(&path);
            counted.push(path);
        }
    }
    total
}

/// The program's own files. On Windows the installer puts them in the same
/// folder as the app's data (`%LOCALAPPDATA%\Taurscribe`), so only the
/// top-level program files there count, not its subfolders.
fn app_bytes() -> u64 {
    let Ok(exe) = std::env::current_exe() else { return 0 };
    if cfg!(target_os = "linux") {
        // Only an AppImage of our own: another one's variables can be inherited.
        let mounted = std::env::var_os("APPDIR").is_some_and(|dir| exe.starts_with(dir));
        let appimage = std::env::var_os("APPIMAGE").filter(|_| mounted).map(PathBuf::from);
        return linux_app_bytes(&exe, appimage.as_deref());
    }
    if let Some(bundle) = exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app")) {
        return super::dir_size(bundle);
    }
    let Some(dir) = exe.parent() else { return 0 };
    app_dir_bytes(dir)
}

/// `root`'s size without the folders in `skip` (counted on their own) and,
/// when the program lives in `root` (Windows), without its top-level files.
pub(crate) fn data_size(root: &Path, skip: &[PathBuf], program_dir: Option<&Path>) -> u64 {
    let skip_top_files = program_dir.is_some_and(|dir| super::same_place(dir, root));
    let Ok(entries) = std::fs::read_dir(root) else { return 0 };
    entries
        .filter_map(|e| e.ok())
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => {
                let path = e.path();
                if skip.iter().any(|s| super::same_place(&path, s)) {
                    0
                } else {
                    super::dir_size(&path)
                }
            }
            Ok(t) if t.is_file() && !skip_top_files => e.metadata().map(|m| m.len()).unwrap_or(0),
            Ok(t) if t.is_file() => {
                // Data files the program folder also holds: history database and config JSON.
                let name = e.file_name().to_string_lossy().to_ascii_lowercase();
                if is_data_top_file(&name) {
                    e.metadata().map(|m| m.len()).unwrap_or(0)
                } else {
                    0
                }
            }
            _ => 0,
        })
        .sum()
}

pub(crate) fn breakdown_for(
    root: &Path,
    models: (&Path, bool),
    recordings: (&Path, bool),
    program_dir: Option<&Path>,
    app_bytes: u64,
) -> StorageBreakdown {
    let models_bytes = if super::area_available(models.0, models.1) {
        super::dir_size(models.0)
    } else {
        0
    };
    let recordings_bytes = if super::area_available(recordings.0, recordings.1) {
        super::dir_size(recordings.0)
    } else {
        0
    };
    let skip = [models.0.to_path_buf(), recordings.0.to_path_buf()];
    StorageBreakdown {
        app_bytes,
        models_bytes,
        recordings_bytes,
        data_bytes: data_size(root, &skip, program_dir),
    }
}

#[tauri::command]
pub async fn get_storage_breakdown() -> Result<StorageBreakdown, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let (models, models_custom) = super::configured_dir(super::Area::Models)?;
        let (recordings, recordings_custom) = super::configured_dir(super::Area::Recordings)?;
        let root = crate::library::storage::app_data_root()?;
        let program_dir = std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(Path::to_path_buf));
        Ok(breakdown_for(
            &root,
            (&models, models_custom),
            (&recordings, recordings_custom),
            program_dir.as_deref(),
            app_bytes(),
        ))
    })
    .await
    .map_err(|e| e.to_string())?
}
