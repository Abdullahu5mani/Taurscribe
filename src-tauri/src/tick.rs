//! Tick, Taurscribe's word-timing model: a ~1 MB ONNX model bundled in the app.
//!
//! Given a transcript turn (its words and the turn's start/end), it moves each
//! word's estimated start and end onto the recording. It mirrors the reference
//! implementation in `scripts/aligner/refine.py` and `common.py`, where the model
//! is trained (LibriSpeech + Montreal Forced Aligner alignments, CC BY 4.0):
//!
//! 1. Coarse: the model's speech head, run over the whole turn, turns the
//!    proportional-by-characters estimate into proportional-by-speech, so pauses
//!    get no words.
//! 2. Fine: one 2.56 s window per boundary (turn start, between words, turn
//!    end), centred on the current estimate, scores where word k-1 ends and
//!    word k starts at 10 ms resolution, with the neighbouring words' letters
//!    as context.
//! 3. Decode: a monotonic Viterbi pass picks the best ordered starts and ends
//!    for the whole turn, so words never overlap or leave the turn.
//!    In turns over 10 s the first pass mixes five windows per boundary, up to
//!    2.56 s either side.
//! 4. Steps 2-3 run twice more, with one window centred on the previous result.
use rustfft::{num_complex::Complex, Fft, FftPlanner};
use std::sync::Arc;

pub const SAMPLE_RATE: i64 = 16_000;
const HOP: i64 = 160; // 10 ms
const WIN: usize = 400;
const NFFT: usize = 512;
const NMEL: usize = 64;
const FMIN: f64 = 20.0;
const FMAX: f64 = 7600.0;
const T: usize = 256;
const CENTER: i64 = (T / 2) as i64;
const CHARS: usize = 20;
const CTX: usize = 4;
const MIN_WORD: i64 = 2;
const BAND: i64 = 600;
const FLOOR: f64 = 0.05;
const BATCH: usize = 32;
const PASSES: usize = 3;
/// The first pass scores each boundary with windows at these offsets (frames)
/// from its estimate, so estimates seconds off in a long turn still reach it.
const FIRST_OFFSETS: [i64; 5] = [-(T as i64), -(T as i64) / 2, 0, T as i64 / 2, T as i64];
/// Turns up to this many frames (10 s) start from estimates close enough for one window.
const SHORT_TURN: i64 = 1000;
/// Turns longer than this (60 s) can drift further: their wide search reaches about 7.7 s.
const LONG_TURN: i64 = 6000;
const LONG_OFFSETS: [i64; 9] = [-768, -512, -256, -128, 0, 128, 256, 512, 768];
/// Rounds of re-guessing runs of words the model could not see (see `refine_turn`).
const RESCUES: usize = 2;

static MODEL: &[u8] = include_bytes!("../models/tick.onnx");

/// Size of the bundled model, for the UI.
pub const MODEL_BYTES: usize = MODEL.len();

/// 16 kHz mono audio, read by absolute sample index; out-of-range samples are 0.
pub trait Audio {
    fn read(&mut self, start: i64, out: &mut [f32]) -> Result<(), String>;
}

