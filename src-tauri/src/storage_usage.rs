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

/// The program's own files. On Windows the installer puts them in the same
/// folder as the app's data (`%LOCALAPPDATA%\Taurscribe`), so only the
/// top-level program files there count, not its subfolders.
fn app_bytes() -> u64 {
    let Ok(exe) = std::env::current_exe() else { return 0 };
    if let Some(bundle) = exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app")) {
        return super::dir_size(bundle);
    }
    let Some(dir) = exe.parent() else { return 0 };
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                .filter(|e| {
                    let name = e.file_name().to_string_lossy().to_ascii_lowercase();
                    [".exe", ".dll", ".pak", ".dat", ".bin", ".json"]
                        .iter()
                        .any(|ext| name.ends_with(ext))
                        && !name.ends_with("settings.json")
                })
                .map(|e| e.metadata().map(|m| m.len()).unwrap_or(0))
                .sum()
        })
        .unwrap_or(0)
}

/// `root`'s size without the folders in `skip` (counted on their own) and,
/// when the program lives in `root` (Windows), without its top-level files.
pub(crate) fn data_size(root: &Path, skip: &[PathBuf], program_dir: Option<&Path>) -> u64 {
    let same = |a: &Path, b: &Path| {
        a == b || a.canonicalize().ok().zip(b.canonicalize().ok()).is_some_and(|(x, y)| x == y)
    };
    let skip_top_files = program_dir.is_some_and(|dir| same(dir, root));
    let Ok(entries) = std::fs::read_dir(root) else { return 0 };
    entries
        .filter_map(|e| e.ok())
        .map(|e| match e.file_type() {
            Ok(t) if t.is_dir() => {
                let path = e.path();
                if skip.iter().any(|s| same(&path, s)) {
                    0
                } else {
                    super::dir_size(&path)
                }
            }
            Ok(t) if t.is_file() && !skip_top_files => e.metadata().map(|m| m.len()).unwrap_or(0),
            Ok(t) if t.is_file() => {
                // Data files the program folder also holds: the history database.
                let name = e.file_name().to_string_lossy().to_ascii_lowercase();
                if name.ends_with(".db") || name.ends_with(".db-wal") || name.ends_with(".json") {
                    e.metadata().map(|m| m.len()).unwrap_or(0)
                } else {
                    0
                }
            }
            _ => 0,
        })
        .sum()
}

#[tauri::command]
pub async fn get_storage_breakdown() -> Result<StorageBreakdown, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let models = super::resolve_dir(super::Area::Models)?;
        let recordings = super::resolve_dir(super::Area::Recordings)?;
        let root = crate::storage::app_data_root()?;
        let program_dir = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf));
        Ok(StorageBreakdown {
            app_bytes: app_bytes(),
            models_bytes: super::dir_size(&models),
            recordings_bytes: super::dir_size(&recordings),
            data_bytes: data_size(&root, &[models, recordings], program_dir.as_deref()),
        })
    })
    .await
    .map_err(|e| e.to_string())?
}
