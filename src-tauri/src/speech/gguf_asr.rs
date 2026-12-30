//! GGUF speech models through transcribe.cpp (ggml): Granite Speech 5 and
//! Cohere Transcribe 2, the same files on every platform.
//!
//! transcribe.cpp picks the best compiled-in device (Metal on Apple Silicon,
//! CUDA / Vulkan / ROCm where built in) and falls back to its CPU path.

use crate::app::utils::strip_whitelisted_sound_captions;
use crate::speech::whisper::speech_engine::SpeechEngine;

mod decode;

pub use decode::GgufAsr;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// A downloadable model of a GGUF family. `id` is also its folder under the
/// models directory, which holds exactly one `.gguf` file.
pub struct GgufModelSpec {
    pub id: &'static str,
    pub display_name: &'static str,
    pub size_mb: f32,
}

/// The Apache-2.0 build first; the non-commercial build stays for those who
/// downloaded it before.
pub const GRANITE_MODELS: &[GgufModelSpec] = &[
    GgufModelSpec {
        id: "granite-speech-5",
        display_name: "Granite Speech 5 (470M)",
        size_mb: 948.0,
    },
    GgufModelSpec {
        id: "granite-speech-5-nc",
        display_name: "Granite Speech 5 (470M, non-commercial)",
        size_mb: 949.0,
    },
];

/// Cohere Transcribe 2, Q8_0. Nano first: the default, and a third of the
/// 2B's time for about the same English accuracy.
pub const COHERE_MODELS: &[GgufModelSpec] = &[
    GgufModelSpec {
        id: "cohere-transcribe-2.0-nano",
        display_name: "Cohere Transcribe 2 Nano",
        size_mb: 528.0,
    },
    GgufModelSpec {
        id: "cohere-transcribe-2.0",
        display_name: "Cohere Transcribe 2",
        size_mb: 2_352.0,
    },
];

#[derive(Debug, Clone, Serialize)]
pub struct GgufStatus {
    pub loaded: bool,
    pub model_id: Option<String>,
    pub backend: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct GgufModelInfo {
    pub id: String,
    pub display_name: String,
    pub size_mb: f32,
}

/// Loads and runs one model of a GGUF family (Granite or Cohere).
pub struct GgufAsrManager {
    family: &'static str,
    models: &'static [GgufModelSpec],
    /// Granite emits lowercase, unpunctuated text; give it sentence casing.
    sentence_case: bool,
    engine: Option<GgufAsr>,
    model_id: Option<String>,
    /// `gpu::Target` key the loaded model was loaded for.
    device_key: String,
    /// The one device this manager loads on (lanes.rs); None follows the setting.
    pinned: Option<String>,
    /// Dictation's own manager: it may use the stand-in and the overlay's memory notice.
    dictation: bool,
    /// `STAND_IN` runs although `model_id` was asked for.
    standing_in: bool,
    /// Size of the loaded weights file; 0 with nothing loaded.
    loaded_bytes: u64,
    /// The last load was asked to use the processor.
    force_cpu: bool,
    /// The last load wanted the graphics card, was refused, and runs on the CPU.
    gpu_refused: bool,
    /// The model was loaded again after a run failed, and no run has worked since.
    reloaded_after_error: bool,
    /// Copy of `get_status()` kept up to date by `initialize` / `unload`, so the
    /// UI can read it without waiting on this manager's lock (held for a whole
    /// transcription).
    snapshot: Arc<std::sync::Mutex<GgufStatus>>,
}

/// Runs in place of a bigger model while memory is low (Settings → Models).
const STAND_IN: &GgufModelSpec = &COHERE_MODELS[0];
/// Extra room before going back to the chosen model, so it doesn't flip back and forth.
const RETURN_ROOM: u64 = 512 * 1024 * 1024;

pub type GraniteManager = GgufAsrManager;
pub type CohereManager = GgufAsrManager;

impl GgufAsrManager {
    pub fn granite() -> Self {
        Self::new("Granite", GRANITE_MODELS, true)
    }

    /// Cohere writes cased, punctuated text itself.
    pub fn cohere() -> Self {
        Self::new("Cohere", COHERE_MODELS, false)
    }

