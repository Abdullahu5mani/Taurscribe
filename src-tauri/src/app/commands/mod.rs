//! The Tauri commands for this area, registered in `lib.rs`.
//!
//! Threading rules for commands:
//! - An `async` command never blocks: no `std::thread::sleep`, blocking file or
//!   database work, or inference on the async thread. Wait with
//!   `tokio::time::sleep`.
//! - Disk, database and other CPU work runs in `tauri::async_runtime::spawn_blocking`;
//!   model inference runs in `crate::app::memory::spawn_inference_worker`.
//! - Long-lived workers (capture, writers, watchers) run on their own
//!   `std::thread`s and are stopped through a flag or a channel.
pub mod diagnostics;
#[cfg(test)]
pub(crate) mod ipc_payloads;
pub mod misc;
pub mod permissions;
pub mod settings;
#[cfg(test)]
pub(crate) mod upgrade_tests;
pub mod window;