impl Audio for &[f32] {
    fn read(&mut self, start: i64, out: &mut [f32]) -> Result<(), String> {
        out.fill(0.0);
        let len = self.len() as i64;
        let (a, b) = (start.max(0), (start + out.len() as i64).min(len));
        if b > a {
            out[(a - start) as usize..(b - start) as usize].copy_from_slice(&self[a as usize..b as usize]);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RefinedWord {
    pub start_ms: u64,
    pub end_ms: u64,
    pub refined: bool,
}

struct Features {
    fb: Vec<f32>, // NMEL x (NFFT/2+1)
    hann: Vec<f32>,
    fft: Arc<dyn Fft<f32>>,
}

impl Features {
    fn new() -> Self {
        let hz_to_mel = |f: f64| 2595.0 * (1.0 + f / 700.0).log10();
        let mel_to_hz = |m: f64| 700.0 * (10f64.powf(m / 2595.0) - 1.0);
        let (lo, hi) = (hz_to_mel(FMIN), hz_to_mel(FMAX));
        let pts: Vec<f64> = (0..NMEL + 2)
            .map(|i| mel_to_hz(lo + (hi - lo) * i as f64 / (NMEL + 1) as f64))
            .collect();
        let bins = NFFT / 2 + 1;
        let mut fb = vec![0f32; NMEL * bins];
        for m in 0..NMEL {
            let (left, centre, right) = (pts[m], pts[m + 1], pts[m + 2]);
            for k in 0..bins {
                let f = k as f64 * SAMPLE_RATE as f64 / NFFT as f64;
                if left < f && f < right {
                    let v = if f <= centre {
                        (f - left) / (centre - left)
                    } else {
                        (right - f) / (right - centre)
                    };
                    fb[m * bins + k] = (v * 2.0 / (right - left)) as f32;
                }
            }
        }
        let hann = (0..WIN)
            .map(|n| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * n as f64 / WIN as f64).cos()) as f32)
            .collect();
        Self {
            fb,
            hann,
            fft: FftPlanner::new().plan_fft_forward(NFFT),
        }
    }

    /// (T x NMEL) log-mel window whose frame CENTER is centred on `centre`.
    fn window(&self, audio: &mut dyn Audio, centre: i64, out: &mut [f32]) -> Result<(), String> {
        let first = centre - CENTER * HOP - (WIN / 2) as i64;
        let mut buf = vec![0f32; (T - 1) * HOP as usize + WIN];
        audio.read(first, &mut buf)?;
        let bins = NFFT / 2 + 1;
        let mut spec = vec![Complex::new(0f32, 0f32); NFFT];
        let mut power = vec![0f32; bins];
        for t in 0..T {
            let frame = &buf[t * HOP as usize..t * HOP as usize + WIN];
            for (i, s) in spec.iter_mut().enumerate() {
                *s = Complex::new(if i < WIN { frame[i] * self.hann[i] } else { 0.0 }, 0.0);
            }
            self.fft.process(&mut spec);
            for (p, s) in power.iter_mut().zip(&spec) {
                *p = s.re * s.re + s.im * s.im;
            }
            for m in 0..NMEL {
                let row = &self.fb[m * bins..(m + 1) * bins];
                let e: f32 = row.iter().zip(&power).map(|(w, p)| w * p).sum();
                out[t * NMEL + m] = (e + 1e-6).ln();
            }
        }
        Ok(())
    }
}

fn char_id(c: char) -> i64 {
    match c {
        'a'..='z' => 2 + (c as i64 - 'a' as i64),
        '\'' | '\u{2019}' => 28,
        '0'..='9' => 29,
        _ => 30,
    }
}

fn word_ids(word: Option<&str>, out: &mut Vec<i64>) {
    let start = out.len();
    match word {
        None => out.push(1),
        Some(w) => {
            let clean: Vec<char> = w
                .chars()
                .flat_map(char::to_lowercase)
                .filter(|c| c.is_alphanumeric() || *c == '\'' || *c == '\u{2019}')
                .collect();
            if clean.is_empty() {
                out.push(30); // punctuation-only token still fills a word slot
            }
            out.extend(clean.iter().take(CHARS).map(|&c| char_id(c)));
        }
    }
    out.resize(start + CHARS, 0);
}

/// Character ids of words k-2, k-1 | k, k+1 for boundary k of a turn.
fn context_ids(words: &[&str], k: usize, out: &mut Vec<i64>) {
    for j in [k as i64 - 2, k as i64 - 1, k as i64, k as i64 + 1] {
        word_ids((j >= 0 && (j as usize) < words.len()).then(|| words[j as usize]), out);
    }
}

/// Proportional-by-characters word starts as fractions of the turn; mirrors `seeds()` in align.rs.
fn start_fractions(words: &[&str]) -> Vec<f64> {
    let weights: Vec<f64> = words.iter().map(|w| (w.chars().count() + 1) as f64).collect();
    let total: f64 = weights.iter().sum();
    let mut at = 0.0;
    weights
        .iter()
        .map(|w| {
            let s = at;
            at += w / total;
            s
        })
        .collect()
}

struct Windows {
    end: Vec<f32>,    // n x (T+1)
    start: Vec<f32>,  // n x (T+1)
    speech: Vec<f32>, // n x T
}

/// Score of each grid frame in [lo, hi] from one window's log-probabilities.
fn window_scores(lp: &[f32], centre: i64, lo: i64, hi: i64, frames: i64) -> Vec<f64> {
    let first = centre - CENTER;
    let overlap = (frames.min(first + T as i64 - 1) - first.max(0) + 1).max(0);
    let outside = (frames + 1 - overlap).max(1);
    let null = lp[T] as f64 - (outside as f64).ln();
    (lo..=hi)
        .map(|g| {
            let t = g - first;
            if (0..T as i64).contains(&t) {
                lp[t as usize] as f64
            } else {
                null
            }
        })
        .collect()
}

/// Monotonic Viterbi: x_j in bands[j], x_j >= x_{j-1} + gaps[j]; maximises the summed scores.
fn decode(scores: &[Vec<f64>], bands: &[(i64, i64)], gaps: &[i64]) -> Option<Vec<i64>> {
    let mut best = scores[0].clone();
    let mut back: Vec<Vec<i64>> = vec![Vec::new()];
    for j in 1..scores.len() {
        let (lo, hi) = bands[j];
        let plo = bands[j - 1].0;
        // Prefix maximum of the previous variable and where it is reached.
        let mut pm = Vec::with_capacity(best.len());
        let mut arg = Vec::with_capacity(best.len());
        let (mut m, mut a) = (f64::NEG_INFINITY, 0usize);
        for (i, &v) in best.iter().enumerate() {
            if v >= m {
                m = v;
                a = i;
            }
            pm.push(m);
            arg.push(a as i64);
        }
        let mut next = Vec::with_capacity((hi - lo + 1) as usize);
        let mut bp = Vec::with_capacity((hi - lo + 1) as usize);
        for (i, g) in (lo..=hi).enumerate() {
            let idx = (g - gaps[j] - plo).min(best.len() as i64 - 1);
            if idx >= 0 {
                next.push(scores[j][i] + pm[idx as usize]);
                bp.push(arg[idx as usize]);
            } else {
                next.push(f64::NEG_INFINITY);
                bp.push(-1);
            }
        }
        best = next;
        back.push(bp);
    }
    let (mut i, top) = best.iter().enumerate().fold(
        (0, f64::NEG_INFINITY),
        |acc, (i, &v)| if v > acc.1 { (i, v) } else { acc },
    );
    if !top.is_finite() {
        return None;
    }
    let mut path = vec![0i64; scores.len()];
    for j in (0..scores.len()).rev() {
        path[j] = bands[j].0 + i as i64;
        if j > 0 {
            i = back[j][i] as usize;
        }
    }
    Some(path)
}

pub struct Refiner {
    session: ort::session::Session,
    features: Features,
    rescues: usize,
}

impl Refiner {
    pub fn load() -> Result<Self, String> {
        let threads = std::thread::available_parallelism()
            .map(|n| n.get().min(4))
            .unwrap_or(2);
        let session = crate::ort_session::session_builder()
            .map_err(|e| format!("Word timing model: {e}"))?
            .with_intra_threads(threads)
            .map_err(|e| format!("Word timing model: {e}"))?
            .commit_from_memory(MODEL)
            .map_err(|e| format!("Word timing model: {e}"))?;
        Ok(Self {
            session,
            features: Features::new(),
            rescues: RESCUES,
        })
    }