    fn new(family: &'static str, models: &'static [GgufModelSpec], sentence_case: bool) -> Self {
        Self {
            family,
            models,
            sentence_case,
            engine: None,
            model_id: None,
            device_key: String::new(),
            pinned: None,
            dictation: false,
            standing_in: false,
            loaded_bytes: 0,
            force_cpu: false,
            gpu_refused: false,
            reloaded_after_error: false,
            snapshot: Arc::new(std::sync::Mutex::new(GgufStatus {
                loaded: false,
                model_id: None,
                backend: "none".to_string(),
            })),
        }
    }

    /// Shared, always-current status; readable while the manager is locked.
    pub fn status_handle(&self) -> Arc<std::sync::Mutex<GgufStatus>> {
        self.snapshot.clone()
    }

    fn publish_status(&self) {
        let status = self.get_status();
        *self.snapshot.lock().unwrap_or_else(|e| e.into_inner()) = status;
    }

    pub fn get_status(&self) -> GgufStatus {
        GgufStatus {
            loaded: self.engine.is_some(),
            model_id: self.model_id.clone(),
            backend: self
                .engine
                .as_ref()
                .map(|e| e.backend().to_string())
                .unwrap_or_else(|| "none".to_string()),
        }
    }

    pub fn unload(&mut self) {
        SpeechEngine::unload(self)
    }

    fn release_model(&mut self) {
        crate::app::memory::with_platform_pool(|| {
            if self.engine.take().is_some() {
                log::info!("[{}] Unloaded", self.family.to_uppercase());
            }
            self.model_id = None;
            self.gpu_refused = false;
            self.standing_in = false;
            self.loaded_bytes = 0;
            if self.dictation {
                crate::app::low_memory::show_notice(None);
            }
            self.publish_status();
            crate::app::memory::trim_process_memory();
        })
    }

    /// The `gpu::Target` key the loaded model was loaded for.
    pub fn device_key(&self) -> &str {
        SpeechEngine::device_key(self)
    }

    /// The loaded model runs on the CPU because the graphics card refused it.
    pub fn gpu_refused(&self) -> bool {
        self.gpu_refused
    }

    /// Marks this as the manager dictation uses.
    pub(crate) fn for_dictation(mut self) -> Self {
        self.dictation = true;
        self
    }

    /// What loading `bytes` on `target` is short of once the loaded model is gone.
    fn shortage(&self, bytes: u64, target: &crate::speech::gpu::Target) -> Option<crate::app::low_memory::Shortage> {
        let card = target
            .card_memory()
            .map(|(free, total)| (free.saturating_add(self.loaded_bytes), total));
        // In the computer's RAM, the loaded model's share comes free too.
        let freed = if target.has_own_memory() { 0 } else { self.loaded_bytes };
        crate::app::low_memory::shortage_for(bytes.saturating_sub(freed), card)
    }

    /// The model that runs while memory is too low for `chosen`, if it is downloaded.
    fn stand_in_for(models_dir: &Path, chosen: &GgufModelSpec) -> Option<(&'static GgufModelSpec, PathBuf)> {
        if chosen.size_mb <= STAND_IN.size_mb {
            return None;
        }
        Some((STAND_IN, gguf_in(&models_dir.join(STAND_IN.id))?))
    }

    /// The smaller model runs, and the chosen one fits again.
    pub(crate) fn can_return_to_chosen(&self) -> bool {
        if !self.standing_in {
            return false;
        }
        let Ok((_, path)) = self.resolve_model(self.model_id.as_deref()) else {
            return false;
        };
        let bytes = std::fs::metadata(path).map_or(0, |m| m.len());
        self.shortage(bytes + RETURN_ROOM, &self.target(self.force_cpu))
            .is_none()
    }

    /// Loads the chosen model in place of the smaller one.
    pub(crate) fn return_to_chosen(&mut self) -> Result<String, String> {
        let (model, force_cpu) = (self.model_id.clone(), self.force_cpu);
        self.load_family(model.as_deref(), force_cpu)
    }

