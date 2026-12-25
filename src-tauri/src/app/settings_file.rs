//! settings.json for the whole process, not only the MCP server.
use serde_json::Value;

/// Tauri's store keeps settings.json in the app data dir (data dir / identifier).
pub fn settings_path() -> Option<std::path::PathBuf> {
    Some(crate::app::test_profile::settings_dir().ok()?.join("settings.json"))
}

/// Removes a UTF-8 byte-order mark from settings.json, which Notepad and
/// PowerShell 5 write. The store plugin can't parse a file that starts with
/// one: the app then starts on default settings and saves `{}` over the file.
/// Runs at startup, before the frontend loads the store.
pub fn strip_settings_bom() {
    if let Some(path) = settings_path() {
        match strip_bom(&path) {
            Ok(true) => log::info!("[SETTINGS] Removed a byte-order mark from {}", path.display()),
            Ok(false) => {}
            Err(e) => log::warn!(
                "[SETTINGS] Could not check {} for a byte-order mark: {e}",
                path.display()
            ),
        }
    }
}

/// Keeps the user's settings through a damaged settings.json (a crash or a full
/// disk while it was being written). The store plugin ignores a file it can't
/// read, starts empty and saves over it, so every setting was lost. Runs at
/// startup, before the frontend loads the store.
pub fn protect_settings() {
    let Some(path) = settings_path() else { return };
    match protect_settings_at(&path) {
        Ok(None) => {}
        Ok(Some(aside)) => log::error!(
            "[SETTINGS] settings.json was damaged; kept as {} and went back to the last good copy",
            aside.display()
        ),
        Err(e) => log::warn!("[SETTINGS] Could not check {}: {e}", path.display()),
    }
}

/// Copies readable settings beside the file. Unreadable ones are set aside, and
/// the last good copy takes their place; returns where they went.
fn protect_settings_at(path: &std::path::Path) -> std::io::Result<Option<std::path::PathBuf>> {
    let read = |path: &std::path::Path| match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    };
    let entries = |bytes: &[u8]| {
        serde_json::from_slice::<serde_json::Map<String, Value>>(bytes)
            .ok()
            .map(|settings| settings.len())
    };
    let good_path = path.with_file_name("settings.last-good.json");
    let Some(now) = read(path)? else { return Ok(None) };
    let good = read(&good_path)?.filter(|bytes| entries(bytes).is_some());
    match entries(&now) {
        // Nothing in it: not worth replacing a copy that has something.
        Some(0) if good.is_some() => Ok(None),
        Some(_) => {
            if good.as_ref() != Some(&now) {
                crate::library::storage::write_atomic(&good_path, &now)?;
            }
            Ok(None)
        }
        None => {
            let aside = path.with_file_name(format!(
                "settings.damaged-{}.json",
                chrono::Local::now().format("%Y-%m-%d-%H%M%S")
            ));
            std::fs::rename(path, &aside)?;
            if let Some(good) = good {
                crate::library::storage::write_atomic(path, &good)?;
            }
            Ok(Some(aside))
        }
    }
}

pub(crate) fn strip_bom(path: &std::path::Path) -> std::io::Result<bool> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    let Some(rest) = bytes.strip_prefix(b"\xEF\xBB\xBF") else {
        return Ok(false);
    };
    crate::library::storage::write_atomic(path, rest)?;
    Ok(true)
}

/// settings.json as JSON. It may start with a byte-order mark: this process (the
/// MCP server) never runs `strip_settings_bom`, and the app reads some settings
/// before it does.
pub fn parse_settings(text: &str) -> Option<Value> {
    serde_json::from_str::<Value>(text.strip_prefix('\u{feff}').unwrap_or(text)).ok()
}

/// The frontend's settings.json, read now. Every backend reader goes through
/// here so a byte-order mark (Notepad adds one on save) is stripped everywhere.
pub fn read_settings() -> Option<Value> {
    parse_settings(&std::fs::read_to_string(settings_path()?).ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn damaged_settings_come_back_from_the_last_good_copy() {
        let dir = std::env::temp_dir().join(format!("taurscribe-settings-{:016x}", rand::random::<u64>()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let good = br#"{"hotkey":"fn","dictionary":[{"from":"taur scribe","to":"Taurscribe"}]}"#;
        // No file yet, on a first start.
        assert_eq!(protect_settings_at(&path).unwrap(), None);
        std::fs::write(&path, good).unwrap();
        assert_eq!(protect_settings_at(&path).unwrap(), None);
        // Cut off while it was being written, or filled with zeros.
        for damaged in [&good[..30], &[0u8; 40][..], b""] {
            std::fs::write(&path, damaged).unwrap();
            let aside = protect_settings_at(&path).unwrap().unwrap();
            assert_eq!(std::fs::read(&aside).unwrap(), damaged);
            assert_eq!(std::fs::read(&path).unwrap(), good);
            std::fs::remove_file(aside).unwrap();
        }
        // An emptied file never replaces the copy.
        std::fs::write(&path, b"{}").unwrap();
        assert_eq!(protect_settings_at(&path).unwrap(), None);
        assert_eq!(std::fs::read(dir.join("settings.last-good.json")).unwrap(), good);
        // Damaged with no copy: set aside, and the app starts fresh.
        std::fs::remove_file(dir.join("settings.last-good.json")).unwrap();
        std::fs::write(&path, &good[..30]).unwrap();
        assert!(protect_settings_at(&path).unwrap().unwrap().is_file());
        assert!(!path.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
