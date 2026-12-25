//! Operations both speech managers already had, under one trait.
//! Whisper's prompt tail and GGUF's sentence case stay in each impl.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use crate::meetings::meeting_transcript::TimedTranscript;

pub trait SpeechEngine {
    fn initialize(&mut self, model_id: Option<&str>, force_cpu: bool) -> Result<String, String>;
    fn unload(&mut self);
    fn device_key(&self) -> &str;
    fn clear_context(&mut self);
    fn keep_ready(&mut self, seconds: f32, cancel: &Arc<AtomicBool>) -> Result<(), String>;
    fn transcribe(
        &mut self,
        pcm: &[f32],
        rate: u32,
        prompt: Option<&str>,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> Result<String, String>;
    /// `prompt` is Whisper's initial prompt. GGUF models ignore it.
    fn transcribe_timed(
        &mut self,
        pcm: &[f32],
        prompt: Option<&str>,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> Result<TimedTranscript, String>;
}