    /// Always load on `device`, whatever dictation's device is.
    pub(crate) fn pin_to(&mut self, device: &str) {
        self.pinned = Some(device.to_string());
    }

    /// Where the next load goes.
    pub(crate) fn target(&self, force_cpu: bool) -> crate::speech::gpu::Target {
        crate::speech::gpu::Target::resolve_for(force_cpu, self.pinned.as_deref())
    }

    /// Stateless per-chunk engine: nothing to reset between recordings.
    pub fn clear_context(&mut self) {
        SpeechEngine::clear_context(self)
    }

    /// Models of this family that are downloaded.
    pub fn list_available_models(&self) -> Result<Vec<GgufModelInfo>, String> {
        list_available(self.models)
    }

    /// Load `model_id`, or the first downloaded model of the family.
    /// transcribe.cpp chooses the device; `force_cpu` pins it to the CPU.
    pub fn initialize(&mut self, model_id: Option<&str>, force_cpu: bool) -> Result<String, String> {
        SpeechEngine::initialize(self, model_id, force_cpu)
    }

    /// The model `initialize` would load and its weights file, or why it
    /// can't (unknown id, nothing downloaded). Touches only the disk, so a
    /// switch can check it before unloading the engine that works.
    pub fn resolve_model(&self, model_id: Option<&str>) -> Result<(&'static GgufModelSpec, PathBuf), String> {
        self.resolve_model_in(&crate::app::utils::get_models_dir()?, model_id)
    }

    fn resolve_model_in(
        &self,
        models_dir: &Path,
        model_id: Option<&str>,
    ) -> Result<(&'static GgufModelSpec, PathBuf), String> {
        let spec = match model_id {
            Some(id) => self
                .models
                .iter()
                .find(|m| m.id == id)
                .ok_or_else(|| format!("Unknown {} model: {id}", self.family))?,
            None => self
                .models
                .iter()
                .find(|m| gguf_in(&models_dir.join(m.id)).is_some())
                .ok_or_else(|| format!("No {} model downloaded", self.family))?,
        };
        let path = gguf_in(&models_dir.join(spec.id)).ok_or_else(|| {
            format!(
                "{} is not downloaded. Download it from Settings > Models.",
                spec.display_name
            )
        })?;
        Ok((spec, path))
    }

