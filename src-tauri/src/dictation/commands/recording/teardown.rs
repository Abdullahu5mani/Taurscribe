//! Closing the capture streams.

use super::*;

/// Prints how far into a stop a step finished, so a slow stop shows which step
/// took the time (`[TIMING] stop +120ms microphone closed`).
pub(super) fn log_stop_step(started: std::time::Instant, step: &str) {
    log::info!("[TIMING] stop +{}ms {step}", started.elapsed().as_millis());
}

/// The previous recording's microphone stream, still closing. Closing one can
/// take ~200 ms (WASAPI), so Stop doesn't wait for it; the next recording does.
pub(super) static CLOSING_STREAM: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);

/// Closes a recording's microphone stream on its own thread.
pub(super) fn close_stream_in_background(stream: MicStream) {
    let closing = std::thread::spawn(move || {
        let started = std::time::Instant::now();
        drop(stream);
        log::info!(
            "[TIMING] microphone stream closed in {}ms",
            started.elapsed().as_millis()
        );
    });
    let previous = CLOSING_STREAM.lock_or_recover().replace(closing);
    if let Some(previous) = previous {
        let _ = previous.join();
    }
}

/// Waits for the last recording's microphone stream to finish closing, so a new
/// recording never opens a device the old stream still holds.
pub(super) fn wait_for_stream_close() {
    let closing = CLOSING_STREAM.lock_or_recover().take();
    if let Some(closing) = closing {
        let _ = closing.join();
    }
}

/// Stops a recording whose dictation text nobody will read (a cancel, a failed
/// start). Ok means the WAV holds everything captured.
pub(super) fn teardown_recording(recording: RecordingHandle, tail_capture_ms: u64) -> Result<(), String> {
    close_recording(recording, tail_capture_ms).0
}

/// Stops a recording: the WAV is finished, while a dictation's live-preview
/// tail comes back untranscribed (its final pass reads the whole WAV).
pub(super) fn close_recording(
    recording: RecordingHandle,
    tail_capture_ms: u64,
) -> (Result<(), String>, Option<TailFlush>) {
    let RecordingHandle {
        capture_loss,
        stream,
        file_tx,
        whisper_tx,
        writer_thread,
        transcriber_thread,
        level_stop,
        level_thread,
        mode: _,
        speakers: _,
        dual_channel_stop,
        dual_channel_thread,
    } = recording;

    if tail_capture_ms > 0 {
        std::thread::sleep(std::time::Duration::from_millis(tail_capture_ms));
    }

    if let Some(stream) = stream {
        close_stream_in_background(stream);
    }
    if let Some(dc_stop) = dual_channel_stop {
        dc_stop.store(true, Ordering::Relaxed);
    }
    let mut capture_error = None;
    // A call recording's capture thread sends its last audio as it exits.
    if let Some(thread) = dual_channel_thread {
        if let Err(e) = thread.join() {
            capture_error = Some(format!("Dual-channel capture thread panicked: {e:?}"));
        }
    }
    // Only now is everything captured queued: audio after this point belongs to
    // no recording. The microphone callback stops forwarding, and the writer and
    // live transcriber finish what they have. The closing stream still holds
    // senders, so wake both workers rather than leave them to their 50 ms poll.
    level_stop.store(true, Ordering::Relaxed);
    let _ = file_tx.try_send(Vec::new());
    let _ = whisper_tx.try_send(Vec::new());
    drop(file_tx);
    drop(whisper_tx);
    level_thread.thread().unpark();

    log::info!("[INFO] Waiting for worker threads to finish...");
    let joining = std::time::Instant::now();
    let writer_result = writer_thread
        .join()
        .map_err(|e| format!("Recording writer panicked: {e:?}"));
    let writer_ms = joining.elapsed().as_millis();
    let tail = match transcriber_thread.join() {
        Ok(tail) => tail,
        Err(e) => {
            capture_loss.preview_failed.store(true, Ordering::Relaxed);
            log::error!("[ERROR] Transcriber thread panicked: {:?}", e);
            None
        }
    };
    if let Err(e) = level_thread.join() {
        log::error!("[ERROR] Level thread panicked: {:?}", e);
    }
    log::info!(
        "[TIMING] teardown: writer {writer_ms}ms, live preview {}ms more",
        joining.elapsed().as_millis() - writer_ms
    );
    log::info!("[INFO] Worker threads finished.");
    let saved = match (writer_result, capture_error) {
        (Ok(Ok(())), None) => Ok(()),
        (Ok(Ok(())), Some(error)) => Err(error),
        (Ok(Err(error)), _) | (Err(error), _) => Err(error),
    };
    (saved, tail)
}
