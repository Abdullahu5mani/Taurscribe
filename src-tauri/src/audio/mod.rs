//! Sound in and out: the microphone, call audio, echo removal, decoding and the app's own cues.

pub mod audio_decode;
pub mod audio_dual_channel;
pub mod audio_preprocess;
pub mod commands;
pub(crate) mod denoise;
pub mod echo_cancel;
pub(crate) mod echo_presence;
pub(crate) mod mic_rescue;
/// The microphone stream, capture loss and WAV limits.
pub(crate) mod mic_stream;
pub(crate) mod mic_transport;
pub mod system_audio;
pub mod ui_sounds;
