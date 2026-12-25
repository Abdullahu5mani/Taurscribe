//! Meetings: noticing a call, recording it live, telling speakers apart, notes and imports.

pub mod action_extraction;
pub mod call_alert;
pub mod commands;
pub mod diar_refine;
pub mod diarization;
pub mod known_names;
pub mod meeting_audio;
pub mod meeting_continuation;
pub mod meeting_detector;
pub mod meeting_dictation;
pub mod meeting_ignore;
pub mod meeting_job;
pub mod meeting_live;
pub mod meeting_load;
pub mod meeting_summary;
pub mod meeting_transcript;
pub mod meeting_wait;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub mod nemotron_diar_mlx;
pub mod neural_diarizer;
pub mod overlap_separation;
pub mod recording_import;
pub mod speaker_embedding;
pub mod transcript_import;
pub mod voice_separation;
