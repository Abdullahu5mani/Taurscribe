//! Whether the app's own file was replaced since it started.
//!
//! macOS gives a microphone only silence to a running app whose files on disk
//! are no longer the ones it started from (an update installed over it, or a
//! new copy dragged into Applications). Only reopening the app helps.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static STARTED_FROM: OnceLock<Option<(PathBuf, u64)>> = OnceLock::new();

#[cfg(unix)]
fn file_id(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt as _;
    std::fs::metadata(path).ok().map(|m| m.ino())
}

#[cfg(not(unix))]
fn file_id(_path: &Path) -> Option<u64> {
    None
}

/// Notes which file this process runs from. Call once at startup.
pub fn remember() {
    STARTED_FROM.get_or_init(|| {
        let path = std::env::current_exe().ok()?;
        let id = file_id(&path)?;
        Some((path, id))
    });
}

fn changed(path: &Path, started_as: u64) -> bool {
    file_id(path) != Some(started_as)
}

/// True once the file is another one, or gone.
pub fn replaced() -> bool {
    match STARTED_FROM.get() {
        Some(Some((path, id))) => changed(path, *id),
        _ => false,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_swapped_or_deleted_app_file_is_noticed() {
        let dir = std::env::temp_dir().join(format!("taurscribe-own-file-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let app = dir.join("taurscribe");
        std::fs::write(&app, "old").unwrap();
        let started_as = file_id(&app).unwrap();
        assert!(!changed(&app, started_as));

        let new = dir.join("new");
        std::fs::write(&new, "new").unwrap();
        std::fs::rename(&new, &app).unwrap();
        assert!(changed(&app, started_as), "swapped");
        std::fs::remove_file(&app).unwrap();
        assert!(changed(&app, started_as), "deleted");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
