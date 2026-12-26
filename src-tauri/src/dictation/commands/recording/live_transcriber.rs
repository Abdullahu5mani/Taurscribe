//! Text while the recording runs.

use super::*;
use crate::speech::lanes;

/// Live chunk length for each engine. Granite and Cohere cut at pauses instead
/// (`live_chunks`); for them this is the longest piece, which bounds the buffer.
pub(super) fn live_chunk_samples(engine: ASREngine, sample_rate: u32) -> usize {
    match engine {
        ASREngine::Whisper => (sample_rate * 6) as usize,
        ASREngine::Granite | ASREngine::Cohere => crate::speech::live_chunks::MAX_PIECE_SECS * sample_rate as usize,
    }
}

/// Whether live text cuts at pauses (`live_chunks`) rather than every
/// `live_chunk_samples`.
pub(super) fn cuts_at_pauses(engine: ASREngine) -> bool {
    matches!(engine, ASREngine::Granite | ASREngine::Cohere)
}

pub(super) fn pop_audio_chunk(buffer: &mut VecDeque<f32>, chunk_size: usize, scratch: &mut Vec<f32>) {
    scratch.clear();
    if scratch.capacity() < chunk_size {
        scratch.reserve(chunk_size - scratch.capacity());
    }
    scratch.extend(buffer.drain(..chunk_size));
}

pub(super) fn discard_audio_front(buffer: &mut VecDeque<f32>, samples: usize) {
    let drop_samples = samples.min(buffer.len());
    buffer.drain(..drop_samples).for_each(drop);
}

/// VAD-gated transcription — shared logic for Whisper, Granite and Cohere.
/// Both managers expose the same `transcribe_chunk(&[f32], u32) -> Result<String, _>` API,
/// so the entire accumulate → normalize → VAD-check → transcribe → emit pipeline
/// lives here once instead of being copy-pasted per engine.
///
/// Returns the transcript text if speech was detected and transcription succeeded,
/// or `None` when the chunk was silence or the transcription was empty.
#[allow(clippy::too_many_arguments)]
pub(super) fn vad_gated_transcribe(
    chunk: &mut Vec<f32>,
    sample_rate: u32,
    vad: &std::sync::Arc<std::sync::Mutex<crate::speech::vad::VADManager>>,
    transcribe: &mut impl FnMut(&[f32], u32) -> Result<String, String>,
    method: &str,
    app: &AppHandle,
    session_transcript: &std::sync::Arc<std::sync::Mutex<String>>,
    user_denoise: bool,
    denoiser_arc: &Arc<Mutex<Option<Denoiser>>>,
) -> bool {
    // Check original capture before level assistance can amplify room noise.
    match crate::dictation::dictation_speech::has_speech(chunk, sample_rate) {
        Ok(true) => {}
        Ok(false) => return false,
        Err(error) => {
            log::warn!("[VAD] Preview speech check failed: {error}");
            return false;
        }
    }
    let mut denoise_guard = denoiser_arc.lock_or_recover();
    let pcm16 = audio_preprocess::preprocess_live_transcribe_chunk(
        chunk.as_slice(),
        sample_rate,
        user_denoise,
        denoise_guard.as_mut(),
    );
    drop(denoise_guard);

    if pcm16.is_empty() {
        return false;
    }

    // Retain the existing energy gate after the neural speech admission check.
    // This manager measures energy, not semantic speech probability.
    let is_speech = vad.lock_or_recover().max_speech_prob(&pcm16, usize::MAX);

    if is_speech > 0.25 {
        log::info!(
            "[PROCESSING] Speech ({:.0}%) - {} transcribing {:.2}s chunk...",
            is_speech * 100.0,
            method,
            pcm16.len() as f32 / 16000.0,
        );
        let start = std::time::Instant::now();
        match transcribe(&pcm16, 16000) {
            Ok(text) if !text.trim().is_empty() => {
                let text = if matches!(method, "Whisper") {
                    strip_whitelisted_sound_captions(&text)
                } else {
                    text
                };
                if text.trim().is_empty() {
                    return false;
                }
                let elapsed = start.elapsed().as_millis() as u32;
                log::info!(
                    "[TRANSCRIPT] \"{}\" (took {}ms)",
                    crate::app::log_file::spoken(text.trim()),
                    elapsed
                );
                let _ = app.emit(
                    crate::app::events::TRANSCRIPTION_CHUNK,
                    crate::app::types::TranscriptionChunk {
                        text: text.clone(),
                        processing_time_ms: elapsed,
                        method: method.to_string(),
                    },
                );
                {
                    let mut st = session_transcript.lock_or_recover();
                    if !st.is_empty() {
                        st.push(' ');
                    }
                    st.push_str(text.trim());
                }
                true
            }
            Ok(_) => false,
            Err(e) => {
                log::error!("[ERROR] {} transcription error: {}", method, e);
                false
            }
        }
    } else {
        log::info!(
            "[VAD] Silence ({:.0}%) - Skipping {} chunk",
            (1.0 - is_speech) * 100.0,
            method,
        );
        false
    }
}