    fn load_family(&mut self, model_id: Option<&str>, force_cpu: bool) -> Result<String, String> {
        use crate::app::low_memory::{show_notice, Notice, Shortage};
        let was_standing_in = self.standing_in;
        let (chosen, mut path) = self.resolve_model(model_id)?;
        let mut spec = chosen;
        let target = self.target(force_cpu);
        let mut size = std::fs::metadata(&path).map_or(0, |m| m.len());
        // The overlay is dictation's: a second model beside it stays quiet.
        let short = if self.dictation {
            self.shortage(size, &target)
        } else {
            None
        };
        if short.is_some() && crate::app::low_memory::smaller_model_enabled() {
            if let Some((smaller, file)) = Self::stand_in_for(&crate::app::utils::get_models_dir()?, chosen) {
                log::warn!(
                    "[MEMORY] {short:?} is too low for {}: using {} for now",
                    chosen.display_name,
                    smaller.display_name
                );
                (spec, path) = (smaller, file);
                size = std::fs::metadata(&path).map_or(0, |m| m.len());
            }
        }
        let standing_in = spec.id != chosen.id;

        let started = std::time::Instant::now();
        let trace = crate::speech::load_trace::LoadTrace::begin(
            spec.display_name,
            std::fs::metadata(&path).ok().map(|m| m.len()),
        );
        // Checked before the loaded model goes (its size counts as freed): a
        // load refused for memory keeps the model that works.
        let freed = self.loaded_bytes;
        crate::app::low_memory::ensure_room_for_model_freeing(spec.display_name, &path, target.has_own_memory(), freed)
            .inspect_err(|_| {
                // A refused load keeps the model that works, and what it said.
                if self.dictation && self.engine.is_none() {
                    show_notice(Some(Notice::Full));
                }
            })?;
        if self.pinned.is_some() {
            crate::app::low_memory::ensure_room_on_card(spec.display_name, &path, &target, freed)?;
        }
        self.unload();
        // A switch is said at once, a slow load only if it turns out slow.
        let smaller = short.filter(|_| standing_in).map(Notice::Smaller);
        if smaller.is_some() {
            show_notice(smaller);
        } else {
            trace.short_of(short);
        }
        let resolved = started.elapsed();
        let result = load_or_use_cpu(&target, self.pinned.is_none(), |on| {
            let cpu = *on == crate::speech::gpu::Target::Cpu;
            if cpu && target != crate::speech::gpu::Target::Cpu {
                // On the CPU the whole model has to fit in RAM.
                crate::app::low_memory::ensure_room_for_model_freeing(spec.display_name, &path, false, 0)?;
            }
            let options = transcribe_cpp::ModelOptions {
                backend: if cpu {
                    transcribe_cpp::Backend::Cpu
                } else {
                    transcribe_cpp::Backend::Auto
                },
                device: on.transcribe_device(),
                ..Default::default()
            };
            let mut engine = GgufAsr::load_with(&path, &options)?;
            let loaded = started.elapsed();
            // Compile GPU kernels now rather than on the first dictation.
            engine
                .transcribe(&vec![0.0; 16_000])
                .map_err(|error| format!("Model warm-up failed; the model is not ready: {error}"))?;
            Ok((engine, loaded))
        });
        let ((engine, loaded), loaded_on) = match result {
            Ok(loaded) => loaded,
            Err(error) => {
                // First: it may still say that the load is slow.
                drop(trace);
                if self.dictation {
                    show_notice(short.map(|_| Notice::Full));
                }
                return Err(error);
            }
        };
        log::info!(
            "[{}] {} ready on {} in {:.2}s (device {:.2}s, weights {:.2}s, warm-up {:.2}s)",
            self.family.to_uppercase(),
            spec.display_name,
            engine.backend(),
            started.elapsed().as_secs_f32(),
            resolved.as_secs_f32(),
            (loaded - resolved).as_secs_f32(),
            (started.elapsed() - loaded).as_secs_f32(),
        );
        trace.finish(true);
        let message = format!("{} loaded ({})", spec.display_name, engine.backend());
        self.engine = Some(engine);
        // The chosen model's name even while the smaller one runs: everything
        // that asks "is my model loaded?" gets a yes and doesn't load it again.
        self.model_id = Some(chosen.id.to_string());
        self.standing_in = standing_in;
        self.loaded_bytes = size;
        self.force_cpu = force_cpu;
        // The CPU's key after a refusal, so the next GPU request tries the card again.
        self.device_key = loaded_on.key();
        self.gpu_refused = loaded_on != target;
        if self.gpu_refused {
            crate::speech::card_recovery::card_refused(target.card_memory(), size);
        }
        if self.dictation {
            // Said on every dictation while it lasts.
            let on_cpu = short == Some(Shortage::Graphics) && self.gpu_refused;
            show_notice(match smaller {
                Some(smaller) => Some(smaller),
                None if on_cpu => Some(Notice::Slow(Shortage::Graphics)),
                None if was_standing_in => Some(Notice::Returned),
                None => None,
            });
        }
        self.publish_status();
        Ok(message)
    }

    pub fn transcribe_audio_data(&mut self, samples: &[f32], prompt: Option<&str>) -> Result<String, String> {
        self.transcribe_chunk(samples, 16_000, prompt)
    }

    /// Transcribe mono PCM at `sample_rate`. `prompt` is not used by these models.
    pub fn transcribe_chunk(
        &mut self,
        samples: &[f32],
        sample_rate: u32,
        prompt: Option<&str>,
    ) -> Result<String, String> {
        SpeechEngine::transcribe(self, samples, sample_rate, prompt, None)
    }

    pub fn transcribe_timed(
        &mut self,
        pcm: &[f32],
    ) -> Result<crate::meetings::meeting_transcript::TimedTranscript, String> {
        SpeechEngine::transcribe_timed(self, pcm, None, None)
    }