    /// Without the long-turn rescue rounds (for measuring what they change).
    #[doc(hidden)]
    pub fn without_rescue(mut self) -> Self {
        self.rescues = 0;
        self
    }

    fn run(&mut self, audio: &mut dyn Audio, s0: i64, centres: &[i64], ctxs: &[i64]) -> Result<Windows, String> {
        let n = centres.len();
        let mut w = Windows {
            end: Vec::with_capacity(n * (T + 1)),
            start: Vec::with_capacity(n * (T + 1)),
            speech: Vec::with_capacity(n * T),
        };
        for chunk in (0..n).collect::<Vec<_>>().chunks(BATCH) {
            let b = chunk.len();
            let mut mel = vec![0f32; b * T * NMEL];
            for (i, &k) in chunk.iter().enumerate() {
                self.features
                    .window(audio, s0 + centres[k] * HOP, &mut mel[i * T * NMEL..(i + 1) * T * NMEL])?;
            }
            let ctx = ctxs[chunk[0] * CTX * CHARS..(chunk[b - 1] + 1) * CTX * CHARS].to_vec();
            let mel = ort::value::Tensor::from_array((vec![b, T, NMEL], mel)).map_err(|e| e.to_string())?;
            let ctx = ort::value::Tensor::from_array((vec![b, CTX * CHARS], ctx)).map_err(|e| e.to_string())?;
            let out = self
                .session
                .run(ort::inputs!["mel" => mel, "ctx" => ctx])
                .map_err(|e| format!("Word timing model: {e}"))?;
            for (name, dst, width) in [
                ("end_logp", &mut w.end, T + 1),
                ("start_logp", &mut w.start, T + 1),
                ("speech", &mut w.speech, T),
            ] {
                let (_, data) = out[name].try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
                if data.len() != b * width || data.iter().any(|v| v.is_nan()) {
                    return Err("Word timing model returned an invalid result".into());
                }
                dst.extend_from_slice(data);
            }
        }
        Ok(w)
    }

