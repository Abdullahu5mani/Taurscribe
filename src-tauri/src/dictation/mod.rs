//! Dictation: capturing speech, cleaning up the text and pasting it into the focused app.

pub mod commands;
pub mod context;
pub(crate) mod dictation_speech;
pub(crate) mod hotkeys;
pub mod llm;
pub(crate) mod spoken_amounts;
pub mod text_injection;