    pub fn transcribe_timed_cancellable(
        &mut self,
        pcm: &[f32],
        cancel: &Arc<AtomicBool>,
    ) -> Result<crate::meetings::meeting_transcript::TimedTranscript, String> {
        SpeechEngine::transcribe_timed(self, pcm, None, Some(cancel))
    }

    /// True when the loaded model runs on a GPU.
    pub fn on_gpu(&self) -> bool {
        self.engine
            .as_ref()
            .is_some_and(|e| !e.backend().eq_ignore_ascii_case("cpu"))
    }

    /// Runs the model over `seconds` of silence and discards the result, so a
    /// GPU that would otherwise idle while someone talks stays at full speed.
    /// Setting `cancel` (Stop) ends the run early.
    pub fn keep_ready(&mut self, seconds: f32, cancel: &Arc<AtomicBool>) -> Result<(), String> {
        SpeechEngine::keep_ready(self, seconds, cancel)
    }

    /// Like `transcribe_chunk`, but setting `cancel` aborts the run mid-inference
    /// (a single long chunk can take seconds). Returns "Transcription cancelled".
    pub fn transcribe_chunk_cancellable(
        &mut self,
        samples: &[f32],
        sample_rate: u32,
        cancel: &Arc<AtomicBool>,
    ) -> Result<String, String> {
        SpeechEngine::transcribe(self, samples, sample_rate, None, Some(cancel))
    }

    /// Runs the model. If the graphics card fails, loads the model again (on
    /// the CPU if the card refuses it) and tries once more.
    fn run_or_reload<T>(
        &mut self,
        cancel: Option<&Arc<AtomicBool>>,
        run: impl Fn(&mut GgufAsr) -> Result<T, String>,
    ) -> Result<T, String> {
        let not_loaded = format!("{} model not loaded", self.family);
        let error = match run(self.engine.as_mut().ok_or(not_loaded.clone())?) {
            Ok(result) => {
                self.reloaded_after_error = false;
                return Ok(result);
            }
            Err(error) => error,
        };
        let cancelled = cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed));
        if cancelled || !self.on_gpu() || self.reloaded_after_error {
            return Err(error);
        }
        log::warn!("[GPU] Transcription failed on the graphics card; loading the model again: {error}");
        let model = self.model_id.clone();
        self.load_family(model.as_deref(), false)
            .map_err(|e| format!("{error}; loading the model again: {e}"))?;
        self.reloaded_after_error = true;
        let result = run(self.engine.as_mut().ok_or(not_loaded)?)?;
        self.reloaded_after_error = false;
        Ok(result)
    }

    fn transcribe_inner(
        &mut self,
        samples: &[f32],
        sample_rate: u32,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> Result<String, String> {
        if samples.is_empty() {
            return Ok(String::new());
        }
        let resampled;
        let audio = if sample_rate == 16_000 {
            samples
        } else {
            resampled = crate::audio::audio_preprocess::resample_mono_to_16k(samples, sample_rate)?;
            &resampled
        };
        let text = self.run_or_reload(cancel, |engine| match cancel {
            None => engine.transcribe(audio),
            Some(cancel) => engine.transcribe_cancellable(audio, cancel),
        })?;
        let text = strip_whitelisted_sound_captions(&text).trim().to_string();
        Ok(if self.sentence_case { sentence_case(&text) } else { text })
    }
}

impl SpeechEngine for GgufAsrManager {
    fn initialize(&mut self, model_id: Option<&str>, force_cpu: bool) -> Result<String, String> {
        self.load_family(model_id, force_cpu)
    }

    fn unload(&mut self) {
        self.release_model()
    }

    fn device_key(&self) -> &str {
        &self.device_key
    }

    fn clear_context(&mut self) {}

    fn keep_ready(&mut self, seconds: f32, cancel: &Arc<AtomicBool>) -> Result<(), String> {
        let engine = self.engine.as_mut().ok_or("Speech model not loaded")?;
        engine
            .transcribe_cancellable(&vec![0.0_f32; (16_000.0 * seconds.clamp(1.0, 30.0)) as usize], cancel)
            .map(|_| ())
    }