    /// Cumulative speech weight per grid frame (`frames + 1` values) from the speech head.
    fn speech_weight(&mut self, audio: &mut dyn Audio, s0: i64, frames: i64) -> Result<Vec<f64>, String> {
        let centres: Vec<i64> = (CENTER..frames + CENTER).step_by(T).collect();
        let centres = if centres.is_empty() { vec![CENTER] } else { centres };
        let none: Vec<i64> = (0..CTX)
            .flat_map(|_| std::iter::once(1).chain(std::iter::repeat_n(0, CHARS - 1)))
            .collect();
        let ctxs: Vec<i64> = centres.iter().flat_map(|_| none.iter().copied()).collect();
        let w = self.run(audio, s0, &centres, &ctxs)?;
        let mut cum = Vec::with_capacity(frames as usize + 1);
        cum.push(0.0f64);
        for g in 0..frames as usize {
            let p = w.speech.get(g).map_or(FLOOR, |&l| 1.0 / (1.0 + (-l as f64).exp()));
            cum.push(cum[g] + FLOOR + p);
        }
        Ok(cum)
    }

    /// One decoding pass. `wide[k]` gives boundary k the five-window search instead of one
    /// window. Returns the path (start, end per word), which words the model saw in their own
    /// window, and the next window centres.
    #[allow(clippy::type_complexity)]
    fn pass(
        &mut self,
        audio: &mut dyn Audio,
        s0: i64,
        frames: i64,
        centres: &[i64],
        ctxs: &[i64],
        wide: &[bool],
    ) -> Result<Option<(Vec<i64>, Vec<bool>, Vec<i64>)>, String> {
        let n = centres.len() - 1;
        let offsets = |k: usize| -> &[i64] {
            match (wide[k], frames > LONG_TURN) {
                (true, true) => &LONG_OFFSETS,
                (true, false) => &FIRST_OFFSETS,
                _ => &[0],
            }
        };
        let (mut wc, mut wctx, mut first) = (Vec::new(), Vec::new(), Vec::with_capacity(n + 1));
        for k in 0..=n {
            first.push(wc.len());
            for &o in offsets(k) {
                wc.push((centres[k] + o).clamp(0, frames));
                wctx.extend_from_slice(&ctxs[k * CTX * CHARS..(k + 1) * CTX * CHARS]);
            }
        }
        let w = self.run(audio, s0, &wc, &wctx)?;
        let (mut scores, mut bands, mut gaps) = (Vec::new(), Vec::new(), Vec::new());
        for i in 0..n {
            for (k, lps, gap) in [(i, &w.start, 0), (i + 1, &w.end, MIN_WORD)] {
                let (c, m) = (centres[k], offsets(k).len());
                let reach = offsets(k).iter().copied().max().unwrap_or(0);
                let (mut lo, mut hi) = ((c - BAND - reach).max(0), (c + BAND + reach).min(frames));
                if hi < lo {
                    lo = c.clamp(0, frames);
                    hi = lo;
                }
                // Mixture of the boundary's windows: log of the mean probability.
                let mix: Vec<Vec<f64>> = (0..m)
                    .map(|j| {
                        let r = first[k] + j;
                        window_scores(&lps[r * (T + 1)..(r + 1) * (T + 1)], wc[r], lo, hi, frames)
                    })
                    .collect();
                let score = (0..mix[0].len())
                    .map(|g| {
                        let top = mix.iter().map(|v| v[g]).fold(f64::NEG_INFINITY, f64::max);
                        top + (mix.iter().map(|v| (v[g] - top).exp()).sum::<f64>() / m as f64).ln()
                    })
                    .collect();
                scores.push(score);
                bands.push((lo, hi));
                gaps.push(gap);
            }
        }
        let Some(path) = decode(&scores, &bands, &gaps) else {
            return Ok(None);
        };
        // A boundary is seen when its centre window does not say "not in this window".
        let seen = |lps: &[f32], k: usize| {
            let r = first[k] + offsets(k).len() / 2;
            lps[r * (T + 1) + T].exp() < 0.5
        };
        let refined = (0..n).map(|i| seen(&w.start, i) && seen(&w.end, i + 1)).collect();
        let next = std::iter::once(path[0])
            .chain((1..n).map(|k| ((path[2 * k - 1] + path[2 * k]) as f64 / 2.0).round_ties_even() as i64))
            .chain(std::iter::once(path[2 * n - 1]))
            .collect();
        Ok(Some((path, refined, next)))
    }