type Engines = (
    Arc<Mutex<crate::speech::whisper::WhisperManager>>,
    Option<Arc<Mutex<crate::speech::gguf_asr::GgufAsrManager>>>,
);

/// Thread 2, the live transcriber: cuts the captured audio into chunks, runs
/// each through preprocessing + VAD + the active engine, and emits the text.
pub(super) struct LiveTranscriber {
    pub(super) app: AppHandle,
    pub(super) active_engine: ASREngine,
    pub(super) sample_rate: u32,
    pub(super) whisper: Arc<Mutex<crate::speech::whisper::WhisperManager>>,
    /// Granite / Cohere manager (None for Whisper).
    pub(super) gguf: Option<Arc<Mutex<crate::speech::gguf_asr::GgufAsrManager>>>,
    pub(super) vad: Arc<Mutex<crate::speech::vad::VADManager>>,
    pub(super) session_transcript: Arc<Mutex<String>>,
    pub(super) denoise: bool,
    pub(super) denoiser: Arc<Mutex<Option<Denoiser>>>,
    pub(super) capture_loss: Arc<CaptureLoss>,
    /// Callbacks and samples the capture side dropped because this thread was behind.
    pub(super) dropped_callbacks: Arc<AtomicU64>,
    pub(super) dropped_samples: Arc<AtomicU64>,
    pub(super) final_passes: Arc<std::sync::atomic::AtomicUsize>,
    /// Leave the audio not yet transcribed at Stop for the final pass (dictations).
    pub(super) defer_tail: bool,
    /// Settings → "Keep GPU ready while recording" (see `gpu_ready`).
    pub(super) keep_gpu_ready: bool,
    /// A meeting: report pieces to `meeting_live`, which can pause this.
    pub(super) meeting: bool,
    /// The lane live meeting text moves to once its model has loaded there.
    pub(super) lane: Arc<Mutex<Option<Arc<lanes::LaneUse>>>>,
}

impl LiveTranscriber {
    /// Loads the live meeting model on its own device, if Settings give it
    /// one, while dictation's model writes the first text.
    pub(super) fn open_own_lane(&self, state: &AudioState, stop: &Arc<AtomicBool>) {
        if !self.meeting {
            return;
        }
        let (state, stop, lane, engine) = (state.clone(), stop.clone(), self.lane.clone(), self.active_engine);
        std::thread::spawn(move || {
            if !lanes::is_separate(lanes::Job::LiveMeeting) {
                return;
            }
            // The main model may still be loading: its id says which to use.
            let model = (0..240).find_map(|_| {
                if stop.load(Ordering::Relaxed) {
                    return Some(None);
                }
                lanes::main_model(&state, engine).map(Some).or_else(|| {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    None
                })
            });
            let Some(model) = model.flatten() else { return };
            let opened = lanes::open(lanes::Job::LiveMeeting, engine, Some(&model));
            if !stop.load(Ordering::Relaxed) {
                *lane.lock_or_recover() = opened;
            }
        });
    }

    /// The lane in use. Low on RAM, it's let go and dictation's model goes on.
    fn own_lane(&self) -> Option<Arc<lanes::LaneUse>> {
        let mut lane = self.lane.lock_or_recover();
        if lane.as_ref().is_some_and(|l| l.should_leave()) {
            log::warn!("[LANES] Memory is low; live meeting text shares dictation's model");
            *lane = None;
            crate::speech::lanes::unload_idle(std::time::Duration::ZERO);
        }
        lane.clone()
    }

    fn engines(&self) -> Engines {
        match self.own_lane() {
            Some(lane) => (lane.whisper(), lane.gguf(self.active_engine)),
            None => (self.whisper.clone(), self.gguf.clone()),
        }
    }