    fn transcribe(
        &mut self,
        pcm: &[f32],
        rate: u32,
        prompt: Option<&str>,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> Result<String, String> {
        let _ = prompt;
        self.transcribe_inner(pcm, rate, cancel)
    }

    fn transcribe_timed(
        &mut self,
        pcm: &[f32],
        prompt: Option<&str>,
        cancel: Option<&Arc<AtomicBool>>,
    ) -> Result<crate::meetings::meeting_transcript::TimedTranscript, String> {
        let _ = prompt;
        let mut result = self.run_or_reload(cancel, |engine| match cancel {
            Some(cancel) => engine.transcribe_timed_cancellable(pcm, cancel),
            None => engine.transcribe_timed(pcm),
        })?;
        result.text = strip_whitelisted_sound_captions(&result.text).trim().to_string();
        if self.sentence_case {
            result.text = sentence_case(&result.text);
        }
        fill_word_times(&mut result, pcm);
        Ok(result)
    }
}

/// Loads on `target`. A card that refuses (full, or its driver was reset while
/// the app was open, which it can't recover from until it restarts) falls back
/// to the CPU: slower, but the words aren't lost.
fn load_or_use_cpu<T>(
    target: &crate::speech::gpu::Target,
    may_use_cpu: bool,
    mut load: impl FnMut(&crate::speech::gpu::Target) -> Result<T, String>,
) -> Result<(T, crate::speech::gpu::Target), String> {
    use crate::speech::gpu::Target;
    let refused = match load(target) {
        Ok(loaded) => return Ok((loaded, target.clone())),
        Err(error) => error,
    };
    if *target == Target::Cpu || !may_use_cpu {
        return Err(refused);
    }
    log::warn!("[GPU] The graphics card refused the model; using the processor: {refused}");
    match load(&Target::Cpu) {
        Ok(loaded) => Ok((loaded, Target::Cpu)),
        Err(error) => Err(format!("{refused}; on the processor: {error}")),
    }
}

/// Downloaded models among `models`.
pub fn list_available(models: &[GgufModelSpec]) -> Result<Vec<GgufModelInfo>, String> {
    let models_dir = crate::app::utils::get_models_dir()?;
    Ok(models
        .iter()
        .filter(|m| gguf_in(&models_dir.join(m.id)).is_some())
        .map(|m| GgufModelInfo {
            id: m.id.to_string(),
            display_name: m.display_name.to_string(),
            size_mb: m.size_mb,
        })
        .collect())
}

/// Capitalise the first letter and the pronoun "i" of lowercase CTC output.
pub fn sentence_case(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (i, word) in text.split(' ').enumerate() {
        if i > 0 {
            out.push(' ');
        }
        if i == 0 || word == "i" || word.starts_with("i'") {
            let mut chars = word.chars();
            if let Some(first) = chars.next() {
                out.extend(first.to_uppercase());
                out.push_str(chars.as_str());
            }
        } else {
            out.push_str(word);
        }
    }
    out
}

/// The single `.gguf` file in a model folder, if there is exactly one.
/// Dotfiles (macOS writes an AppleDouble `._<model>.gguf` beside each file on
/// exFAT, FAT32 and SMB drives) and folders don't count.
pub fn gguf_in(dir: &Path) -> Option<PathBuf> {
    let mut found = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("gguf")))
        .filter(|p| p.is_file());
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

