//! Speech models: the engines, their downloads, the GPU and voice activity detection.

pub(crate) mod asr_priority;
pub(crate) mod card_recovery;
pub mod commands;
/// Granite Speech 5 and Cohere Transcribe 2 (GGUF, transcribe.cpp).
pub mod gguf_asr;
pub mod gpu;
pub mod gpu_ready;
pub(crate) mod lanes;
pub mod librispeech_wer;
pub mod live_chunks;
pub(crate) mod llama_devices;
pub mod load_trace;
pub(crate) mod ort_session;
pub mod tick;
pub mod vad;
pub mod whisper;
