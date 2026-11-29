//! settings.json for the whole process, not only the MCP server.
use serde_json::Value;


/// Tauri's store keeps settings.json in the app data dir (data dir / identifier).
pub fn settings_path() -> Option<std::path::PathBuf> {
    Some(crate::test_profile::settings_dir().ok()?.join("settings.json"))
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

pub(crate) fn strip_bom(path: &std::path::Path) -> std::io::Result<bool> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    let Some(rest) = bytes.strip_prefix(b"\xEF\xBB\xBF") else {
        return Ok(false);
    };
    crate::storage::write_atomic(path, rest)?;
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
