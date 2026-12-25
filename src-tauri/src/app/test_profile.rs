//! Disposable profiles for the local harness. Never redirect a release build.
use std::path::PathBuf;

fn validate(profile: &str, enabled: bool) -> Result<String, String> {
    if !enabled
        || profile.is_empty()
        || profile.len() > 64
        || !profile
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(
            "TAURSCRIBE_TEST_PROFILE requires a debug test build and 1–64 lowercase letters, digits or hyphens".into(),
        );
    }
    Ok(format!("taurscribe.harness.{profile}"))
}

pub fn identifier() -> Result<Option<String>, String> {
    std::env::var("TAURSCRIBE_TEST_PROFILE")
        .ok()
        .map(|p| validate(&p, crate::access::control_server::is_test_mode()))
        .transpose()
}

pub fn settings_dir() -> Result<PathBuf, String> {
    if cfg!(test) {
        // Unit tests read and write their own settings, not the user's.
        return Ok(data_dir()?.join("settings"));
    }
    Ok(dirs::data_dir()
        .ok_or("Could not find settings directory")?
        .join(identifier()?.as_deref().unwrap_or("taurscribe")))
}

pub fn data_dir() -> Result<PathBuf, String> {
    if cfg!(test) {
        // Unit tests never touch the user's real app data (meetings, the kept
        // continuation recording, settings): each test run gets its own folder.
        static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        return Ok(DIR
            .get_or_init(|| std::env::temp_dir().join(format!("taurscribe-unit-tests-{}", std::process::id())))
            .clone());
    }
    Ok(dirs::data_local_dir()
        .ok_or("Could not find AppData directory")?
        .join(identifier()?.as_deref().unwrap_or("Taurscribe")))
}

/// Serializes unit tests that touch the process-wide `data_dir()` database.
#[cfg(test)]
pub fn app_db_lock() -> &'static std::sync::Mutex<()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    &LOCK
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disposable_names_cannot_escape_or_target_normal_data() {
        assert_eq!(validate("run-123", true).unwrap(), "taurscribe.harness.run-123");
        for name in ["", "../taurscribe", "/tmp/example", "normal/profile", "Taurscribe", "."] {
            assert!(validate(name, true).is_err(), "{name}");
        }
        assert!(validate(&"a".repeat(65), true).is_err());
        assert!(validate("valid", false).is_err());
    }
}
