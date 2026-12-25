//! Writing the recording to disk as it is captured.

use super::*;

/// Recordings are 16-bit: half the size of 32-bit float, so a meeting file
/// holds twice as long and every later read is half the work. Microphones
/// rarely reach 16 bits of real dynamic range, and the speech models work at
/// that precision anyway. Imports and other files keep their own format.
pub(crate) fn recording_spec(channels: u16, sample_rate: u32) -> hound::WavSpec {
    hound::WavSpec {
        channels,
        sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    }
}

/// A captured sample as 16-bit PCM; anything past full scale is clipped.
pub(super) fn to_i16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16
}

/// Writes captured samples until Stop (then drains what was already queued),
/// stopping at `capacity` samples so the WAV header never wraps. Returns true
/// when the file filled up. `checkpoint` keeps the header current as it goes.
pub(super) fn write_until_stopped<W: std::io::Write + std::io::Seek>(
    writer: &mut hound::WavWriter<W>,
    file_rx: &crossbeam_channel::Receiver<Vec<f32>>,
    stop: &AtomicBool,
    capacity: u64,
    written: &mut u64,
    write_err: impl Fn(hound::Error) -> String,
    checkpoint: &mut impl FnMut(&mut hound::WavWriter<W>, u64) -> Result<(), String>,
) -> Result<bool, String> {
    // One block per captured buffer, as 16-bit samples (see `recording_spec`).
    let write = |writer: &mut hound::WavWriter<W>, samples: Vec<f32>, written: &mut u64| -> Result<bool, String> {
        let room = usize::try_from(capacity.saturating_sub(*written)).unwrap_or(usize::MAX);
        // Cut on a whole frame, or a full stereo file can't be read back.
        let channels = usize::from(writer.spec().channels.max(1));
        let n = samples.len().min(room / channels * channels);
        let mut block = writer.get_i16_writer(n as u32);
        for &sample in &samples[..n] {
            block.write_sample(to_i16(sample));
        }
        block.flush().map_err(&write_err)?;
        *written += n as u64;
        Ok(n < samples.len())
    };
    let mut full = false;
    loop {
        match file_rx.recv_timeout(std::time::Duration::from_millis(50)) {
            Ok(samples) => {
                if write(writer, samples, written)? {
                    full = true;
                    break;
                }
                checkpoint(writer, *written)?;
                // macOS fix: CoreAudio may keep the audio callback alive
                // briefly after Stream::drop() when called from a non-main
                // thread, so the channel stays open and we never hit the
                // Timeout branch. Check the stop signal here too.
                if stop.load(Ordering::Relaxed) {
                    break;
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }
    }
    // Drain samples already captured before the stop signal.
    while !full {
        let Ok(samples) = file_rx.try_recv() else { break };
        if write(writer, samples, written)? {
            full = true;
            break;
        }
    }
    checkpoint(writer, *written)?;
    Ok(full)
}

/// Thread 1: writes every captured frame to the session WAV until `stop` is set
/// and the channel is drained. A write failure is stored in `failure`, emitted
/// as `recording-write-error`, and returned from the thread.
pub(super) fn spawn_writer_thread(
    app: AppHandle,
    path: std::path::PathBuf,
    writer: hound::WavWriter<std::io::BufWriter<std::fs::File>>,
    file_rx: crossbeam_channel::Receiver<Vec<f32>>,
    stop: Arc<AtomicBool>,
    failure: Arc<Mutex<Option<String>>>,
) -> std::thread::JoinHandle<Result<(), String>> {
    std::thread::spawn(move || -> Result<(), String> {
        let mut writer = writer;
        let write_err = |e: hound::Error| format!("Could not write recording {}: {e}", path.display());
        // Stop at the WAV size limit with a valid header instead of letting the
        // length wrap (which loses all but the last part of a long recording).
        let spec = writer.spec();
        let capacity = crate::audio::mic_stream::wav_sample_capacity(&spec);
        let mut written = 0u64;
        let mut checkpointed = 0u64;
        let mut full = false;
        let mut checkpoint =
            |writer: &mut hound::WavWriter<std::io::BufWriter<std::fs::File>>, written: u64| -> Result<(), String> {
                if !crate::library::recording_recovery::should_checkpoint(
                    spec.channels,
                    spec.sample_rate,
                    written.saturating_sub(checkpointed),
                ) {
                    return Ok(());
                }
                // A quit before Stop would otherwise leave the audio on disk with a
                // header that says the file is empty.
                writer
                    .flush()
                    .map_err(|e| format!("Could not checkpoint recording {}: {e}", path.display()))?;
                checkpointed = written;
                Ok(())
            };
        let result = (|| -> Result<(), String> {
            full = write_until_stopped(
                &mut writer,
                &file_rx,
                &stop,
                capacity,
                &mut written,
                write_err,
                &mut checkpoint,
            )?;
            writer
                .finalize()
                .map_err(|e| format!("Could not finalize recording {}: {e}", path.display()))
        })();
        if full && result.is_ok() {
            // The file is complete up to the limit. Ask the UI to stop (which
            // processes what was saved) and discard anything still arriving.
            let message = format!(
                "Recording reached the longest a single recording can be ({}). It was stopped and everything up to this point is saved.",
                crate::audio::mic_stream::wav_capacity_label(&spec)
            );
            log::warn!("[WARN] {message}");
            let _ = app.emit(crate::app::events::RECORDING_LENGTH_LIMIT, message);
            while !stop.load(Ordering::Relaxed) {
                match file_rx.recv_timeout(std::time::Duration::from_millis(50)) {
                    Ok(_) | Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                    Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
                }
            }
        }
        match &result {
            Ok(()) => log::info!("WAV file saved."),
            Err(message) => {
                log::error!("[ERROR] {message}");
                *failure.lock_or_recover() = Some(message.clone());
                let _ = app.emit(crate::app::events::RECORDING_WRITE_ERROR, message);
            }
        }
        result
    })
}
