//! What is kept on disk: the database, history, sync, backup, storage folders and recovery.

pub mod backup;
pub mod commands;
pub(crate) mod db;
pub mod meeting_sync;
pub mod recording_recovery;
pub(crate) mod recordings_elsewhere;
pub mod storage;
pub mod sync_setup;