    pub(super) fn spawn(
        self,
        whisper_rx: crossbeam_channel::Receiver<Vec<f32>>,
        stop: Arc<AtomicBool>,
    ) -> std::thread::JoinHandle<Option<TailFlush>> {
        std::thread::spawn(move || self.run(whisper_rx, stop))
    }

    /// VAD-gated transcription of one chunk on the active engine, appended to `transcript`.
    pub(super) fn transcribe_gated(
        &self,
        chunk: &mut Vec<f32>,
        buffered_samples: usize,
        context: &str,
        transcript: &Arc<Mutex<String>>,
    ) {
        let source_frames = chunk.len() as u64;
        let (whisper, gguf) = self.engines();
        if let Some(gguf) = &gguf {
            // Lock the engine only for decode, not for the speech gate,
            // denoise and VAD (same as the final pass).
            let mut transcribe = |c: &[f32], sr| {
                let result = gguf.lock_or_recover().transcribe_chunk(c, sr, None);
                if result.is_err() {
                    self.capture_loss
                        .preview_frames
                        .fetch_add(source_frames, Ordering::Relaxed);
                }
                result
            };
            vad_gated_transcribe(
                chunk,
                self.sample_rate,
                &self.vad,
                &mut transcribe,
                engine_label(self.active_engine),
                &self.app,
                transcript,
                self.denoise,
                &self.denoiser,
            );
        } else {
            crate::app::memory::maybe_log_process_memory_with_sizes(
                context,
                &[
                    ("buffer_len_samples", buffered_samples),
                    ("chunk_samples", chunk.len()),
                    ("chunk_audio_bytes", chunk.len() * std::mem::size_of::<f32>()),
                ],
            );
            let mut transcribe = |c: &[f32], sr| {
                whisper
                    .lock_or_recover()
                    .transcribe_chunk(c, sr)
                    .map_err(|e| e.to_string())
            };
            vad_gated_transcribe(
                chunk,
                self.sample_rate,
                &self.vad,
                &mut transcribe,
                "Whisper",
                &self.app,
                transcript,
                self.denoise,
                &self.denoiser,
            );
        }
    }

    /// A short word may be quieter than the energy gate. The bundled speech
    /// classifier still has to find speech before Whisper can decode the tail.
    pub(super) fn transcribe_whisper_tail(&self, tail: &[f32], transcript: &Arc<Mutex<String>>) {
        match crate::dictation::dictation_speech::has_speech(tail, self.sample_rate) {
            Ok(true) => {}
            Ok(false) => return,
            Err(error) => {
                log::warn!("[VAD] Preview speech check failed: {error}");
                return;
            }
        }
        let mut dg = self.denoiser.lock_or_recover();
        let pcm16 =
            audio_preprocess::preprocess_live_transcribe_chunk(tail, self.sample_rate, self.denoise, dg.as_mut());
        drop(dg);
        let (whisper, _) = self.engines();
        let mut wm = whisper.lock_or_recover();
        if let Ok(text) = wm.transcribe_chunk(&pcm16, 16000) {
            let text = strip_whitelisted_sound_captions(&text);
            if !text.trim().is_empty() {
                log::info!("[TRANSCRIPT] (Tail) \"{}\"", crate::app::log_file::spoken(text.trim()));
                let _ = self.app.emit(
                    crate::app::events::TRANSCRIPTION_CHUNK,
                    crate::app::types::TranscriptionChunk {
                        text: text.clone(),
                        processing_time_ms: 0,
                        method: "Whisper".to_string(),
                    },
                );
                let mut st = transcript.lock_or_recover();
                if !st.is_empty() {
                    st.push(' ');
                }
                st.push_str(text.trim());
            }
        }
    }

    /// With "Keep GPU ready" on, runs the engine briefly over silence once the
    /// GPU has idled, so the transcription after Stop runs at full speed.
    pub(super) fn keep_gpu_ready(&self, keep: &mut crate::speech::gpu_ready::KeepReady, stop: &Arc<AtomicBool>) {
        if !self.keep_gpu_ready || !keep.due() || stop.load(Ordering::Relaxed) {
            return;
        }
        // Never wait for the model: it may be loading, or finishing a chunk.
        let (whisper, gguf) = self.engines();
        if let Some(gguf) = &gguf {
            let Ok(mut manager) = gguf.try_lock() else { return };
            if manager.on_gpu() {
                keep.run(|seconds| manager.keep_ready(seconds, stop));
            }
        } else {
            let Ok(mut whisper) = whisper.try_lock() else {
                return;
            };
            if *whisper.get_backend() != crate::speech::whisper::GpuBackend::Cpu {
                keep.run(|seconds| whisper.keep_ready(seconds, stop));
            }
        }
    }

