//! The Tauri commands, one module per area. Refer to them by module path
//! (`commands::meetings::list_meetings`), as `lib.rs` registers them.
//!
//! Threading rules for commands:
//! - An `async` command never blocks: no `std::thread::sleep`, blocking file or
//!   database work, or inference on the async thread. Wait with
//!   `tokio::time::sleep`.
//! - Disk, database and other CPU work runs in `tauri::async_runtime::spawn_blocking`;
//!   model inference runs in `crate::memory::spawn_inference_worker`.
//! - Long-lived workers (capture, writers, watchers) run on their own
//!   `std::thread`s and are stopped through a flag or a channel.
pub mod align;
pub mod benchmark;
pub mod devices;
pub mod diagnostics;
pub mod file_transcription;
pub mod history;
pub mod llm;
pub mod meeting_actions;
pub mod meeting_import;
pub mod meeting_transcript_import;
pub mod meeting_trim;
pub mod meeting_video;
pub mod misc;
pub mod model_registry;
pub mod models;
pub mod my_voice;
pub mod permissions;
pub mod recording;
pub mod reset;
pub mod settings;
pub mod speech_benchmark;
pub mod window;

pub mod downloader;
pub mod meetings;
pub mod voice_bank;

#[cfg(test)]
mod ipc_payloads;
pub mod library;
#[cfg(test)]
mod upgrade_tests;
