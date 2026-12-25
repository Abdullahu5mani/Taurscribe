//! One GGUF session: section cuts, the Granite minimum, and the decode.
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// One loaded GGUF model with its inference session.
pub struct GgufAsr {
    session: transcribe_cpp::Session,
    backend: String,
    minimum_samples: usize,
    /// Longest section one run gets, below the model's own limit (`section_limit`).
    section_samples: Option<usize>,
    /// Cohere Transcribe 2 sometimes loops on a stretch of audio (`run_guarded`).
    loop_guard: bool,
}

impl GgufAsr {
    pub fn load(path: &Path) -> Result<Self, String> {
        Self::load_on(path, transcribe_cpp::Backend::Auto)
    }

    /// Load on a specific backend (`Auto` picks the best compiled-in device).
    pub fn load_on(path: &Path, backend: transcribe_cpp::Backend) -> Result<Self, String> {
        Self::load_with(
            path,
            &transcribe_cpp::ModelOptions {
                backend,
                ..Default::default()
            },
        )
    }

    /// Load with explicit transcribe.cpp options (e.g. a specific GPU device).
    pub fn load_with(path: &Path, options: &transcribe_cpp::ModelOptions) -> Result<Self, String> {
        crate::app::memory::with_platform_pool(|| {
            let model =
                transcribe_cpp::Model::load_with(path, options).map_err(|e| format!("load {}: {e}", path.display()))?;
            let backend = model.backend();
            // Granite CTC repeatedly halves the encoder sequence. Very short file
            // tails otherwise produce zero frames and report a misleading status 4.
            let minimum_samples = if model.arch() == "granite_speech5_ctc" {
                16_000
            } else {
                0
            };
            let section_samples = section_limit(&model.arch());
            let loop_guard = model.arch() == COHERE_V2_ARCH;
            let session = model.session().map_err(|e| format!("session: {e}"))?;
            Ok(Self {
                session,
                backend,
                minimum_samples,
                section_samples,
                loop_guard,
            })
        })
    }

    /// Transcribe 16 kHz mono PCM.
    pub fn transcribe(&mut self, pcm: &[f32]) -> Result<String, String> {
        crate::app::memory::with_platform_pool(|| {
            let max_samples = self.max_samples();
            recover_decode_limits(pcm, max_samples, &mut |_origin, audio| {
                run_with_minimum_audio(audio, self.minimum_samples, &mut |input| {
                    run_guarded(&mut self.session, self.loop_guard, input, &|| false)
                        .map(|out| out.text.trim().to_string())
                })
            })
            .map_err(|e| format!("transcribe: {e}"))
        })
    }

    pub fn transcribe_timed_cancellable(
        &mut self,
        pcm: &[f32],
        cancel: &Arc<AtomicBool>,
    ) -> Result<crate::meetings::meeting_transcript::TimedTranscript, String> {
        crate::meetings::meeting_job::check(cancel)?;
        let watch = crate::meetings::meeting_job::NativeCancelWatch::new(cancel.clone());
        self.session.set_cancel_token(&watch.token);
        let result = self.transcribe_timed_inner(pcm, &|| cancel.load(Ordering::Relaxed));
        self.session.clear_cancel_token();
        crate::meetings::meeting_job::check(cancel)?;
        result
    }

    pub fn transcribe_timed(
        &mut self,
        pcm: &[f32],
    ) -> Result<crate::meetings::meeting_transcript::TimedTranscript, String> {
        self.transcribe_timed_inner(pcm, &|| false)
    }