/// These decoders return one span for a whole clip, not word times. Tick (the
/// bundled word-timing model) places the transcript's words on the audio so
/// speakers can be assigned word by word; when it can't place enough of them
/// (the audio and text don't line up) the units stay empty and the caller
/// keeps its per-speaker decode path.
fn fill_word_times(result: &mut crate::meetings::meeting_transcript::TimedTranscript, pcm: &[f32]) {
    if result.covers_text() {
        return;
    }
    result.units.clear();
    // Opt-in: re-decoding a speaker's turn is already cheap on Granite, so word
    // times are only worked out for decoders that are slow per turn. (Measured
    // with the wav2vec2 aligner Tick replaced: ~1.4 s per 30 s chunk, several
    // times the decoder, with no better transcript.)
    if result.text.trim().is_empty() || std::env::var("TAURSCRIBE_WORD_ALIGN").as_deref() != Ok("1") {
        return;
    }
    if let Some(units) = crate::speech::tick::time_clip(pcm, &result.text) {
        result.units = units;
        if !result.covers_text() {
            result.units.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stand_in_is_smaller_and_downloaded() {
        let dir = std::env::temp_dir().join(format!("taurscribe_stand_in_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let nano = dir.join(STAND_IN.id);
        std::fs::create_dir_all(&nano).unwrap();
        let big = &COHERE_MODELS[1];
        assert!(GgufAsrManager::stand_in_for(&dir, big).is_none(), "not downloaded");
        std::fs::write(nano.join("nano.gguf"), b"x").unwrap();
        for chosen in [big, &GRANITE_MODELS[0]] {
            assert_eq!(GgufAsrManager::stand_in_for(&dir, chosen).unwrap().0.id, STAND_IN.id);
        }
        assert!(
            GgufAsrManager::stand_in_for(&dir, STAND_IN).is_none(),
            "nothing smaller"
        );
        // Only once it stands in is there anything to go back from.
        assert!(!GgufAsrManager::cohere().can_return_to_chosen());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore = "requires both Cohere Transcribe 2 models in the folder TAURSCRIBE_TEST_MODELS names"]
    fn the_smaller_model_takes_over_and_the_chosen_one_comes_back() {
        use crate::app::low_memory::{Shortage, PRETEND};
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../taurscribe-runtime/samples/jfk.wav");
        let (audio, rate) = crate::audio::audio_decode::decode_audio_mono_f32(&fixture).unwrap();
        let audio = crate::audio::audio_preprocess::resample_mono_to_16k(&audio, rate).unwrap();
        let chosen = "cohere-transcribe-2.0";
        // Tests have a models folder of their own: link the real files into it.
        let real = PathBuf::from(std::env::var("TAURSCRIBE_TEST_MODELS").unwrap());
        for id in [chosen, STAND_IN.id] {
            let (file, dir) = (
                gguf_in(&real.join(id)).unwrap(),
                crate::app::utils::get_models_dir().unwrap().join(id),
            );
            std::fs::create_dir_all(&dir).unwrap();
            let link = dir.join(file.file_name().unwrap());
            #[cfg(unix)]
            std::os::unix::fs::symlink(&file, link).unwrap();
            #[cfg(windows)]
            std::fs::hard_link(&file, link).unwrap();
        }
        let mut manager = GgufAsrManager::cohere().for_dictation();
        let hears = |manager: &mut GgufAsrManager, step: &str| {
            let started = std::time::Instant::now();
            let text = manager.engine.as_mut().unwrap().transcribe(&audio).unwrap();
            println!(
                "{step}: {} MB, {:?}: {text}",
                manager.loaded_bytes >> 20,
                started.elapsed()
            );
            assert!(text.to_lowercase().contains("country"), "{text}");
        };
        PRETEND.set(Some(Some(Shortage::Memory)));
        println!("{}", manager.load_family(Some(chosen), false).unwrap());
        assert!(manager.standing_in && !manager.can_return_to_chosen());
        assert_eq!(manager.model_id.as_deref(), Some(chosen));
        hears(&mut manager, "memory full");
        PRETEND.set(Some(None));
        assert!(manager.can_return_to_chosen());
        println!("{}", manager.return_to_chosen().unwrap());
        assert!(!manager.standing_in && !manager.can_return_to_chosen());
        hears(&mut manager, "room again");
    }

    #[test]
    fn gguf_in_requires_exactly_one_file() {
        let dir = std::env::temp_dir().join(format!("taurscribe_gguf_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(gguf_in(&dir).is_none());
        std::fs::write(dir.join("a.gguf"), b"x").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        assert_eq!(gguf_in(&dir).unwrap().file_name().unwrap(), "a.gguf");
        std::fs::write(dir.join("b.gguf"), b"x").unwrap();
        assert!(gguf_in(&dir).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn one_gguf_is_chosen_and_zero_or_two_are_not() {
        let dir = std::env::temp_dir().join(format!("taurscribe_gguf_lone_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(gguf_in(&dir).is_none(), "zero files");
        std::fs::write(dir.join("model.gguf"), b"x").unwrap();
        assert_eq!(gguf_in(&dir).unwrap().file_name().unwrap(), "model.gguf");
        std::fs::write(dir.join("extra.gguf"), b"y").unwrap();
        assert!(gguf_in(&dir).is_none(), "two files");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sentence_case_capitalises_start_and_pronoun() {
        assert_eq!(sentence_case("i think i am here"), "I think I am here");
        assert_eq!(
            sentence_case("and so my fellow americans"),
            "And so my fellow americans"
        );
        assert_eq!(sentence_case(""), "");
    }

    #[test]
    fn a_model_the_card_refuses_runs_on_the_processor() {
        use crate::speech::gpu::Target;
        let run = |target: Target, may_use_cpu: bool, cpu_works: bool| {
            let mut tried = Vec::new();
            let result = load_or_use_cpu(&target, may_use_cpu, |on| {
                tried.push(on.clone());
                match on {
                    Target::Cpu if cpu_works => Ok("ready"),
                    Target::Cpu => Err("no RAM".to_string()),
                    _ => Err("out of memory".to_string()),
                }
            });
            (result, tried)
        };
        let card = Target::Gpu("vulkan:card".into());
        for target in [card.clone(), Target::Auto] {
            let (result, tried) = run(target.clone(), true, true);
            assert_eq!(result, Ok(("ready", Target::Cpu)));
            assert_eq!(tried, [target, Target::Cpu]);
        }
        // Both reasons are kept when neither works.
        assert_eq!(
            run(card.clone(), true, false).0,
            Err("out of memory; on the processor: no RAM".to_string())
        );
        // A model kept on one chip stays there, and the CPU is tried once.
        assert_eq!(
            run(card.clone(), false, true),
            (Err("out of memory".into()), vec![card])
        );
        assert_eq!(run(Target::Cpu, true, false), (Err("no RAM".into()), vec![Target::Cpu]));
    }

    #[test]
    fn a_card_that_works_is_used() {
        use crate::speech::gpu::Target;
        let mut loads = 0;
        let result = load_or_use_cpu(&Target::Auto, true, |_| {
            loads += 1;
            Ok(())
        });
        assert_eq!((result, loads), (Ok(((), Target::Auto)), 1));
    }

    #[test]
    fn managers_start_unloaded() {
        for mut m in [GgufAsrManager::granite(), GgufAsrManager::cohere()] {
            assert!(!m.get_status().loaded);
            assert_eq!(m.transcribe_chunk(&[], 16_000, None).unwrap(), "");
            assert!(m.transcribe_chunk(&[0.0; 10], 16_000, None).is_err());
            m.unload();
        }
    }

    #[test]
    fn a_model_is_resolved_on_disk_without_loading_anything() {
        let dir = std::env::temp_dir().join(format!("taurscribe-gguf-resolve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let manager = GgufAsrManager::cohere();
        let id = COHERE_MODELS[0].id;
        assert!(manager
            .resolve_model_in(&dir, Some(id))
            .err()
            .unwrap()
            .contains("not downloaded"));
        assert!(manager
            .resolve_model_in(&dir, None)
            .err()
            .unwrap()
            .contains("No Cohere model"));
        assert!(manager
            .resolve_model_in(&dir, Some("nope"))
            .err()
            .unwrap()
            .contains("Unknown"));
        std::fs::create_dir_all(dir.join(id)).unwrap();
        std::fs::write(dir.join(id).join("model.gguf"), b"").unwrap();
        let (spec, path) = manager.resolve_model_in(&dir, None).unwrap();
        assert_eq!((spec.id, path), (id, dir.join(id).join("model.gguf")));
        assert!(!manager.get_status().loaded);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn model_ids_are_unique_folders() {
        let ids: std::collections::HashSet<_> = GRANITE_MODELS.iter().chain(COHERE_MODELS).map(|m| m.id).collect();
        assert_eq!(ids.len(), GRANITE_MODELS.len() + COHERE_MODELS.len());
    }
}