    pub(super) fn run(
        self,
        whisper_rx: crossbeam_channel::Receiver<Vec<f32>>,
        stop: Arc<AtomicBool>,
    ) -> Option<TailFlush> {
        // Apply P-core affinity, elevated priority, and disable EcoQoS on Windows hybrid CPUs
        crate::app::platform_tuning::apply_thread_performance_affinity();

        let sample_rate = self.sample_rate;
        let mut buffer: VecDeque<f32> = VecDeque::new();
        let chunk_size = live_chunk_samples(self.active_engine, sample_rate);
        let max_buffer_size = chunk_size * 2;
        // Pre-allocated scratch buffer reused each iteration to avoid per-chunk Vec allocation
        let mut chunk = Vec::with_capacity(chunk_size);
        log::info!(
            "[INFO] Runtime Transcriber thread started (Engine: {:?})",
            self.active_engine
        );
        let mut keep = crate::speech::gpu_ready::KeepReady::default();
        // Audio received since the last look for a pause (`live_chunks`).
        let mut new_audio = 0usize;
        // Samples received so far: the buffer always ends here, so a piece
        // starts at `received - buffer.len()` (for `meeting_live` times).
        let mut received = 0u64;
        let to_ms = |samples: u64| samples * 1000 / u64::from(sample_rate.max(1));
        // A meeting's preview skipped audio while another final pass ran.
        let mut skipped_for_final_pass = false;

        while !stop.load(Ordering::Relaxed) {
            let samples = match whisper_rx.recv_timeout(std::time::Duration::from_millis(50)) {
                Ok(s) => s,
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    self.keep_gpu_ready(&mut keep, &stop);
                    continue;
                }
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
            };

            let before = received;
            received += samples.len() as u64;
            if self.meeting {
                crate::meetings::meeting_live::set_position(to_ms(received));
                // The load watcher reads the thermal state and ends its pauses (once a second).
                crate::meetings::meeting_load::tick(&self.app);
                // Paused to save power: skip it, noting where for the catch-up.
                if crate::meetings::meeting_live::is_paused() {
                    crate::meetings::meeting_live::note_skipped_from(to_ms(before - buffer.len() as u64));
                    // The user's resume catches up on this gap too.
                    skipped_for_final_pass = false;
                    buffer.clear();
                    new_audio = 0;
                    continue;
                }
            }
            // Pause only the live preview while earlier recordings own inference.
            // The independent writer keeps every frame, and preview resumes once idle.
            if self.final_passes.load(Ordering::Acquire) > 0 && self.own_lane().is_none() {
                if self.meeting && !skipped_for_final_pass {
                    crate::meetings::meeting_live::note_skipped_from(to_ms(before - buffer.len() as u64));
                    skipped_for_final_pass = true;
                }
                buffer.clear();
                continue;
            }
            if std::mem::take(&mut skipped_for_final_pass) {
                // Resuming is what transcribes a skipped stretch of a meeting.
                crate::meetings::meeting_live::catch_up_skipped(&self.app);
            }
            new_audio += samples.len();
            buffer.extend(samples);
            loop {
                if buffer.len() > max_buffer_size {
                    log::info!("[WARNING] Buffer full, dropping old audio to catch up");
                    if self.meeting {
                        crate::meetings::meeting_load::dropped(&self.app);
                    }
                    self.capture_loss
                        .preview_frames
                        .fetch_add(chunk_size as u64, Ordering::Relaxed);
                    discard_audio_front(&mut buffer, chunk_size);
                }
                let end = if cuts_at_pauses(self.active_engine) {
                    // Look for a pause after each 100 ms of new audio, not on every callback.
                    if new_audio < sample_rate as usize / 10 {
                        break;
                    }
                    match crate::speech::live_chunks::piece_end(buffer.make_contiguous(), sample_rate) {
                        Some(end) => end,
                        None => {
                            new_audio = 0;
                            break;
                        }
                    }
                } else if buffer.len() >= chunk_size {
                    chunk_size
                } else {
                    break;
                };
                let end = end.min(buffer.len());
                let piece_start = received - buffer.len() as u64;
                pop_audio_chunk(&mut buffer, end, &mut chunk);
                let text_before = self.session_transcript.lock_or_recover().len();
                let piece_started = std::time::Instant::now();
                self.transcribe_gated(
                    &mut chunk,
                    buffer.len(),
                    "recording whisper live chunk start",
                    &self.session_transcript,
                );
                if self.meeting {
                    // Silence is skipped in milliseconds; only real work says how loaded we are.
                    let took = piece_started.elapsed();
                    if took >= std::time::Duration::from_millis(50) {
                        crate::meetings::meeting_load::piece(&self.app, end as f32 / sample_rate.max(1) as f32, took);
                    }
                    let text = self
                        .session_transcript
                        .lock_or_recover()
                        .get(text_before..)
                        .unwrap_or_default()
                        .trim()
                        .to_string();
                    crate::meetings::meeting_live::add_piece(
                        &self.app,
                        crate::meetings::meeting_live::LivePiece {
                            start_ms: to_ms(piece_start),
                            end_ms: to_ms(piece_start + end as u64),
                            text,
                            catch_up: false,
                        },
                    );
                }
                keep.worked();
            }
            self.keep_gpu_ready(&mut keep, &stop);
        }