    fn transcribe_timed_inner(
        &mut self,
        pcm: &[f32],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<crate::meetings::meeting_transcript::TimedTranscript, String> {
        crate::app::memory::with_platform_pool(|| {
            use crate::meetings::meeting_transcript::{TimedText, TimedTranscript};
            let max_samples = self.max_samples();
            let mut units = Vec::new();
            let text = recover_decode_limits(pcm, max_samples, &mut |origin, audio| {
                let offset = origin / 16;
                let duration = audio.len() as u64 / 16;
                run_with_minimum_audio(audio, self.minimum_samples, &mut |input| {
                    let out = run_guarded(&mut self.session, self.loop_guard, input, cancelled)?;
                    let rows: Vec<_> = if out.timestamp_kind == transcribe_cpp::TimestampKind::None {
                        Vec::new()
                    } else if !out.words.is_empty() {
                        out.words.into_iter().map(|w| (w.t0_ms, w.t1_ms, w.text)).collect()
                    } else {
                        out.segments.into_iter().map(|w| (w.t0_ms, w.t1_ms, w.text)).collect()
                    };
                    for (start, end, text) in rows {
                        if start >= 0 && end > start && end as u64 <= duration {
                            units.push(TimedText {
                                start_ms: offset as u64 + start as u64,
                                end_ms: offset as u64 + end as u64,
                                text,
                            });
                        }
                    }
                    Ok(out.text.trim().to_string())
                })
            })
            .map_err(|e| format!("transcribe: {e}"))?;
            let mut result = TimedTranscript { text, units };
            if !result.covers_text() {
                result.units.clear();
            }
            Ok(result)
        })
    }

    /// Transcribe, aborting mid-run once `cancel` is set. transcribe.cpp polls its
    /// own token between decode steps; a watcher thread mirrors `cancel` into it.
    /// Granite also checks it between its internal audio windows, so a short
    /// run always completes.
    pub fn transcribe_cancellable(&mut self, pcm: &[f32], cancel: &Arc<AtomicBool>) -> Result<String, String> {
        if cancel.load(Ordering::Relaxed) {
            return Err("Transcription cancelled".to_string());
        }
        let token = transcribe_cpp::CancelToken::new();
        self.session.set_cancel_token(&token);
        let done = Arc::new(AtomicBool::new(false));
        let watcher = {
            let (token, done, cancel) = (token.clone(), done.clone(), cancel.clone());
            std::thread::spawn(move || {
                while !done.load(Ordering::Relaxed) {
                    if cancel.load(Ordering::Relaxed) {
                        token.cancel();
                        return;
                    }
                    // Parked, so finishing wakes it rather than waiting out the
                    // poll; short, so Stop ends a keep-ready run quickly.
                    std::thread::park_timeout(std::time::Duration::from_millis(10));
                }
            })
        };
        let max_samples = self.max_samples();
        let result = recover_decode_limits(pcm, max_samples, &mut |_origin, audio| {
            if cancel.load(Ordering::Relaxed) {
                return Err(transcribe_cpp::Error::Aborted {
                    message: "Cancelled".into(),
                    partial: None,
                });
            }
            run_with_minimum_audio(audio, self.minimum_samples, &mut |input| {
                run_guarded(&mut self.session, self.loop_guard, input, &|| {
                    cancel.load(Ordering::Relaxed)
                })
                .map(|out| out.text.trim().to_string())
            })
        });
        done.store(true, Ordering::Relaxed);
        watcher.thread().unpark();
        let _ = watcher.join();
        self.session.clear_cancel_token();
        match result {
            Ok(text) => Ok(text),
            Err(transcribe_cpp::Error::Aborted { .. }) => Err("Transcription cancelled".to_string()),
            Err(e) => Err(format!("transcribe: {e}")),
        }
    }

    /// The longest audio one run gets: the model's own limit, or a shorter
    /// one for models that lose speech on long input (`section_limit`).
    fn max_samples(&self) -> Option<usize> {
        let model = self
            .session
            .limits()
            .ok()
            .and_then(|l| (l.effective_max_audio_ms > 0).then_some(l.effective_max_audio_ms as usize * 16));
        match (model, self.section_samples) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Device transcribe.cpp chose (e.g. "MTL0", "CUDA0", "Vulkan0", "CPU").
    pub fn backend(&self) -> &str {
        &self.backend
    }
}

/// The longest section a model architecture handles reliably in one run, in
/// samples, when that is shorter than the model's own limit. No current model
/// needs one: Cohere Transcribe 2 cuts long audio at 35 s itself. (Parakeet
/// TDT needed 30 s sections; it lost whole sentences from longer input.)
fn section_limit(_arch: &str) -> Option<usize> {
    None
}

/// `Model::arch()` of Cohere Transcribe 2 (nano and 2B).
const COHERE_V2_ARCH: &str = "cohere_v2";

/// One run, with the Cohere loop guard when `guard` is set. Cohere Transcribe 2
/// Nano sometimes repeats one word or phrase hundreds of times on a stretch of
/// audio ("M M M ..."). It is deterministic (Cohere's reference code does the
/// same), and the clean transcript style decodes that audio normally, so a
/// looping verbatim run is retried once in clean style.
fn run_guarded(
    session: &mut transcribe_cpp::Session,
    guard: bool,
    pcm: &[f32],
    cancelled: &dyn Fn() -> bool,
) -> Result<transcribe_cpp::Transcript, transcribe_cpp::Error> {
    if !guard {
        return session.run(pcm, &transcribe_cpp::RunOptions::default());
    }
    let (result, note) = loop_guard(
        &mut |style| {
            session.run(
                pcm,
                &transcribe_cpp::RunOptions {
                    transcript_style: style,
                    ..Default::default()
                },
            )
        },
        cancelled,
    );
    if let Some(note) = note {
        log::warn!(
            "[COHERE] loop guard: retried in clean style ({note}, {:.1}s of audio)",
            pcm.len() as f32 / 16_000.0
        );
    }
    result
}

/// Run in the default (verbatim) style; when that loops or stops at the decode
/// cap, run once more in clean style. If both loop, keep the one with fewer
/// repeated words and collapse each loop to one copy. If both fail, the first
/// error is returned so `recover_decode_limits` can retry shorter sections. A
/// cancelled run is never retried. Returns a note for the log when it retried.
fn loop_guard(
    run: &mut dyn FnMut(transcribe_cpp::TranscriptStyle) -> Result<transcribe_cpp::Transcript, transcribe_cpp::Error>,
    cancelled: &dyn Fn() -> bool,
) -> (
    Result<transcribe_cpp::Transcript, transcribe_cpp::Error>,
    Option<String>,
) {
    use transcribe_cpp::{Error, TranscriptStyle};
    let first = run(TranscriptStyle::Default);
    let reason = match &first {
        Ok(out) => match loop_excess(&out.text) {
            0 => return (first, None),
            n => format!("verbatim looped, {n} repeated words"),
        },
        Err(Error::OutputRepetition { .. }) => "verbatim stopped repeating".to_string(),
        Err(Error::OutputTruncated { .. }) => "verbatim hit the decode cap".to_string(),
        Err(_) => return (first, None),
    };
    if cancelled() {
        // Stop wins over a looping transcript.
        let cancel = Error::Aborted {
            message: "Cancelled".into(),
            partial: None,
        };
        return (Err(cancel), None);
    }
    let retry = run(TranscriptStyle::Clean);
    let (result, outcome) = match (first, retry) {
        (_, Err(cancel @ Error::Aborted { .. })) => (Err(cancel), "cancelled"),
        (first, Ok(clean)) if loop_excess(&clean.text) == 0 => {
            drop(first);
            (Ok(clean), "clean is fine")
        }
        (Ok(verbatim), Ok(clean)) => {
            let better = if loop_excess(&clean.text) < loop_excess(&verbatim.text) {
                clean
            } else {
                verbatim
            };
            (Ok(collapse_transcript(better)), "both looped, collapsed")
        }
        (Ok(only), Err(_)) | (Err(_), Ok(only)) => (Ok(collapse_transcript(only)), "one run failed, collapsed"),
        (Err(first), Err(_)) => (Err(first), "clean failed too"),
    };
    (result, Some(format!("{reason}; {outcome}")))
}

/// The text with its loops collapsed. Word times no longer match it, so they
/// are dropped.
fn collapse_transcript(mut out: transcribe_cpp::Transcript) -> transcribe_cpp::Transcript {
    if loop_excess(&out.text) > 0 {
        out.text = collapse_loops(&out.text);
        out.words.clear();
        out.segments.clear();
    }
    out
}

/// Fewest back-to-back copies that count as a loop: one word 6 times, or a
/// 2-4 word phrase 5 times. Ordinary speech repeats ("go go", "very very",
/// "no no no no no") stay below that.
fn loop_threshold(unit: usize) -> usize {
    if unit == 1 {
        6
    } else {
        5
    }
}

/// A word compared case-insensitively without punctuation.
fn loop_key(word: &str) -> String {
    let key: String = word
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    if key.is_empty() {
        word.to_string()
    } else {
        key
    }
}

/// The words as runs `(start, unit, copies)`: a loop is `unit` words repeated
/// `copies` times, any other word is `(i, 1, 1)`. The shortest unit wins.
fn scan_loops(words: &[&str]) -> Vec<(usize, usize, usize)> {
    let keys: Vec<String> = words.iter().map(|w| loop_key(w)).collect();
    let mut runs = Vec::new();
    let mut i = 0;
    'words: while i < keys.len() {
        for unit in 1..=4 {
            let mut copies = 1;
            while i + (copies + 1) * unit <= keys.len()
                && keys[i + copies * unit..i + (copies + 1) * unit] == keys[i..i + unit]
            {
                copies += 1;
            }
            if copies >= loop_threshold(unit) {
                runs.push((i, unit, copies));
                i += copies * unit;
                continue 'words;
            }
        }
        runs.push((i, 1, 1));
        i += 1;
    }
    runs
}

/// Words a loop adds beyond its first copy; 0 means the text has no loop.
fn loop_excess(text: &str) -> usize {
    let words: Vec<&str> = text.split_whitespace().collect();
    scan_loops(&words)
        .into_iter()
        .map(|(_, unit, copies)| (copies - 1) * unit)
        .sum()
}

/// The text with each loop cut to its first copy; everything else unchanged.
fn collapse_loops(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    scan_loops(&words)
        .into_iter()
        .flat_map(|(start, unit, _)| words[start..start + unit].iter().copied())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Add silence only when an encoder cannot represent a short nonempty clip.
/// All original speech samples stay unchanged; empty input remains empty.
fn run_with_minimum_audio(
    pcm: &[f32],
    minimum: usize,
    run: &mut impl FnMut(&[f32]) -> Result<String, transcribe_cpp::Error>,
) -> Result<String, transcribe_cpp::Error> {
    if pcm.is_empty() {
        return Ok(String::new());
    }
    if pcm.len() >= minimum {
        return run(pcm);
    }
    let mut padded = pcm.to_vec();
    padded.resize(minimum, 0.0);
    run(&padded)
}

/// A failed decode is incomplete by contract. Retry all its audio, never its
/// partial text. This shared path covers files, live speech, and meeting turns.
fn recover_decode_limits(
    pcm: &[f32],
    max_samples: Option<usize>,
    run: &mut impl FnMut(usize, &[f32]) -> Result<String, transcribe_cpp::Error>,
) -> Result<String, transcribe_cpp::Error> {
    recover_from(pcm, 0, max_samples, run)
}

fn recover_from(
    pcm: &[f32],
    origin: usize,
    max_samples: Option<usize>,
    run: &mut impl FnMut(usize, &[f32]) -> Result<String, transcribe_cpp::Error>,
) -> Result<String, transcribe_cpp::Error> {
    const MIN_SECTION: usize = 16_000 * 2;
    let over_input_limit = max_samples.is_some_and(|max| max > 0 && pcm.len() > max);
    if !over_input_limit {
        match run(origin, pcm) {
            Ok(text) => return Ok(text),
            Err(
                error @ (transcribe_cpp::Error::OutputTruncated { .. }
                | transcribe_cpp::Error::OutputRepetition { .. }
                | transcribe_cpp::Error::InputTooLong(_)),
            ) => {
                if pcm.len() < MIN_SECTION * 2 {
                    return Err(transcribe_cpp::Error::InputTooLong(format!(
                        "The speech model still reached its decode limit on a short section after retrying. The recording/file has not been marked complete; try another speech model. ({error})"
                    )));
                }
                log::warn!(
                    "[ASR] Decode limit on {:.1}s; retrying shorter sections",
                    pcm.len() as f32 / 16_000.0
                );
            }
            Err(transcribe_cpp::Error::ModelLoad(message))
                if message.starts_with("run:") && message.contains("status 4") =>
            {
                if pcm.len() < MIN_SECTION * 2 {
                    return Err(transcribe_cpp::Error::ModelLoad(format!(
                        "The loaded speech model could not process this audio, even in a short section. Try reloading the model or another compute device. The file has not been saved as complete. ({message})"
                    )));
                }
                log::warn!(
                    "[ASR] Inference graph failed on {:.1}s; retrying all audio in shorter sections: {message}",
                    pcm.len() as f32 / 16_000.0
                );
            }
            Err(other) => return Err(other),
        }
    } else if pcm.len() < MIN_SECTION * 2 {
        // Still let the engine return its precise error for an unusually tiny limit.
        return run(origin, pcm);
    }
    // Search around the midpoint for quiet audio, reducing cuts through words.
    let midpoint = pcm.len() / 2;
    let start = (midpoint - pcm.len() / 8).max(MIN_SECTION);
    let end = (midpoint + pcm.len() / 8).min(pcm.len() - MIN_SECTION);
    let mut cut = midpoint;
    let mut quietest = f32::INFINITY;
    for at in (start..end).step_by(320) {
        let energy: f32 = pcm[at..(at + 320).min(pcm.len())]
            .iter()
            .map(|sample| sample * sample)
            .sum();
        if energy < quietest {
            quietest = energy;
            cut = at;
        }
    }
    let first = recover_from(&pcm[..cut], origin, max_samples, run)?;
    let second = recover_from(&pcm[cut..], origin + cut, max_samples, run)?;
    Ok([first, second]
        .into_iter()
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECTION: usize = 30 * 16_000;

    #[test]
    fn no_current_model_needs_a_section_limit() {
        assert_eq!(section_limit("cohere_v2"), None);
        assert_eq!(section_limit("granite_speech5_ctc"), None);
    }

    #[test]
    fn a_section_limit_cuts_long_audio_at_quiet_points() {
        // A 2-minute recording over the limit is cut into sections of at most
        // 30 s, at quiet points, and every sample is transcribed once.
        let mut pcm = vec![0.1f32; 120 * 16_000];
        for gap in [25, 50, 80, 105] {
            pcm[gap * 16_000..gap * 16_000 + 3200].fill(0.0);
        }
        let mut sections = Vec::new();
        recover_decode_limits(&pcm, Some(SECTION), &mut |_origin, audio| {
            sections.push(audio.len());
            Ok(String::new())
        })
        .unwrap();
        assert!(sections.iter().all(|&n| n <= SECTION), "{sections:?}");
        assert_eq!(sections.iter().sum::<usize>(), pcm.len());
    }

    #[test]
    fn sections_are_cut_inside_a_pause_and_joined_in_order() {
        // A minute of continuous sound with one 0.2 s pause at 33 s, away from
        // the midpoint: the first cut lands in the pause, not through a word.
        let rate = 16_000;
        let mut pcm: Vec<f32> = (0..60 * rate).map(|i| (i as f32 * 0.05).sin() * 0.3).collect();
        let pause = 33 * rate..33 * rate + 3200;
        pcm[pause.clone()].fill(0.0);
        let mut starts = Vec::new();
        let mut sections = 0;
        let text = recover_decode_limits(&pcm, Some(SECTION), &mut |origin, audio| {
            starts.push(origin);
            assert!(audio.len() <= 30 * rate);
            sections += 1;
            Ok(format!("s{}", sections))
        })
        .unwrap();
        // Every section in order, and one boundary inside the pause.
        assert_eq!(
            text,
            (1..=sections).map(|n| format!("s{n}")).collect::<Vec<_>>().join(" ")
        );
        assert!(starts.windows(2).all(|w| w[0] < w[1]), "{starts:?}");
        assert!(starts.iter().any(|s| pause.contains(s)), "{starts:?}");
        // Audio under the limit is one section, untouched.
        let short = &pcm[..29 * rate];
        let mut calls = 0;
        recover_decode_limits(short, Some(SECTION), &mut |_origin, audio| {
            calls += 1;
            assert_eq!(audio.len(), short.len());
            Ok(String::new())
        })
        .unwrap();
        assert_eq!(calls, 1);
    }

    #[test]
    fn loops_are_found_but_ordinary_repeats_are_not() {
        let m_loop = vec!["M"; 430].join(" ");
        assert_eq!(loop_excess(&format!("So the {m_loop} remote.")), 429);
        assert_eq!(loop_excess("yeah yeah, Yeah. YEAH yeah yeah!"), 5);
        assert_eq!(loop_excess("you know you know you know you know you know"), 8);
        assert_eq!(loop_excess("a b c a b c a b c a b c a b c end"), 12);
        assert_eq!(loop_excess("w x y z w x y z w x y z w x y z w x y z"), 16);
        for normal in [
            "go go go",
            "it is very very good",
            "no no no no no",
            "you know you know you know you know",
            "that that that that that is it",
            "one two three four five one two three four five one two three four five one two three four five one two three four five",
            "",
        ] {
            assert_eq!(loop_excess(normal), 0, "{normal}");
        }
    }

    #[test]
    fn collapse_keeps_one_copy_and_leaves_the_rest_alone() {
        let m_loop = vec!["M"; 430].join(" ");
        assert_eq!(collapse_loops(&format!("So the {m_loop} remote.")), "So the M remote.");
        assert_eq!(
            collapse_loops("Okay, you know, you know, you know, you know, you know, right? Go go."),
            "Okay, you know, right? Go go."
        );
        assert_eq!(collapse_loops("very very good"), "very very good");
        // Two loops in one text, each cut on its own.
        assert_eq!(collapse_loops("a a a a a a b c b c b c b c b c d"), "a b c d");
    }

    fn transcript(text: &str) -> transcribe_cpp::Transcript {
        transcribe_cpp::Transcript {
            text: text.into(),
            ..Default::default()
        }
    }

    #[test]
    fn guard_retries_a_loop_once_in_clean_style() {
        use transcribe_cpp::TranscriptStyle;
        let looped = format!("the {}", vec!["M"; 50].join(" "));
        let mut styles = Vec::new();
        let (result, note) = loop_guard(
            &mut |style| {
                styles.push(style);
                Ok(transcript(if style == TranscriptStyle::Clean {
                    "the mouse"
                } else {
                    &looped
                }))
            },
            &|| false,
        );
        assert_eq!(result.unwrap().text, "the mouse");
        assert_eq!(styles, [TranscriptStyle::Default, TranscriptStyle::Clean]);
        assert!(note.unwrap().contains("clean is fine"));
        // Normal text runs once, untouched.
        let mut calls = 0;
        let (result, note) = loop_guard(
            &mut |_| {
                calls += 1;
                Ok(transcript("go go, it is very very good"))
            },
            &|| false,
        );
        assert_eq!(result.unwrap().text, "go go, it is very very good");
        assert_eq!(calls, 1);
        assert!(note.is_none());
    }

    #[test]
    fn guard_keeps_the_better_run_collapsed_when_both_loop() {
        use transcribe_cpp::TranscriptStyle;
        let (result, _) = loop_guard(
            &mut |style| {
                Ok(transcript(if style == TranscriptStyle::Clean {
                    "x x x x x x x x x x x x end"
                } else {
                    "y y y y y y y y y y y y y y y y y y y y end"
                }))
            },
            &|| false,
        );
        assert_eq!(result.unwrap().text, "x end");
        // The decode cap, then a clean run that still loops: the clean run, collapsed.
        let (result, _) = loop_guard(
            &mut |style| {
                if style == TranscriptStyle::Clean {
                    Ok(transcript("ok ok ok ok ok ok ok fine"))
                } else {
                    Err(transcribe_cpp::Error::OutputTruncated {
                        message: "cap".into(),
                        partial: None,
                    })
                }
            },
            &|| false,
        );
        assert_eq!(result.unwrap().text, "ok fine");
    }

    #[test]
    fn guard_never_retries_a_cancelled_run_and_returns_the_first_failure() {
        use transcribe_cpp::Error;
        let mut calls = 0;
        let (result, _) = loop_guard(
            &mut |_| {
                calls += 1;
                Err(Error::Aborted {
                    message: "cancel".into(),
                    partial: None,
                })
            },
            &|| false,
        );
        assert!(matches!(result, Err(Error::Aborted { .. })));
        assert_eq!(calls, 1);
        // Cancelled after a looping run: no retry, and the caller sees cancel.
        let mut calls = 0;
        let (result, note) = loop_guard(
            &mut |_| {
                calls += 1;
                Ok(transcript(&vec!["M"; 20].join(" ")))
            },
            &|| true,
        );
        assert!(matches!(result, Err(Error::Aborted { .. })));
        assert_eq!(calls, 1);
        assert!(note.is_none());
        // A cancel that lands during the retry wins over the looping text.
        let (result, _) = loop_guard(
            &mut |style| {
                if style == transcribe_cpp::TranscriptStyle::Clean {
                    Err(Error::Aborted {
                        message: "cancel".into(),
                        partial: None,
                    })
                } else {
                    Ok(transcript(&vec!["M"; 20].join(" ")))
                }
            },
            &|| false,
        );
        assert!(matches!(result, Err(Error::Aborted { .. })));
        // Both styles hit the cap: the first error, so shorter sections are tried.
        let (result, _) = loop_guard(
            &mut |style| {
                Err(Error::OutputTruncated {
                    message: format!("{style:?}"),
                    partial: None,
                })
            },
            &|| false,
        );
        match result {
            Err(Error::OutputTruncated { message, .. }) => assert_eq!(message, "Default"),
            other => panic!("{other:?}"),
        }
    }
}

#[cfg(test)]
mod decode_limit_tests {
    use super::super::gguf_in;
    use super::*;
    use std::path::Path;
    /// Uses a real model but injects the first status-18 result, making the
    /// recovery reproducible without depending on nondeterministic hallucination.
    #[test]
    #[ignore = "requires installed Granite model and a GPU"]
    fn native_decode_limit_recovery_preserves_fixture_transcript() {
        let model_path = gguf_in(&crate::app::utils::get_models_dir().unwrap().join("granite-speech-5-nc"))
            .expect("Granite model required");
        let mut engine = GgufAsr::load(&model_path).unwrap();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../taurscribe-runtime/samples/jfk.wav");
        let (audio, rate) = crate::audio::audio_decode::decode_audio_mono_f32(&fixture).unwrap();
        let audio = crate::audio::audio_preprocess::resample_mono_to_16k(&audio, rate).unwrap();
        let baseline = engine.transcribe(&audio).unwrap();
        let mut first = true;
        let recovered = recover_decode_limits(&audio, None, &mut |_origin, part| {
            if first {
                first = false;
                return Err(transcribe_cpp::Error::OutputTruncated {
                    message: "injected status 18".into(),
                    partial: None,
                });
            }
            engine
                .session
                .run(part, &transcribe_cpp::RunOptions::default())
                .map(|out| out.text.trim().to_string())
        })
        .unwrap();
        let normalize = |text: &str| {
            text.to_lowercase()
                .split(|c: char| !c.is_alphanumeric())
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            normalize(&recovered),
            normalize(&baseline),
            "shorter retries changed the fixed-fixture transcript"
        );
        println!(
            "NATIVE_RECOVERY backend={} baseline={} recovered={}",
            engine.backend(),
            baseline,
            recovered
        );
    }

    /// TS3003a_421 is the AMI minute on which Cohere Nano wrote "M M M ..."
    /// 430 times in verbatim style.
    #[test]
    #[ignore = "requires the Cohere Transcribe 2 Nano GGUF and the AMI eval clip on the external SSD"]
    fn cohere_nano_loop_guard_on_a_looping_meeting_minute() {
        let model = Path::new(
            "/Volumes/ExternalSSD/TaurscribeData/models/cohere-transcribe-2.0-nano/cohere-transcribe-2.0-nano-Q8_0.gguf",
        );
        let clip = Path::new("/Volumes/ExternalSSD/TaurscribeData/cohere2-eval/set/ami/TS3003a_421.wav");
        let mut engine = GgufAsr::load(model).unwrap();
        assert!(engine.loop_guard, "cohere_v2 arch turns the guard on");
        let mut reader = hound::WavReader::open(clip).unwrap();
        let spec = reader.spec();
        assert_eq!((spec.sample_rate, spec.channels), (16_000, 1));
        let audio: Vec<f32> = match spec.sample_format {
            hound::SampleFormat::Float => reader.samples::<f32>().map(Result::unwrap).collect(),
            hound::SampleFormat::Int => {
                let scale = (1_i64 << (spec.bits_per_sample - 1)) as f32;
                reader.samples::<i32>().map(|s| s.unwrap() as f32 / scale).collect()
            }
        };
        let text = engine.transcribe(&audio).unwrap();
        println!("COHERE_NANO backend={} text={text}", engine.backend());
        assert_eq!(loop_excess(&text), 0, "{text}");
        assert!(text.to_lowercase().contains("mouse"), "{text}");
        let timed = engine
            .transcribe_timed_cancellable(&audio, &Arc::new(AtomicBool::new(false)))
            .unwrap();
        assert_eq!(loop_excess(&timed.text), 0, "{}", timed.text);
        let cancellable = engine
            .transcribe_cancellable(&audio, &Arc::new(AtomicBool::new(false)))
            .unwrap();
        assert_eq!(loop_excess(&cancellable), 0, "{cancellable}");
    }

    #[test]
    #[ignore = "requires installed Granite model; reproduces status 4 then tests the repair"]
    fn native_short_tail_no_longer_fails_after_model_load() {
        let path = gguf_in(&crate::app::utils::get_models_dir().unwrap().join("granite-speech-5-nc"))
            .expect("Granite model required");
        let mut engine = GgufAsr::load(&path).unwrap();
        let clip: Vec<f32> = (0..800).map(|i| (i as f32 * 0.1).sin() * 0.01).collect();
        let failure = engine.session.run(&clip, &Default::default()).unwrap_err();
        assert!(failure.to_string().contains("status 4"), "{failure}");
        for length in [160, 800, 1600, 3200] {
            let clip: Vec<f32> = (0..length).map(|i| (i as f32 * 0.1).sin() * 0.01).collect();
            engine.transcribe(&clip).unwrap();
            engine
                .transcribe_cancellable(&clip, &Arc::new(AtomicBool::new(false)))
                .unwrap();
        }
        println!("NATIVE_SHORT_TAIL backend={} repaired all lengths", engine.backend());
    }

    #[test]
    fn tiny_input_preserves_speech_and_only_pads_silence() {
        let original = vec![0.25; 800];
        let text = run_with_minimum_audio(&original, 16_000, &mut |part| {
            assert_eq!(&part[..800], original.as_slice());
            assert_eq!(part.len(), 16_000);
            assert!(part[800..].iter().all(|sample| *sample == 0.0));
            Ok("short speech".into())
        })
        .unwrap();
        assert_eq!(text, "short speech");
        assert_eq!(
            run_with_minimum_audio(&[], 16_000, &mut |_| panic!("empty audio must not run")).unwrap(),
            ""
        );
    }

    #[test]
    fn inference_status_four_recovers_every_sample_but_load_errors_do_not_retry() {
        let audio: Vec<f32> = (0..160_000).map(|i| i as f32).collect();
        let mut recovered = Vec::new();
        recover_decode_limits(&audio, None, &mut |_origin, part| {
            if part.len() > 64_000 {
                Err(transcribe_cpp::Error::ModelLoad(
                    "run: gguf load error (status 4)".into(),
                ))
            } else {
                recovered.extend_from_slice(part);
                Ok("speech".into())
            }
        })
        .unwrap();
        assert_eq!(recovered, audio);
        let mut calls = 0;
        let result = recover_decode_limits(&audio, None, &mut |_origin, _| {
            calls += 1;
            Err(transcribe_cpp::Error::ModelLoad(
                "load model: gguf load error (status 4)".into(),
            ))
        });
        assert!(result.is_err());
        assert_eq!(calls, 1);
        let result = recover_decode_limits(&audio, None, &mut |_origin, _| {
            Err(transcribe_cpp::Error::ModelLoad(
                "run: gguf load error (status 4)".into(),
            ))
        });
        assert!(result.unwrap_err().to_string().contains("not been saved as complete"));
    }

    #[test]
    fn truncated_file_or_meeting_turn_retries_every_sample_in_order() {
        let audio = (0..16_000 * 25).map(|i| i as f32).collect::<Vec<_>>();
        let mut successful = Vec::new();
        let mut failures = 0;
        let mut sections = 0;
        let text = recover_decode_limits(&audio, None, &mut |_origin, part| {
            if part.len() > 16_000 * 5 {
                failures += 1;
                Err(transcribe_cpp::Error::OutputTruncated {
                    message: "status 18".into(),
                    partial: Some(Box::new(transcribe_cpp::Transcript {
                        text: "incomplete partial must be discarded".into(),
                        ..Default::default()
                    })),
                })
            } else {
                sections += 1;
                successful.extend_from_slice(part);
                Ok(format!("{}", part[0]))
            }
        })
        .unwrap();
        assert!(failures > 1);
        assert_eq!(successful, audio);
        assert_eq!(text.split_whitespace().count(), sections);
        assert!(text.starts_with('0'));
        assert!(!text.contains("incomplete"));
    }
    #[test]
    fn declared_input_limit_avoids_an_oversized_run() {
        let mut samples = 0;
        recover_decode_limits(&vec![0.0; 160_000], Some(64_000), &mut |_origin, part| {
            assert!(part.len() <= 64_000);
            samples += part.len();
            Ok("speech".into())
        })
        .unwrap();
        assert_eq!(samples, 160_000);
    }
    #[test]
    fn cancellation_and_non_limit_failures_do_not_retry_or_return_partial_success() {
        for cancelled in [false, true] {
            let mut calls = 0;
            let result = recover_decode_limits(&vec![0.0; 160_000], None, &mut |_origin, _| {
                calls += 1;
                if calls == 1 {
                    return Err(transcribe_cpp::Error::InputTooLong("cap".into()));
                }
                if calls == 2 {
                    return Ok("first half".into());
                }
                if cancelled {
                    Err(transcribe_cpp::Error::Aborted {
                        message: "cancel".into(),
                        partial: None,
                    })
                } else {
                    Err(transcribe_cpp::Error::Backend("device failed".into()))
                }
            });
            assert!(result.is_err());
            assert_eq!(calls, 3);
        }
    }
    #[test]
    fn pathological_output_is_bounded_and_never_saved_as_complete() {
        let mut calls = 0;
        let result = recover_decode_limits(&vec![0.0; 160_000], None, &mut |_origin, _| {
            calls += 1;
            Err(transcribe_cpp::Error::OutputTruncated {
                message: "cap".into(),
                partial: None,
            })
        });
        assert!(result.unwrap_err().to_string().contains("not been marked complete"));
        assert!(calls <= 4);
    }
}
