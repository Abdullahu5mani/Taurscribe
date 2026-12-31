//! The app itself: shared state, settings, windows, tray, updates, logging and memory.

pub mod commands;
pub mod cpu_features;
pub mod error;
pub mod events;
pub(crate) mod lock;
pub mod log_file;
pub mod low_memory;
pub mod memory;
pub(crate) mod overlay;
pub(crate) mod own_file;
pub mod platform_tuning;
pub(crate) mod settings_file;
pub(crate) mod state;
pub(crate) mod test_profile;
#[cfg(test)]
pub(crate) mod test_support;
pub(crate) mod tray;
pub mod types;
pub mod updater;
pub mod utils;
pub(crate) mod watcher;
#[cfg(target_os = "windows")]
pub(crate) mod webview_recovery;