        if self.keep_gpu_ready && self.gguf.is_none() {
            // Whisper kept a decoder state for keep-ready runs; free it now,
            // unless another dictation's final pass has the model (never wait).
            if let Ok(mut whisper) = self.whisper.try_lock() {
                whisper.end_keep_ready();
            }
        }
        // Never wait on a previous meeting just to close this microphone.
        if self.final_passes.load(Ordering::Acquire) > 0 {
            return None;
        }
        // Drain any remaining samples from the channel into the buffer
        while let Ok(samples) = whisper_rx.try_recv() {
            buffer.extend(samples);
        }

        let dropped_callbacks = self.dropped_callbacks.load(Ordering::Relaxed);
        if dropped_callbacks > 0 {
            let dropped_samples = self.dropped_samples.load(Ordering::Relaxed);
            log::info!(
                "[AUDIO_DROP] Transcriber queue dropped {} callback(s), {} sample(s) total",
                dropped_callbacks,
                dropped_samples
            );
        }

        if self.defer_tail {
            // A dictation's final pass transcribes the whole recording, so the
            // preview's unfinished tail is needed only if that pass can't run.
            log::info!("[INFO] Transcriber thread finished; tail left to the final pass");
            return Some(Box::new(move |transcript: &Arc<Mutex<String>>| {
                self.flush_tail(buffer, chunk, transcript)
            }));
        }
        self.flush_tail(buffer, chunk, &self.session_transcript);
        log::info!("[INFO] Transcriber thread finished");
        None
    }

    /// Transcribes the audio the live preview hadn't reached when recording
    /// stopped, appending it to `transcript`.
    pub(super) fn flush_tail(&self, mut buffer: VecDeque<f32>, mut chunk: Vec<f32>, transcript: &Arc<Mutex<String>>) {
        log::info!("[INFO] Recording stopped, processing remaining audio...");
        let sample_rate = self.sample_rate;
        let chunk_size = live_chunk_samples(self.active_engine, sample_rate);

        // Pad 400ms of silence so trailing words aren't clipped by the
        // transcription engine. This is better than keeping the mic open
        // longer because it adds zero background noise.
        let silence_samples = (sample_rate as usize) * 400 / 1000;
        buffer.extend(std::iter::repeat_n(0.0_f32, silence_samples));

        // Flush full-sized chunks from the tail buffer, at the live chunk size.
        while buffer.len() >= chunk_size {
            pop_audio_chunk(&mut buffer, chunk_size, &mut chunk);
            self.transcribe_gated(
                &mut chunk,
                buffer.len(),
                "recording whisper final flush chunk",
                transcript,
            );
        }

        // Flush the sub-chunk tail (< chunk_size but > 0.1s)
        // Short tails use neural speech admission instead of the less sensitive
        // energy gate, preserving quiet words without decoding empty tails.
        if !buffer.is_empty() && buffer.len() as f32 / sample_rate as f32 > 0.1 {
            let mut tail: Vec<f32> = buffer.drain(..).collect();
            let tail_secs = tail.len() as f32 / sample_rate as f32;
            if self.active_engine == ASREngine::Whisper && tail_secs < 3.0 {
                log::info!(
                    "[PROCESSING] Short tail ({:.2}s) — checking speech before Whisper",
                    tail_secs
                );
                self.transcribe_whisper_tail(&tail, transcript);
            } else {
                self.transcribe_gated(&mut tail, 0, "recording whisper tail", transcript);
            }
        }
    }
}