    /// Refines one turn. `None` when the turn is too short or decoding fails:
    /// the caller keeps the estimates. Times are absolute milliseconds.
    pub fn refine_turn(
        &mut self,
        audio: &mut dyn Audio,
        start_ms: u64,
        end_ms: u64,
        words: &[&str],
    ) -> Result<Option<Vec<RefinedWord>>, String> {
        let n = words.len();
        if n == 0 || end_ms <= start_ms {
            return Ok(None);
        }
        let s0 = start_ms as i64 * SAMPLE_RATE / 1000;
        let frames = (end_ms as i64 * SAMPLE_RATE / 1000 - s0) / HOP;
        if frames < MIN_WORD * n as i64 {
            return Ok(None);
        }
        let cum = self.speech_weight(audio, s0, frames)?;
        let fractions = start_fractions(words);
        let mut centres: Vec<i64> = place(&cum, 0, frames, &fractions)
            .iter()
            .map(|x| x.round_ties_even() as i64)
            .collect();
        centres.push(frames);
        centres[0] = 0;
        let mut ctxs = Vec::with_capacity((n + 1) * CTX * CHARS);
        for k in 0..=n {
            context_ids(words, k, &mut ctxs);
        }
        let mut result: Option<(Vec<i64>, Vec<bool>)> = None;
        for p in 0..PASSES {
            let wide = vec![p == 0 && frames > SHORT_TURN; n + 1];
            let Some((path, refined, next)) = self.pass(audio, s0, frames, &centres, &ctxs, &wide)? else {
                break;
            };
            centres = next;
            result = Some((path, refined));
        }
        // Rescue: a run of words the model did not see in their own windows was guessed too far
        // off (in a long turn the first guess can drift by seconds). Re-guess the run between the
        // placed words around it, in proportion to speech, and search it again widely. Kept only
        // when more words are placed.
        for _ in 0..self.rescues {
            let Some((path, refined)) = &result else { break };
            let placed = refined.iter().filter(|&&r| r).count();
            if placed == n || placed == 0 {
                break;
            }
            let mut seeds = centres.clone();
            let mut wide = vec![false; n + 1];
            let mut i = 0;
            while i < n {
                if refined[i] {
                    i += 1;
                    continue;
                }
                let a = i;
                while i < n && !refined[i] {
                    i += 1;
                }
                let (lo, hi) = (
                    if a == 0 { 0 } else { path[2 * a - 1] },
                    if i == n { frames } else { path[2 * i] },
                );
                let weights: Vec<f64> = words[a..i].iter().map(|w| (w.chars().count() + 1) as f64).collect();
                let total: f64 = weights.iter().sum();
                let mut at = 0.0;
                let fr: Vec<f64> = weights
                    .iter()
                    .map(|w| {
                        let f = at;
                        at += w / total;
                        f
                    })
                    .collect();
                for (j, x) in place(&cum, lo, hi, &fr).into_iter().enumerate().skip(1) {
                    seeds[a + j] = x.round_ties_even() as i64;
                }
                for flag in &mut wide[a..=i] {
                    *flag = true;
                }
            }
            let mut best: Option<(Vec<i64>, Vec<bool>, Vec<i64>)> = None;
            let mut c = seeds;
            for p in 0..2 {
                let w = if p == 0 { wide.clone() } else { vec![false; n + 1] };
                let Some(r) = self.pass(audio, s0, frames, &c, &ctxs, &w)? else {
                    break;
                };
                c = r.2.clone();
                best = Some(r);
            }
            match best {
                Some((path, refined, next)) if refined.iter().filter(|&&r| r).count() > placed => {
                    centres = next;
                    result = Some((path, refined));
                }
                _ => break,
            }
        }
        Ok(result.map(|(path, refined)| {
            (0..n)
                .map(|i| RefinedWord {
                    start_ms: start_ms + path[2 * i] as u64 * 10,
                    end_ms: start_ms + path[2 * i + 1] as u64 * 10,
                    refined: refined[i],
                })
                .collect()
        }))
    }
}

/// Fewer words than this share placed confidently: the audio and the text don't
/// line up, so the clip gets no word times.
const MIN_PLACED_SHARE: f32 = 0.8;

/// Word times for a whole clip of 16 kHz mono `pcm` and its transcript, one
/// unit per whitespace-separated word, for decoders that return no word times
/// (Granite, Qwen3-ASR). The clip is the turn, starting from proportional
/// estimates. `None` when the model is unavailable, the clip is too short for
/// its words, or too few words were placed.
pub fn time_clip(pcm: &[f32], text: &str) -> Option<Vec<crate::meeting_transcript::TimedText>> {
    use std::sync::{Mutex, OnceLock};
    static REFINER: OnceLock<Mutex<Option<Refiner>>> = OnceLock::new();
    let words: Vec<&str> = text.split_whitespace().collect();
    let end_ms = pcm.len() as u64 * 1000 / SAMPLE_RATE as u64;
    if words.is_empty() || end_ms == 0 {
        return None;
    }
    let mut guard = REFINER.get_or_init(|| Mutex::new(None)).lock().ok()?;
    if guard.is_none() {
        match Refiner::load() {
            Ok(refiner) => *guard = Some(refiner),
            Err(e) => {
                log::warn!("[TICK] {e}");
                return None;
            }
        }
    }
    let placed = match guard.as_mut()?.refine_turn(&mut &*pcm, 0, end_ms, &words) {
        Ok(Some(placed)) => placed,
        Ok(None) => return None,
        Err(e) => {
            log::warn!("[TICK] Couldn't time a clip's words: {e}");
            return None;
        }
    };
    let confident = placed.iter().filter(|w| w.refined).count();
    if (confident as f32) < MIN_PLACED_SHARE * words.len() as f32 {
        return None;
    }
    Some(
        words
            .iter()
            .zip(placed)
            .map(|(word, w)| crate::meeting_transcript::TimedText {
                start_ms: w.start_ms,
                end_ms: w.end_ms,
                text: (*word).to_string(),
            })
            .collect(),
    )
}

/// Grid frames in [lo, hi] at the given fractions of the speech weight between them.
fn place(cum: &[f64], lo: i64, hi: i64, fractions: &[f64]) -> Vec<f64> {
    let (lo, hi) = (
        lo.clamp(0, cum.len() as i64 - 1) as usize,
        hi.clamp(0, cum.len() as i64 - 1) as usize,
    );
    if hi <= lo {
        return vec![lo as f64; fractions.len()];
    }
    let (base, total) = (cum[lo], cum[hi] - cum[lo]);
    fractions
        .iter()
        .map(|&q| {
            let target = base + q * total;
            let i = cum[..=hi].partition_point(|&c| c <= target).clamp(lo + 1, hi);
            let (a, b) = (cum[i - 1], cum[i]);
            (i - 1) as f64
                + if b > a {
                    ((target - a) / (b - a)).clamp(0.0, 1.0)
                } else {
                    0.0
                }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_ids_mark_turn_edges_and_strip_punctuation() {
        let mut ids = Vec::new();
        context_ids(&["Hello,", "world!"], 0, &mut ids);
        assert_eq!(ids.len(), CTX * CHARS);
        assert_eq!(&ids[..2], &[1, 0]); // k-2: no word
        assert_eq!(&ids[CHARS..CHARS + 2], &[1, 0]); // k-1: no word
        assert_eq!(&ids[2 * CHARS..2 * CHARS + 6], &[9, 6, 13, 13, 16, 0]); // "hello"
        let mut ids = Vec::new();
        context_ids(&["it's", "2024", "—"], 2, &mut ids);
        assert_eq!(&ids[..5], &[10, 21, 28, 20, 0]);
        assert_eq!(&ids[CHARS..CHARS + 5], &[29, 29, 29, 29, 0]);
        assert_eq!(&ids[2 * CHARS..2 * CHARS + 2], &[30, 0]);
    }

    #[test]
    fn decode_keeps_order_and_minimum_length() {
        // Two words whose independent best positions would overlap.
        let mk = |best: i64| (0..=20).map(|g| -((g - best) as f64).powi(2)).collect::<Vec<_>>();
        let scores = vec![mk(5), mk(4), mk(3), mk(10)];
        let bands = vec![(0, 20); 4];
        let path = decode(&scores, &bands, &[0, 2, 0, 2]).unwrap();
        assert!(path[1] >= path[0] + 2 && path[2] >= path[1] && path[3] >= path[2] + 2);
        assert!(decode(&[mk(1), mk(1)], &[(0, 1), (0, 1)], &[0, 2]).is_none());
    }

    #[test]
    fn mel_features_match_the_training_definition() {
        // A 1 kHz tone puts its energy in the mel bands around 1 kHz.
        let pcm: Vec<f32> = (0..48_000)
            .map(|i| (i as f32 * 2.0 * std::f32::consts::PI * 1000.0 / 16_000.0).sin() * 0.5)
            .collect();
        let f = Features::new();
        let mut out = vec![0f32; T * NMEL];
        f.window(&mut pcm.as_slice(), 24_000, &mut out).unwrap();
        let frame = &out[CENTER as usize * NMEL..(CENTER as usize + 1) * NMEL];
        let peak = (0..NMEL).max_by(|&a, &b| frame[a].total_cmp(&frame[b])).unwrap();
        assert!((20..28).contains(&peak), "peak band {peak}");
        // Silence beyond the recording is ln(1e-6).
        f.window(&mut pcm.as_slice(), -100_000, &mut out).unwrap();
        assert!(out.iter().all(|v| (v - (1e-6f32).ln()).abs() < 1e-3));
    }

    fn jfk() -> Vec<f32> {
        let mut reader = hound::WavReader::new(std::io::Cursor::new(
            include_bytes!("../../taurscribe-runtime/samples/jfk.wav").as_slice(),
        ))
        .unwrap();
        reader.samples::<i16>().map(|s| s.unwrap() as f32 / 32768.0).collect()
    }

    #[test]
    fn a_clip_and_its_transcript_get_word_times() {
        let text = "And so my fellow Americans, ask not what your country can do for you, ask what you can do for your country.";
        let pcm = jfk();
        let units = time_clip(&pcm, text).expect("placed");
        assert_eq!(units.len(), 22);
        assert_eq!(units[4].text, "Americans,");
        assert!(units.windows(2).all(|w| w[0].end_ms <= w[1].start_ms), "{units:?}");
        assert!(units.last().unwrap().end_ms <= pcm.len() as u64 / 16);
        // "ask what you can do…" starts near 8 s.
        assert!((7_800..=8_400).contains(&units[14].start_ms), "{units:?}");
        let transcript = crate::meeting_transcript::TimedTranscript {
            text: text.into(),
            units,
        };
        assert!(transcript.covers_text());
    }

    #[test]
    fn audio_that_does_not_match_gets_no_word_times() {
        assert!(time_clip(&vec![0.0; 16_000 * 5], "this is not what was said at all").is_none());
        assert!(time_clip(&[], "hello").is_none());
        assert!(time_clip(&jfk(), "").is_none());
    }
}
