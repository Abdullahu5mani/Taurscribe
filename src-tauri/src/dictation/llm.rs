//! LLM engine for transcript clean-up (FlowScribe).
//!
//! FlowScribe 350M (Granite 4.0 H 350M, Q8_0, models/flowscribe_350m) takes
//! tags for the speech engine, clean-up level, target app and the user's
//! dictionary. Its predecessor, v3 (Qwen3.5-0.8B), is used while it is the only
//! one installed: same tags, another chat template.
//! GPU offload follows the ASR backend setting (all layers, or 0 for CPU).

use crate::app::lock::Recover as _;
use anyhow::{Error, Result};
use llama_cpp_2::llama_backend::LlamaBackend;
use llama_cpp_2::llama_batch::LlamaBatch;
use llama_cpp_2::model::params::{LlamaModelParams, LlamaSplitMode};
use llama_cpp_2::model::{AddBos, LlamaModel};
use llama_cpp_2::sampling::LlamaSampler;
use llama_cpp_2::token::LlamaToken;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, OnceLock};

pub const MODEL_DIR: &str = "flowscribe_350m";
pub const MODEL_FILENAME: &str = "flowscribe-350m-Q8_0.gguf";
pub const V3_DIR: &str = "flowscribe_v3";
pub const V3_FILENAME: &str = "flowscribe-v3-f16.gguf";

/// The chat template a model was trained on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatTemplate {
    /// FlowScribe 350M.
    Granite,
    /// FlowScribe v3, with an empty think block.
    Qwen,
}

/// Must match the system prompt both models were trained with.
const SYSTEM: &str = "You are FlowScribe. Rewrite the dictation in <text> as the speaker meant it, following the tags. Output only the result.";

/// What FlowScribe needs to know besides the transcript.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FlowRequest {
    /// "whisper" | "granite" | "qwen3"
    pub engine: String,
    /// "verbatim" | "clean" | "formatted"
    pub level: String,
    /// App category, see `context::app_category_for`.
    pub app: String,
    pub vocab: Vec<String>,
    /// Text already in the document right before this dictation, if known.
    pub prev: Option<String>,
}

/// Maps the saved style setting onto a FlowScribe clean-up level. Older tone styles
/// (Casual, Professional, ...) map to "clean".
pub fn level_for_style(style: Option<&str>) -> &'static str {
    match style.map(|s| s.to_ascii_lowercase()) {
        Some(s) if s == "verbatim" => "verbatim",
        Some(s) if s == "formatted" => "formatted",
        _ => "clean",
    }
}

/// The installed FlowScribe and the template it expects. v3 counts only while
/// the 350M model isn't there, so an update doesn't switch clean-up off.
pub fn installed_model() -> Option<(std::path::PathBuf, ChatTemplate)> {
    // Dev/test override: FLOWSCRIBE_GGUF or FLOWSCRIBE_V3_GGUF=/path/to/model.gguf
    for (name, template) in [
        ("FLOWSCRIBE_GGUF", ChatTemplate::Granite),
        ("FLOWSCRIBE_V3_GGUF", ChatTemplate::Qwen),
    ] {
        if let Some(path) = std::env::var_os(name)
            .map(std::path::PathBuf::from)
            .filter(|p| p.exists())
        {
            return Some((path, template));
        }
    }
    installed_in(&crate::app::utils::get_models_dir().ok()?)
}

fn installed_in(models: &std::path::Path) -> Option<(std::path::PathBuf, ChatTemplate)> {
    [
        (models.join(MODEL_DIR).join(MODEL_FILENAME), ChatTemplate::Granite),
        (models.join(V3_DIR).join(V3_FILENAME), ChatTemplate::Qwen),
    ]
    .into_iter()
    .find(|(path, _)| path.exists())
}

/// The rewrite is going round in circles: a few tokens four times in a row, or
/// a whole line again word for word. Lost in a long text, the model repeats
/// its own last lines until its budget is gone. `piece` is a token's text:
/// digits repeat in honest numbers (10000, 555-5555), so a repeat of nothing
/// but a number has to be longer than any number.
fn is_looping(tokens: &[LlamaToken], piece: impl Fn(LlamaToken) -> String) -> bool {
    /// About 18 words, more than people say twice word for word.
    const LINE: usize = 24;
    /// More than a card or account number holds.
    const DIGITS: usize = 32;
    let same_line = tokens.len() >= 2 * LINE && {
        let (before, line) = tokens.split_at(tokens.len() - LINE);
        before.windows(LINE).any(|earlier| earlier == line)
    };
    let repeats = |n: usize, reps: usize| {
        tokens.len() >= n * reps && {
            let tail = &tokens[tokens.len() - n * reps..];
            tail.chunks(n).all(|c| c == &tail[..n])
        }
    };
    let in_a_number = |length: usize| {
        let text: String = tokens[tokens.len() - length..].iter().map(|&t| piece(t)).collect();
        text.contains(|c: char| c.is_ascii_digit()) && text.chars().all(|c| c.is_ascii_digit() || " -.,:/".contains(c))
    };
    same_line || (1..=8).any(|n| repeats(n, 4) && (!in_a_number(4 * n) || repeats(n, DIGITS.div_ceil(n))))
}

/// Output far longer than the input, or a word sequence repeated 4+ times in
/// a row, means the generation went wrong. Groups of digits repeat in honest
/// numbers ("0000 0000 0000 0000"), so those need twice as many.
pub fn output_looks_broken(output: &str, input: &str) -> bool {
    if output.len() > input.len() * 8 / 5 + 40 {
        return true;
    }
    let words: Vec<&str> = output.split_whitespace().collect();
    let digits = |word: &&str| word.contains(|c: char| c.is_ascii_digit()) && !word.contains(char::is_alphabetic);
    (1..=6).any(|n| {
        words.windows(n).enumerate().any(|(i, unit)| {
            let reps = if unit.iter().all(digits) { 8 } else { 4 };
            words.len() >= i + reps * n && (1..reps).all(|k| &words[i + k * n..i + (k + 1) * n] == unit)
        })
    })
}

// ── Number guard ─────────────────────────────────────────────────────────────
// Every number FlowScribe writes must be traceable to what was said: digits in
// the transcript, a spoken number ("two thousand three hundred and forty five"),
// a time ("three thirty" -> 3, 30) or a year/code ("twenty twenty five" ->
// 2025). A small model occasionally rewrites 25% as 20% or $2,345.60 as $2,300;
// pasting the transcript is safer than a wrong amount.

pub(crate) fn number_word(w: &str) -> Option<(u64, bool)> {
    // (value, is_tens)
    const UNITS: [&str; 20] = [
        "zero",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
    ];
    const ORD_UNITS: [&str; 20] = [
        "zeroth",
        "first",
        "second",
        "third",
        "fourth",
        "fifth",
        "sixth",
        "seventh",
        "eighth",
        "ninth",
        "tenth",
        "eleventh",
        "twelfth",
        "thirteenth",
        "fourteenth",
        "fifteenth",
        "sixteenth",
        "seventeenth",
        "eighteenth",
        "nineteenth",
    ];
    const TENS: [&str; 8] = [
        "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
    ];
    const ORD_TENS: [&str; 8] = [
        "twentieth",
        "thirtieth",
        "fortieth",
        "fiftieth",
        "sixtieth",
        "seventieth",
        "eightieth",
        "ninetieth",
    ];
    if let Some(i) = UNITS
        .iter()
        .position(|u| *u == w)
        .or_else(|| ORD_UNITS.iter().position(|u| *u == w))
    {
        return Some((i as u64, false));
    }
    TENS.iter()
        .position(|t| *t == w)
        .or_else(|| ORD_TENS.iter().position(|t| *t == w))
        .map(|i| (20 + 10 * i as u64, true))
}

pub(crate) fn scale_word(w: &str) -> Option<u64> {
    match w {
        "hundred" => Some(100),
        "thousand" => Some(1_000),
        "million" => Some(1_000_000),
        "billion" => Some(1_000_000_000),
        "trillion" => Some(1_000_000_000_000),
        _ => None,
    }
}

/// What separates a word or number from the one before it.
#[derive(Clone, Copy, PartialEq)]
enum Gap {
    Space,
    Comma,
    Other,
}

/// The words and digit groups of `text`, lower case. "double five" is "five
/// five".
fn number_tokens(text: &str) -> Vec<(String, Gap)> {
    let lower = text.to_lowercase().replace('-', " ");
    let mut tokens: Vec<(String, Gap)> = Vec::new();
    let mut gap = Gap::Space;
    let mut rest = lower.as_str();
    while let Some(first) = rest.chars().next() {
        let of_token = |c: char| match first {
            '0'..='9' => c.is_ascii_digit() || c == ',' || c == '.',
            'a'..='z' => c.is_ascii_lowercase(),
            _ => c == first,
        };
        let (token, after) = rest.split_at(rest.find(|c| !of_token(c)).unwrap_or(rest.len()));
        rest = after;
        if first.is_ascii_digit() {
            let digits = token.trim_end_matches([',', '.']);
            // "5 million" is one amount: 5 alone was never said.
            let amount = scale_after(rest).and_then(|scale| scaled(&digits.replace(',', ""), scale));
            if amount.is_some() {
                rest = rest[1..].trim_start_matches(|c: char| c.is_ascii_lowercase());
            }
            tokens.push((amount.map_or_else(|| digits.to_string(), |v| v.to_string()), gap));
            gap = match &token[digits.len()..] {
                "" => Gap::Space,
                "," => Gap::Comma,
                _ => Gap::Other,
            };
        } else if first.is_ascii_lowercase() {
            tokens.push((token.to_string(), gap));
            gap = Gap::Space;
        } else if first == ',' {
            gap = if gap == Gap::Space { Gap::Comma } else { gap };
        } else if !first.is_whitespace() {
            gap = Gap::Other;
        }
    }
    let digit = |w: &str| is_oh(w) || number_word(w).is_some_and(|(value, tens)| !tens && value < 10);
    let mut i = 0;
    while i + 1 < tokens.len() {
        let times = match tokens[i].0.as_str() {
            "double" => 2,
            "triple" => 3,
            _ => 1,
        };
        let (next, next_gap) = &tokens[i + 1];
        let scaled_next = tokens.get(i + 2).is_some_and(|(w, _)| scale_word(w).is_some());
        if times > 1 && *next_gap == Gap::Space && digit(next) && !scaled_next {
            let said = (next.clone(), Gap::Space);
            let before = tokens[i].1;
            tokens.splice(i..=i, std::iter::repeat_n(said, times - 1));
            tokens[i].1 = before;
        }
        i += 1;
    }
    tokens
}

fn is_oh(w: &str) -> bool {
    w == "oh" || w == "o"
}

/// Whether the "oh" at `i` is a zero ("four oh two") and not "oh, two more".
fn zero_oh(tokens: &[(String, Gap)], i: usize) -> bool {
    let word = |at: usize| tokens.get(at).map_or("", |(w, _)| w.as_str());
    let number = |at: usize| {
        let w = word(at);
        is_oh(w) || w.starts_with(|c: char| c.is_ascii_digit()) || number_word(w).is_some()
    };
    let spaced = |at: usize| tokens.get(at).is_some_and(|(_, gap)| *gap == Gap::Space);
    let after = i > 0 && number(i - 1) && spaced(i);
    let before = number(i + 1) && spaced(i + 1);
    let single = |at: usize| number_word(word(at)).is_some_and(|(value, tens)| !tens && value < 10);
    // "four oh two", "oh one four ...", or "four one oh" at the end.
    (after && before)
        || (before && number(i + 2) && spaced(i + 2))
        || (after && i > 1 && spaced(i - 1) && single(i - 1) && single(i - 2) && !spaced(i + 1))
}

/// "nineties" as 90.
fn decade(w: &str) -> Option<(u64, bool)> {
    let tens = w.strip_suffix("ies")?;
    number_word(&format!("{tens}y"))
        .filter(|(_, tens)| *tens)
        .map(|(value, _)| (value, false))
}

/// One number as it was said or written.
struct Spoken {
    value: u64,
    /// As written ("0142"), or `value` for one said in words.
    digits: String,
    /// Straight after the one before, with at most a comma between.
    follows: bool,
    /// A zero said as "oh".
    oh: bool,
}

/// Numbers in order: digit groups as written ("$5,000" -> 5000, "2,345.60" ->
/// 2345, 60) and number phrases by their standard reading.
fn spoken_numbers(tokens: &[(String, Gap)]) -> Vec<Spoken> {
    let mut numbers = Vec::new();
    let (mut cur, mut total, mut active) = (0u64, 0u64, false);
    let (mut last_tens, mut last_scale) = (false, false);
    // Whether the token before was part of a number, and whether the number
    // being read followed one straight away.
    let (mut adjacent, mut follows) = (false, false);
    let flush = |numbers: &mut Vec<Spoken>, cur: &mut u64, total: &mut u64, active: &mut bool, follows: bool| {
        if *active {
            let value = total.saturating_add(*cur);
            let digits = value.to_string();
            numbers.push(Spoken {
                value,
                digits,
                follows,
                oh: false,
            });
        }
        *cur = 0;
        *total = 0;
        *active = false;
    };
    for (i, (w, gap)) in tokens.iter().enumerate() {
        let next = tokens.get(i + 1).map_or("", |(w, _)| w.as_str());
        let joined = adjacent && *gap != Gap::Other;
        adjacent = true;
        if w.starts_with(|c: char| c.is_ascii_digit()) {
            flush(&mut numbers, &mut cur, &mut total, &mut active, follows);
            // "4.50" is two numbers; a version or address ("2.3.1") is one per group.
            for (at, group) in w.replace(',', "").split('.').enumerate() {
                if let Ok(value) = group.parse() {
                    numbers.push(Spoken {
                        value,
                        digits: group.to_string(),
                        follows: joined && at == 0,
                        oh: false,
                    });
                }
            }
            (last_tens, last_scale) = (false, false);
            continue;
        }
        if is_oh(w) && zero_oh(tokens, i) {
            flush(&mut numbers, &mut cur, &mut total, &mut active, follows);
            numbers.push(Spoken {
                value: 0,
                digits: "0".into(),
                follows: joined,
                oh: true,
            });
            (last_tens, last_scale) = (false, false);
            continue;
        }
        if w == "a" && !active && (scale_word(next).is_some() || next == "dozen") {
            cur = 1;
            active = true;
            follows = joined;
            (last_tens, last_scale) = (false, false);
            continue;
        }
        if w == "and" && active && number_word(next).is_some() {
            continue;
        }
        let half = i > 0 && tokens[i - 1].0 == "half" || i > 1 && tokens[i - 2].0 == "half";
        if w == "dozen" && (active || half) {
            cur = cur.max(1).saturating_mul(if half { 6 } else { 12 });
            active = true;
            (last_tens, last_scale) = (false, false);
            continue;
        }
        let scale = scale_word(w).or((w == "hundreds").then_some(100));
        if let (Some(s), true) = (scale, active) {
            // Saturating: "hundred hundred hundred ..." must not overflow.
            if s == 100 {
                cur = cur.max(1).saturating_mul(100);
            } else {
                // Scales only get smaller in one number, so the second million of
                // "one million, two million" starts the next.
                if total % (s * 1_000) != 0 {
                    let digits = total.to_string();
                    numbers.push(Spoken {
                        value: total,
                        digits,
                        follows,
                        oh: false,
                    });
                    follows = true;
                    total = 0;
                }
                total = total.saturating_add(cur.max(1).saturating_mul(s));
                cur = 0;
            }
            (last_tens, last_scale) = (false, true);
            continue;
        }
        let Some((val, is_tens)) = number_word(w).or_else(|| decade(w)) else {
            flush(&mut numbers, &mut cur, &mut total, &mut active, follows);
            (last_tens, last_scale) = (false, false);
            adjacent = false;
            continue;
        };
        let continues = active && ((!is_tens && val < 10 && last_tens) || last_scale);
        if !continues {
            flush(&mut numbers, &mut cur, &mut total, &mut active, follows);
            follows = joined;
            active = true;
        }
        cur = cur.saturating_add(val);
        (last_tens, last_scale) = (is_tens, false);
    }
    flush(&mut numbers, &mut cur, &mut total, &mut active, follows);
    numbers
}

/// Numbers said one straight after another, with a zero said as "oh" among
/// them, are one number read out: "four oh two".
fn values(numbers: &[Spoken]) -> Vec<u64> {
    numbers
        .chunk_by(|_, next| next.follows)
        .flat_map(|run| {
            if run.iter().any(|n| n.oh) {
                let digits: String = run.iter().map(|n| n.digits.as_str()).collect();
                vec![digits.parse().unwrap_or(u64::MAX)]
            } else {
                run.iter().map(|n| n.value).collect()
            }
        })
        .collect()
}

fn ordered_numbers(text: &str) -> Vec<u64> {
    values(&spoken_numbers(&number_tokens(text)))
}

/// Numbers said one straight after another, as one string of digits.
struct Run {
    digits: String,
    /// Where each number starts, and the end.
    ends: Vec<usize>,
    /// Read out with "oh" for zero.
    oh: bool,
}

/// The ways a rewrite may write the numbers of a transcript.
struct Allowed {
    numbers: std::collections::HashSet<String>,
    runs: Vec<Run>,
    /// Clock readings ("430" for "half past four"), written only as "4:30".
    times: std::collections::HashSet<String>,
}

impl Allowed {
    /// Whether `group` is whole numbers of a run: "555" and "0142" of "five
    /// five five oh one four two". A piece of an "oh" run takes three digits:
    /// "one 3" is not "one oh three".
    fn read_out(&self, group: &str) -> bool {
        self.runs.iter().any(|run| {
            (!run.oh || group.len() >= 3)
                && run.ends.iter().any(|&start| {
                    run.digits[start..].starts_with(group) && run.ends.binary_search(&(start + group.len())).is_ok()
                })
        })
    }
}

fn allowed_numbers(input: &str) -> Allowed {
    let tokens = number_tokens(input);
    let spoken = spoken_numbers(&tokens);
    let seq: Vec<String> = values(&spoken).iter().map(u64::to_string).collect();
    let mut numbers: std::collections::HashSet<String> = seq.iter().cloned().collect();
    numbers.insert("0".into()); // "4:00" from "four"
    for n in 2..=4 {
        for w in seq.windows(n) {
            numbers.insert(w.concat()); // years, codes, times written as one number
        }
    }
    // Digits already in the transcript may stay as they are.
    for (w, _) in tokens
        .iter()
        .filter(|(w, _)| w.starts_with(|c: char| c.is_ascii_digit()))
    {
        for group in w.replace(',', "").split('.') {
            let group = group.trim_start_matches('0');
            numbers.insert(group.to_string());
        }
    }
    let mut times = std::collections::HashSet::new();
    let mut runs = Vec::new();
    for run in spoken.chunk_by(|_, next| next.follows).filter(|run| run.len() > 1) {
        let mut digits = String::new();
        let mut ends = vec![0];
        for number in run {
            digits.push_str(&number.digits);
            ends.push(digits.len());
        }
        let oh = run.iter().any(|n| n.oh);
        if oh {
            times.insert(digits.trim_start_matches('0').to_string());
        }
        runs.push(Run { digits, ends, oh });
    }
    for said in tokens.windows(3) {
        let Some(hour) = number_word(&said[2].0)
            .map(|(value, _)| value)
            .or_else(|| said[2].0.parse().ok())
            .filter(|hour| (1..=24).contains(hour))
        else {
            continue;
        };
        match (said[0].0.as_str(), said[1].0.as_str()) {
            ("half", "past") => times.insert(format!("{hour}30")),
            ("quarter", "past") => times.insert(format!("{hour}15")),
            ("quarter", "to") => times.insert(format!("{}45", if hour == 1 { 12 } else { hour - 1 })),
            _ => false,
        };
    }
    Allowed { numbers, runs, times }
}

/// The scale written after a number: "$5 million", "2.5-billion".
fn scale_after(rest: &str) -> Option<u64> {
    let word = rest.strip_prefix(['-', ' '])?;
    let end = word.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(word.len());
    scale_word(&word[..end].to_lowercase())
}

/// The scale as a letter on the number: "$5M", "20k".
fn short_scale_after(rest: &str) -> Option<u64> {
    let end = rest.find(|c: char| !c.is_alphanumeric()).unwrap_or(rest.len());
    match &rest[..end] {
        "k" | "K" => Some(1_000),
        "m" | "M" => Some(1_000_000),
        "b" | "B" | "bn" => Some(1_000_000_000),
        _ => None,
    }
}

/// `digits` ("5", "2.75") times `scale`, when that is a whole number.
fn scaled(digits: &str, scale: u64) -> Option<u64> {
    let (whole, decimals) = digits.split_once('.').unwrap_or((digits, ""));
    let unit = 10u64.checked_pow(u32::try_from(decimals.len()).ok()?)?;
    let value = format!("{whole}{decimals}").parse::<u64>().ok()?.checked_mul(scale)?;
    (value % unit == 0).then_some(value / unit)
}

/// Decimals spoken before a scale: "two point seven five million" is heard as
/// 2, 7 and 5,000,000, and written 2.75 million.
fn spoken_with_scale(input: &str, scale: u64) -> std::collections::HashSet<String> {
    let seq: Vec<String> = ordered_numbers(input)
        .into_iter()
        .map(|v| if v >= scale && v % scale == 0 { v / scale } else { v }.to_string())
        .collect();
    (1..=4)
        .flat_map(|n| seq.windows(n).map(|w| w.concat()).collect::<Vec<_>>())
        .collect()
}

/// True when every "Yes." and "No." said as a sentence of its own is still in
/// `output`: "Yes. No. Maybe tomorrow." must not become "No, maybe tomorrow."
fn answers_kept(output: &str, input: &str) -> bool {
    let kept: Vec<String> = output
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .collect();
    input
        .split(['.', '!', '?', '\n'])
        .map(|sentence| sentence.trim().to_lowercase())
        .filter(|sentence| sentence == "yes" || sentence == "no")
        .all(|answer| kept.contains(&answer))
}

/// True when every number in `output` can be traced to `input`, and no large
/// one is there more often than it was said.
pub fn numbers_supported(output: &str, input: &str) -> bool {
    if unsupported_number(output, input).is_some() {
        return false;
    }
    // "three million for three thousand people" must not become "$3,000 for
    // 3,000 people". A year said as two numbers isn't in `said`.
    let (said, written) = (ordered_numbers(input), ordered_numbers(output));
    let count = |numbers: &[u64], n: u64| numbers.iter().filter(|v| **v == n).count();
    written
        .iter()
        .filter(|n| **n >= 1_000 && said.contains(n))
        .all(|n| count(&written, *n) <= count(&said, *n))
}

/// Where the first number in `output` that can't be traced to `input` is.
pub(crate) fn unsupported_number(output: &str, input: &str) -> Option<std::ops::Range<usize>> {
    let allowed = allowed_numbers(input);
    let mut at = 0;
    while let Some(start) = output[at..].find(|c: char| c.is_ascii_digit()).map(|found| at + found) {
        let tail = &output[start..];
        let end = tail
            .find(|c: char| !(c.is_ascii_digit() || c == ',' || c == '.'))
            .unwrap_or(tail.len());
        let written = tail[..end].trim_end_matches([',', '.']);
        let token = written.replace(',', "");
        at = start + end;
        // "$5 million" for "five million dollars": the number and its scale are one.
        let rest = &output[at..];
        let clock = |hour: &str, minutes: &str| {
            let time = format!("{hour}{minutes}");
            minutes.len() == 2 && allowed.times.contains(time.trim_start_matches('0'))
        };
        let minutes = rest.strip_prefix(':').map(|after| {
            let end = after.find(|c: char| !c.is_ascii_digit()).unwrap_or(after.len());
            &after[..end]
        });
        if let Some(minutes) = minutes.filter(|minutes| clock(&token, minutes)) {
            at += 1 + minutes.len();
            continue;
        }
        if token
            .split_once('.')
            .is_some_and(|(hour, minutes)| clock(hour, minutes))
        {
            continue;
        }
        let in_words = scale_after(rest).or_else(|| short_scale_after(rest)).map(|scale| {
            let whole = scaled(&token, scale).is_some_and(|v| allowed.numbers.contains(&v.to_string()));
            (whole, spoken_with_scale(input, scale))
        });
        if in_words.as_ref().is_some_and(|(whole, _)| *whole) {
            continue;
        }
        // Every dot-separated group must come from the input. Leading zeros are
        // padding: "4.05" needs 4 and 5, and "4.00" only 4 (as "4:00" does).
        for group in token.split('.').filter(|g| !g.is_empty()) {
            let norm = group.trim_start_matches('0');
            let norm = if norm.is_empty() { "0" } else { norm };
            if !allowed.numbers.contains(norm)
                && !allowed.read_out(group)
                && !in_words.as_ref().is_some_and(|(_, spoken)| spoken.contains(norm))
            {
                return Some(start..start + written.len());
            }
        }
    }
    None
}

/// The prompt, exactly as the model's training data rendered it, and its leading part that stays the same from one dictation
/// to the next in the same app: the system turn, the tags and the vocabulary.
/// Only what follows (the previous sentence and the text) changes.
fn prompt_parts(text: &str, req: &FlowRequest, template: ChatTemplate) -> (String, String) {
    let clean = |s: &str| s.replace(['<', '>'], "").replace('\n', " ");
    let mut tags = format!("<engine={}> <level={}> <app={}>", req.engine, req.level, req.app);
    let vocab: Vec<String> = req
        .vocab
        .iter()
        .map(|v| clean(v))
        .filter(|v| !v.trim().is_empty())
        .take(40)
        .collect();
    if !vocab.is_empty() {
        tags.push_str(&format!(" <vocab={}>", vocab.join("; ")));
    }
    let (system, user, assistant) = match template {
        ChatTemplate::Granite => (
            "<|start_of_role|>system<|end_of_role|>",
            "<|end_of_text|>\n<|start_of_role|>user<|end_of_role|>",
            "<|end_of_text|>\n<|start_of_role|>assistant<|end_of_role|>",
        ),
        ChatTemplate::Qwen => (
            "<|im_start|>system\n",
            "<|im_end|>\n<|im_start|>user\n",
            "<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\n",
        ),
    };
    let prefix = format!("{system}{SYSTEM}{user}{tags}");
    let mut rest = String::new();
    if let Some(prev) = req.prev.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
        rest.push_str(&format!("\n<prev>{}</prev>", clean(prev)));
    }
    rest.push_str(&format!("\n<text>{}</text>", text.trim()));
    let full = format!("{prefix}{rest}{assistant}");
    (prefix, full)
}
const GRAMMAR_CONTEXT_TOKENS: u32 = 2048;

/// Tokens a rewrite of `text` may take. It is close to the input's length (~4
/// chars per token); formatted email adds a few line breaks.
fn rewrite_budget(text: &str) -> usize {
    text.len() / 3 + 48
}

/// A piece the model doesn't finish is halved unless it is this short (about
/// 40 words), where a second try is no more likely to work.
const SHORTEST_TO_HALVE: usize = 200;

/// `text` in as few halvings as make every piece fit. The pieces joined are
/// `text` again.
pub(crate) fn split_to_fit<'a>(text: &'a str, fits: &dyn Fn(&str) -> bool) -> Vec<&'a str> {
    if text.chars().nth(1).is_none() || fits(text) {
        return vec![text];
    }
    let (first, second) = halves(text);
    let mut pieces = split_to_fit(first, fits);
    pieces.extend(split_to_fit(second, fits));
    pieces
}

/// `text`, of two characters or more, cut near the middle: after a sentence,
/// else after a word, else anywhere (Japanese has no spaces).
fn halves(text: &str) -> (&str, &str) {
    let middle = text.len() / 2;
    let near = |ends: &mut dyn Iterator<Item = usize>| {
        ends.filter(|&at| at > 0 && at < text.len())
            .min_by_key(|at| at.abs_diff(middle))
    };
    let after = |(at, c): (usize, char)| at + c.len_utf8();
    let sentence = near(
        &mut text
            .char_indices()
            .zip(text.chars().skip(1).chain([' ']))
            .filter_map(|(here, next)| {
                let ends =
                    matches!(here.1, '。' | '！' | '？') || (matches!(here.1, '.' | '!' | '?') && next.is_whitespace());
                // With the space that follows, so the pieces are joined with one.
                ends.then(|| after(here) + if next.is_whitespace() { next.len_utf8() } else { 0 })
            }),
    )
    .filter(|at| at.abs_diff(middle) < text.len() / 4);
    let at = sentence
        .or_else(|| near(&mut text.char_indices().filter(|(_, c)| c.is_whitespace()).map(after)))
        .or_else(|| near(&mut text.char_indices().map(after)))
        .unwrap_or(middle);
    text.split_at(at)
}

/// Adds `output`, the rewrite of `piece`, after that of `before`. A cut in the
/// middle of a sentence shows in both: the model ends the first with a full
/// stop and starts the second with a capital. Neither was said, so they go.
fn append_piece(cleaned: &mut String, before: &str, output: &str, piece: &str) {
    let ended = before.trim_end().ends_with(['.', '!', '?', ':', ';', '。', '！', '？']);
    let mut lowered = None;
    if !before.is_empty() && !ended {
        if cleaned.ends_with(['.', '。']) {
            cleaned.pop();
        }
        // Its spoken form, when only the capital differs ("I" was one already).
        let first = output.split_whitespace().next().unwrap_or_default();
        let spoken = first.to_lowercase();
        let is_i = spoken == "i" || spoken.starts_with("i'") || spoken.starts_with("i’");
        // A few words in: a filler at the start is left out of the rewrite.
        let word = |w: &str| w.to_lowercase() == w && w == spoken.trim_end_matches([',', '.', ':', ';']);
        if first != spoken && !is_i && piece.split_whitespace().take(4).any(word) {
            lowered = Some(output.replacen(first, &spoken, 1));
        }
    }
    if before.ends_with(char::is_whitespace) {
        cleaned.push(' ');
    }
    cleaned.push_str(lowered.as_deref().unwrap_or(output));
}

/// Global backend instance (initialized once)
static BACKEND: OnceLock<Arc<LlamaBackend>> = OnceLock::new();

pub(crate) fn shared_backend() -> Arc<LlamaBackend> {
    Arc::clone(BACKEND.get_or_init(|| Arc::new(LlamaBackend::init().expect("Failed to initialize llama backend"))))
}

// Internal structure that holds model and context together. The context
// borrows the model, and llama.cpp's context destructor still reads it.
// The model is owned through a raw pointer (from `Box::into_raw`), never a
// `Box` field: moving a `Box` asserts unique access to its allocation, which
// would invalidate the context's `&LlamaModel` (Stacked Borrows UB). `Drop`
// frees the context first, then the model.
struct ModelContext {
    context: std::mem::ManuallyDrop<llama_cpp_2::context::LlamaContext<'static>>,
    model: std::ptr::NonNull<LlamaModel>,
    /// The model's state after the last prompt's reusable start.
    prefix: Option<CachedPrefix>,
}

impl ModelContext {
    fn model(&self) -> &LlamaModel {
        // SAFETY: `model` came from `Box::into_raw` and is freed only in Drop.
        unsafe { self.model.as_ref() }
    }
}

impl Drop for ModelContext {
    fn drop(&mut self) {
        // SAFETY: the context is dropped exactly once, here, while the model
        // it borrows is still alive; then the model's Box is rebuilt and freed.
        unsafe {
            std::mem::ManuallyDrop::drop(&mut self.context);
            drop(Box::from_raw(self.model.as_ptr()));
        }
    }
}

/// A prompt start already run through the model, and the state it left.
/// Restoring it skips that part of the prefill when the next prompt begins
/// the same way. A snapshot rather than trimming the cache, because the
/// models' recurrent layers cannot be rolled back to a position.
struct CachedPrefix {
    tokens: Vec<LlamaToken>,
    state: llama_cpp_2::SeqState,
}

// Only ever used behind the engine's Mutex, which needs Send (not Sync).
unsafe impl Send for ModelContext {}

pub struct LLMEngine {
    model_context: Mutex<ModelContext>,
    /// Declared after `model_context` so it drops after the model and context.
    #[allow(dead_code)]
    backend: Arc<LlamaBackend>,
    eos_token_id: LlamaToken,
    template: ChatTemplate,
    device_key: String,
}

impl LLMEngine {
    /// Load the installed FlowScribe model.
    /// Uses CUDA when available (via llama-cpp-2 features) and use_gpu is true.
    pub fn new(use_gpu: bool) -> Result<Self> {
        Self::new_on(use_gpu, None)
    }

    pub fn device_key(&self) -> &str {
        &self.device_key
    }

    /// FlowScribe can use a different GPU from the speech recognizer.
    pub fn new_on(use_gpu: bool, device_id: Option<&str>) -> Result<Self> {
        let (model_path, template) = installed_model()
            .ok_or_else(|| Error::msg("FlowScribe model not found. Download FlowScribe from the Models tab."))?;

        log::info!("[LLM] Loading FlowScribe ({template:?}) from: {model_path:?}");

        // Initialize backend (once, shared across instances)
        let backend = shared_backend();

        // Load model: n_gpu_layers=99 for GPU, 0 for CPU.
        // Everything goes to the GPU the flavor was built for (Metal on Apple
        // Silicon measured ~28% faster than the CPU on an M4). Intel Macs with only
        // integrated graphics stay on the CPU, which is faster there.
        let target = crate::speech::gpu::Target::resolve_for(!use_gpu, device_id);
        let requested_layers = if target != crate::speech::gpu::Target::Cpu {
            99
        } else {
            0
        };
        log::info!(
            "[LLM] Wrapper backend config: use_gpu={}, layers={}",
            use_gpu,
            requested_layers
        );

        let mut model_params = LlamaModelParams::default().with_n_gpu_layers(requested_layers);
        // The GPU chosen in Settings, when llama.cpp's build has it too.
        if requested_layers > 0 {
            if let Some(index) = target.llama_main_gpu() {
                log::info!("[LLM] Using llama.cpp GPU #{index}");
                // Not `with_devices`: it takes devices from the speech
                // engines' ggml, not llama.cpp's (see llama_devices.rs).
                model_params = model_params.with_split_mode(LlamaSplitMode::None).with_main_gpu(index);
            } else {
                // No exact match (a CPU-only build has no GPU at all, or llama.cpp
                // lacks the chosen backend): let llama.cpp use its default device.
                // A failed GPU load still falls back to the CPU below.
                log::info!(
                    "[LLM] No llama.cpp device matches {:?} (requested {:?}); using llama.cpp's default",
                    target,
                    device_id
                );
            }
        }

        let (model, loaded_layers) = match LlamaModel::load_from_file(&backend, &model_path, &model_params) {
            Ok(m) => (m, requested_layers),
            Err(e) => {
                if use_gpu {
                    log::warn!("[LLM] GPU load failed: {}. Falling back to CPU only.", e);
                    let cpu_params = LlamaModelParams::default().with_n_gpu_layers(0);
                    let m = LlamaModel::load_from_file(&backend, &model_path, &cpu_params).map_err(|e2| {
                        Error::msg(format!("Failed to load GGUF model (CPU fallback also failed): {}", e2))
                    })?;
                    (m, 0)
                } else {
                    return Err(Error::msg(format!("Failed to load GGUF model: {}", e)));
                }
            }
        };

        log::info!("[LLM] Model loaded successfully. GPU Layers: {}", loaded_layers);

        // Get EOS tokens
        let eos_token_id = model.token_eos();

        // Grammar correction prompts are short; cap KV cache instead of allocating
        // the model's full train context.
        let context_params = llama_cpp_2::context::params::LlamaContextParams::default()
            .with_n_ctx(NonZeroU32::new(GRAMMAR_CONTEXT_TOKENS));
        let model = std::ptr::NonNull::from(Box::leak(Box::new(model)));
        // SAFETY: the allocation stays put and is freed only by ModelContext's
        // Drop, after the context; until then nothing takes `&mut` to it.
        let model_ref: &'static LlamaModel = unsafe { model.as_ref() };
        let context = match model_ref.new_context(&backend, context_params) {
            Ok(context) => context,
            Err(e) => {
                // SAFETY: no context borrows the model; free it once.
                unsafe { drop(Box::from_raw(model.as_ptr())) };
                return Err(Error::msg(format!("Failed to create context: {}", e)));
            }
        };
        let model_context = ModelContext {
            context: std::mem::ManuallyDrop::new(context),
            model,
            prefix: None,
        };

        Ok(Self {
            model_context: Mutex::new(model_context),
            backend,
            eos_token_id,
            template,
            device_key: if loaded_layers > 0 {
                target.effective_key()
            } else {
                crate::speech::gpu::CPU_DEVICE.into()
            },
        })
    }

    /// Run generation. `max_gen_tokens` caps output length; lower = faster for short tasks.
    /// `temperature` 0.0–1.0; lower = more deterministic, often stops sooner (e.g. 0.3 for correction).
    pub fn run_with_options(&mut self, prompt: &str, max_gen_tokens: usize, temperature: f64) -> Result<String> {
        self.run_with_prefix(prompt, None, max_gen_tokens, temperature)
    }

    /// Like `run_with_options`; `reusable` is the start of `prompt` that the
    /// next request is likely to share. Its state is kept so that a later
    /// prompt with the same start only prefills what comes after it.
    pub fn run_with_prefix(
        &mut self,
        prompt: &str,
        reusable: Option<&str>,
        max_gen_tokens: usize,
        temperature: f64,
    ) -> Result<String> {
        use std::io::Write;

        let total_start = std::time::Instant::now();

        let mut mc = self.model_context.lock_or_recover();

        // Every request starts from an empty context (or the saved prefix
        // state below), never from the previous request's tokens.
        mc.context.clear_kv_cache();

        // Encode prompt using model's built-in tokenizer
        let prompt_tokens = mc
            .model()
            .str_to_token(prompt, AddBos::Never)
            .map_err(|e| Error::msg(format!("Failed to tokenize prompt: {}", e)))?;
        let prompt_tokens_len = prompt_tokens.len();

        log::info!("[LLM] Prompt tokens: {}", prompt_tokens_len);
        let max_context_tokens = GRAMMAR_CONTEXT_TOKENS as usize;
        if prompt_tokens_len + max_gen_tokens + 8 > max_context_tokens {
            return Err(Error::msg(format!(
                "Grammar prompt too long for {GRAMMAR_CONTEXT_TOKENS}-token context: prompt={prompt_tokens_len}, max_gen={max_gen_tokens}"
            )));
        }

        // Create sampler chain: temperature -> top_p -> greedy
        let mut sampler = if temperature <= 0.0 {
            LlamaSampler::greedy()
        } else {
            LlamaSampler::chain_simple([
                LlamaSampler::temp(temperature as f32),
                LlamaSampler::top_p(0.95, 1),
                LlamaSampler::greedy(),
            ])
        };

        // UTF-8 decoder for token_to_piece
        let mut decoder = encoding_rs::UTF_8.new_decoder();

        // Prefill. A saved prefix this prompt starts with is restored instead
        // of decoded again; otherwise the reusable start is decoded first and
        // saved for the next request.
        let prefill_start = std::time::Instant::now();
        let mut batch = LlamaBatch::new(prompt_tokens_len.max(512), 1);
        let mut start = 0;
        let restored = match mc.prefix.as_ref() {
            Some(cached) if cached.tokens.len() < prompt_tokens_len && prompt_tokens.starts_with(&cached.tokens) => {
                let state = cached.state.clone();
                let len = cached.tokens.len();
                mc.context.state_seq_set(&state, 0).map(|()| len).ok()
            }
            _ => None,
        };
        if let Some(len) = restored {
            start = len;
        } else {
            mc.context.clear_kv_cache();
            mc.prefix = None;
            if let Some(reusable) = reusable {
                let mut tokens = mc
                    .model()
                    .str_to_token(reusable, AddBos::Never)
                    .map_err(|e| Error::msg(format!("Failed to tokenize prompt: {}", e)))?;
                // Its last characters can share a token with what follows them;
                // only the tokens the whole prompt starts with can be reused.
                let shared = tokens.iter().zip(&prompt_tokens).take_while(|(a, b)| a == b).count();
                tokens.truncate(shared);
                if !tokens.is_empty() && tokens.len() < prompt_tokens_len {
                    for (i, &token) in (0_i32..).zip(tokens.iter()) {
                        batch
                            .add(token, i, &[0], false)
                            .map_err(|e| Error::msg(format!("Failed to add token to batch: {:?}", e)))?;
                    }
                    mc.context
                        .decode(&mut batch)
                        .map_err(|e| Error::msg(format!("Failed to decode prompt: {}", e)))?;
                    batch.clear();
                    start = tokens.len();
                    match mc.context.state_seq_get(0, llama_cpp_2::LlamaStateSeqFlags::empty()) {
                        Ok(state) => mc.prefix = Some(CachedPrefix { tokens, state }),
                        Err(e) => log::warn!("[LLM] Could not keep the prompt start for reuse: {e}"),
                    }
                }
            }
        }

        let last_index = prompt_tokens_len as i32 - 1;
        for (i, &token) in (start as i32..).zip(prompt_tokens[start..].iter()) {
            batch
                .add(token, i, &[0], i == last_index)
                .map_err(|e| Error::msg(format!("Failed to add token to batch: {:?}", e)))?;
        }

        mc.context
            .decode(&mut batch)
            .map_err(|e| Error::msg(format!("Failed to decode prompt: {}", e)))?;

        // Sample first token
        let mut next_token = sampler.sample(&mc.context, batch.n_tokens() - 1);
        sampler.accept(next_token);

        let mut generated_tokens = Vec::new();
        let prefill_time = prefill_start.elapsed();
        let mut n_cur = prompt_tokens_len as i32;

        log::info!(
            "[LLM] Prefill: {} tokens ({} reused) in {:?}",
            prompt_tokens_len,
            if restored.is_some() { start } else { 0 },
            prefill_time
        );
        std::io::stdout().flush().ok();

        // Decode loop: generate one token at a time
        let gen_start = std::time::Instant::now();
        // One final iteration checks whether the token after the budget is EOS.
        // Hitting a cap or a repetition loop is not a completed rewrite: the
        // caller must retain the original dictation instead of pasting a prefix.
        // `n_cur` is the token's position in the context, not the loop count.
        #[allow(clippy::explicit_counter_loop)]
        for i in 0..=max_gen_tokens {
            if next_token == self.eos_token_id || mc.model().is_eog_token(next_token) {
                log::info!(" [EOS at token {}]", i);
                break;
            }
            if i == max_gen_tokens {
                return Err(Error::msg(format!(
                    "Grammar output exceeded its {max_gen_tokens}-token limit before completion"
                )));
            }
            if is_looping(&generated_tokens, |token| {
                let mut decoder = encoding_rs::UTF_8.new_decoder();
                let piece = mc.model().token_to_piece(token, &mut decoder, true, None);
                piece.unwrap_or_default()
            }) {
                return Err(Error::msg(
                    "Grammar generation stopped because it repeated without completing",
                ));
            }
            generated_tokens.push(next_token);

            // Create batch with single token
            batch.clear();
            batch
                .add(next_token, n_cur, &[0], true)
                .map_err(|e| Error::msg(format!("Failed to add token to batch: {:?}", e)))?;

            // Decode
            mc.context
                .decode(&mut batch)
                .map_err(|e| Error::msg(format!("Failed to decode: {}", e)))?;

            // Sample next token
            next_token = sampler.sample(&mc.context, batch.n_tokens() - 1);
            sampler.accept(next_token);

            n_cur += 1;
        }
        let gen_time = gen_start.elapsed();
        log::debug!("[LLM] Generated {} tokens", generated_tokens.len());

        // Decode tokens back to string using token_to_piece (non-deprecated API)
        let mut decoded = String::new();
        for &tok in &generated_tokens {
            // Undecodable tokens are skipped.
            if let Ok(piece) = mc.model().token_to_piece(tok, &mut decoder, true, None) {
                decoded.push_str(&piece);
            }
        }

        let cleaned = decoded
            .replace("<|endoftext|>", "")
            .replace("<|im_end|>", "")
            .replace("<|end_of_text|>", "")
            .trim()
            .to_string();

        let gen_tokens = generated_tokens.len();
        let tokens_per_sec = if gen_time.as_secs_f64() > 0.0 {
            gen_tokens as f64 / gen_time.as_secs_f64()
        } else {
            0.0
        };
        log::info!(
            "[LLM] Done: {} tokens in {:.0}ms ({:.1} tok/s) | Total: {:.0}ms",
            gen_tokens,
            gen_time.as_millis(),
            tokens_per_sec,
            total_start.elapsed().as_millis()
        );

        Ok(cleaned)
    }

    /// Clean up a transcript with the tagged prompt from `req`. One too long
    /// for the model's context (from about four minutes of speech) is cleaned
    /// in pieces, split between sentences where there are any. A long piece the
    /// model doesn't finish, or gets a number wrong in, is tried again as two
    /// halves: it can lose its way in a long stretch without punctuation and
    /// still manage each part, and one bad number then only costs the words
    /// around it. Not split small from the start, since every cut can add a
    /// sentence break.
    pub fn clean_transcript(&mut self, text: &str, req: &FlowRequest) -> Result<String> {
        let mut todo = split_to_fit(text.trim(), &|piece| self.fits(piece, req));
        todo.reverse();
        let mut cleaned = String::new();
        let mut before = "";
        let mut any_finished = false;
        let mut failure = None;
        while let Some(piece) = todo.pop() {
            // Only the first piece follows what was dictated before.
            let later = (!cleaned.is_empty()).then(|| FlowRequest {
                prev: None,
                ..req.clone()
            });
            let result = self.clean_piece(piece.trim(), later.as_ref().unwrap_or(req));
            if !matches!(result, Ok(Some(_))) && piece.len() > SHORTEST_TO_HALVE {
                log::warn!("[LLM] {} bytes not cleaned, trying each half", piece.len());
                let (first, second) = halves(piece);
                todo.extend([second, first]);
                continue;
            }
            // One bad stretch keeps its own words; the rest is still cleaned.
            let output = match result {
                Ok(output) => {
                    any_finished = true;
                    output.unwrap_or_else(|| piece.trim().to_string())
                }
                Err(e) => {
                    failure = Some(e);
                    piece.trim().to_string()
                }
            };
            append_piece(&mut cleaned, before, &output, piece);
            before = piece;
        }
        match failure {
            Some(e) if !any_finished => Err(e),
            _ => Ok(cleaned),
        }
    }

    /// Whether `text`'s prompt and its rewrite fit the context together.
    fn fits(&self, text: &str, req: &FlowRequest) -> bool {
        let text = &crate::dictation::spoken_amounts::write_out(text);
        let (_, prompt) = prompt_parts(text, req, self.template);
        self.model_context
            .lock_or_recover()
            .model()
            .str_to_token(&prompt, AddBos::Never)
            // One that can't be tokenized is reported by the run itself.
            .map_or(true, |tokens| {
                tokens.len() + rewrite_budget(text) + 8 <= GRAMMAR_CONTEXT_TOKENS as usize
            })
    }

    /// The model's rewrite of `text`, or None when it can't be used. Large
    /// amounts are written out for it first. A short text that fails that way
    /// is tried once more in the words that were spoken.
    fn clean_piece(&mut self, text: &str, req: &FlowRequest) -> Result<Option<String>> {
        let written = crate::dictation::spoken_amounts::write_out(text);
        let result = self.rewrite(&written, &written, req);
        if matches!(result, Ok(Some(_))) || written == text || text.len() > SHORTEST_TO_HALVE {
            return result;
        }
        self.rewrite(text, &written, req)
    }

    /// One run of the model on `text`. `written` is the same text with its
    /// large amounts written out.
    fn rewrite(&mut self, text: &str, written: &str, req: &FlowRequest) -> Result<Option<String>> {
        if text.is_empty() {
            return Ok(Some(String::new()));
        }
        let (reusable, prompt) = prompt_parts(text, req, self.template);
        let max_tokens = rewrite_budget(text);
        let output = self.run_with_prefix(&prompt, Some(&reusable), max_tokens, 0.0)?;
        // Never paste a runaway generation or a wrong number; the plain
        // transcript is safer.
        if output_looks_broken(&output, text) {
            log::info!(
                "[LLM] Output rejected (loop or too long): {:?}",
                crate::app::log_file::spoken(&output.chars().take(120).collect::<String>())
            );
            return Ok(None);
        }
        let output = crate::dictation::spoken_amounts::restore(output, written);
        if !numbers_supported(&output, written) {
            log::info!(
                "[LLM] Output rejected (a number not in the transcript): {:?}",
                crate::app::log_file::spoken(&output)
            );
            return Ok(None);
        }
        if !answers_kept(&output, written) {
            log::info!(
                "[LLM] Output rejected (a yes or no was lost): {:?}",
                crate::app::log_file::spoken(&output)
            );
            return Ok(None);
        }
        Ok(Some(output))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Requires the installed FlowScribe model; runs native inference."]
    fn incomplete_generation_is_an_error_instead_of_a_successful_partial_rewrite() {
        let mut engine = LLMEngine::new(false).expect("FlowScribe must be installed");
        let req = FlowRequest {
            engine: "whisper".into(),
            level: "clean".into(),
            app: "generic".into(),
            vocab: vec![],
            prev: None,
        };
        let prompt = prompt_parts(
            "please send the complete meeting notes to the team tomorrow morning",
            &req,
            engine.template,
        )
        .1;
        let result = engine.run_with_options(&prompt, 1, 0.0);
        assert!(
            result.is_err(),
            "a one-token budget returned a partial rewrite: {result:?}"
        );
        let complete = engine.run_with_options(&prompt, 128, 0.0).unwrap();
        assert!(complete.to_lowercase().contains("tomorrow"), "{complete}");
    }

    #[test]
    #[ignore = "Requires the installed FlowScribe model; runs native inference."]
    fn a_reused_prompt_start_gives_the_same_rewrite_as_a_fresh_prefill() {
        let use_gpu = std::env::var("FLOWSCRIBE_TEST_GPU").is_ok();
        let mut reusing = LLMEngine::new(use_gpu).expect("FlowScribe must be installed");
        let mut fresh = LLMEngine::new(use_gpu).expect("FlowScribe must be installed");
        let req = |prev: Option<&str>| FlowRequest {
            engine: "granite".into(),
            level: "clean".into(),
            app: "slack".into(),
            vocab: (0..30)
                .map(|i| format!("Term{i}"))
                .chain(["Taurscribe".into(), "Priya".into()])
                .collect(),
            prev: prev.map(Into::into),
        };
        let dictations = [
            ("um so can you send priya the uh the pricing sheet by friday", None),
            (
                "actually make that thursday not friday",
                Some("Can you send Priya the pricing sheet by Friday?"),
            ),
            (
                "the taurscribe build is green lets ship it",
                Some("Make that Thursday, not Friday."),
            ),
        ];
        for (text, prev) in dictations {
            let (reusable, prompt) = prompt_parts(text, &req(prev), reusing.template);
            let start = std::time::Instant::now();
            let reused = reusing.run_with_prefix(&prompt, Some(&reusable), 128, 0.0).unwrap();
            let reused_ms = start.elapsed().as_millis();
            let start = std::time::Instant::now();
            // Read in the same two parts, as rounding differs between splits.
            fresh.model_context.lock_or_recover().prefix = None;
            let expected = fresh.run_with_prefix(&prompt, Some(&reusable), 128, 0.0).unwrap();
            let fresh_ms = start.elapsed().as_millis();
            println!("reused {reused_ms} ms, fresh {fresh_ms} ms: {reused:?}");
            assert_eq!(reused, expected);
        }
        let held = reusing.model_context.lock_or_recover();
        assert!(held.prefix.as_ref().is_some_and(|p| p.tokens.len() > 50));
    }

    /// Rendered by Qwen3.5's own chat template (enable_thinking=False) from the
    /// training code's make_prompt; the app must send exactly this.
    #[test]
    fn prompts_match_the_training_templates() {
        let req = FlowRequest {
            engine: "granite".into(),
            level: "formatted".into(),
            app: "email".into(),
            vocab: vec!["Tauri".into(), "Jane".into()],
            prev: Some("Hi team.".into()),
        };
        let expected = "<|im_start|>system\nYou are FlowScribe. Rewrite the dictation in <text> as the speaker meant it, following the tags. Output only the result.<|im_end|>\n<|im_start|>user\n<engine=granite> <level=formatted> <app=email> <vocab=Tauri; Jane>\n<prev>Hi team.</prev>\n<text>um lets ship the tory build friday</text><|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\n";
        let text = "um lets ship the tory build friday";
        assert_eq!(prompt_parts(text, &req, ChatTemplate::Qwen).1, expected);
        // Granite 4.0's own chat template, which FlowScribe 350M was trained on.
        let expected = "<|start_of_role|>system<|end_of_role|>You are FlowScribe. Rewrite the dictation in <text> as the speaker meant it, following the tags. Output only the result.<|end_of_text|>\n<|start_of_role|>user<|end_of_role|><engine=granite> <level=formatted> <app=email> <vocab=Tauri; Jane>\n<prev>Hi team.</prev>\n<text>um lets ship the tory build friday</text><|end_of_text|>\n<|start_of_role|>assistant<|end_of_role|>";
        assert_eq!(prompt_parts(text, &req, ChatTemplate::Granite).1, expected);
    }

    #[test]
    fn the_old_model_serves_until_the_new_one_is_installed() {
        let models = crate::app::test_support::TempDir::new();
        let install = |dir: &str, file: &str| {
            std::fs::create_dir_all(models.path().join(dir)).unwrap();
            std::fs::write(models.path().join(dir).join(file), "").unwrap();
        };
        assert!(installed_in(models.path()).is_none());
        install(V3_DIR, V3_FILENAME);
        assert_eq!(installed_in(models.path()).unwrap().1, ChatTemplate::Qwen);
        install(MODEL_DIR, MODEL_FILENAME);
        assert_eq!(installed_in(models.path()).unwrap().1, ChatTemplate::Granite);
    }

    #[test]
    fn long_text_is_split_between_sentences_and_loses_nothing() {
        let fits = |piece: &str| piece.len() <= 60;
        for text in [
            "Send the report by Friday. Then call Priya about the budget. She has the numbers! Is that fine? Good."
                .to_string(),
            "um so we should uh send the report to the team by friday "
                .repeat(9)
                .trim()
                .to_string(),
            "今日はいい天気ですね。散歩に行きましょう。".repeat(6),
            "あ".repeat(100),
            "one two  three\n".repeat(20),
        ] {
            let pieces = split_to_fit(&text, &fits);
            assert!(pieces.len() > 1 && pieces.iter().all(|p| fits(p)), "{pieces:?}");
            assert_eq!(pieces.concat(), text);
            // Never inside a word.
            assert!(
                !text.is_ascii()
                    || pieces[..pieces.len() - 1]
                        .iter()
                        .all(|p| p.ends_with(char::is_whitespace)),
                "{pieces:?}"
            );
        }
        let sentences = "Send the report by Friday. Then call Priya about the budget.";
        assert_eq!(
            split_to_fit(sentences, &|p| p.len() < 40),
            ["Send the report by Friday. ", "Then call Priya about the budget."]
        );
        assert_eq!(split_to_fit("short", &fits), ["short"]);
        assert_eq!(split_to_fit("", &|_| false), [""]);
        assert_eq!(split_to_fit("x", &|_| false), ["x"]);
    }

    /// From about 3,750 characters the model refused the text, and it was
    /// pasted as heard without a word about it.
    #[test]
    #[ignore = "Requires the installed FlowScribe model; runs native inference."]
    fn a_long_dictation_is_cleaned() {
        let mut engine =
            LLMEngine::new(std::env::var("FLOWSCRIBE_TEST_GPU").is_ok()).expect("FlowScribe must be installed");
        let req = FlowRequest {
            engine: "granite".into(),
            level: "clean".into(),
            app: "generic".into(),
            vocab: vec![],
            prev: None,
        };
        // About six minutes of speech as Granite writes it: no punctuation, and
        // an "um" or "uh" every 13 words.
        let text = include_str!("../../tests/fixtures/long_dictation.txt");
        let filler = |w: &&str| matches!(w.trim_matches([',', '.']).to_lowercase().as_str(), "um" | "uh");
        let spoken = text.split_whitespace().filter(|w| !filler(w)).count();
        let start = std::time::Instant::now();
        let cleaned = engine.clean_transcript(text, &req).unwrap();
        println!(
            "{} -> {} chars in {:?}: {cleaned}",
            text.len(),
            cleaned.len(),
            start.elapsed()
        );
        assert_eq!(cleaned.split_whitespace().filter(filler).count(), 0, "{cleaned}");
        let kept = cleaned.split_whitespace().count();
        assert!(kept * 100 >= spoken * 97, "{kept} of {spoken} words kept: {cleaned}");
        assert!(cleaned.to_lowercase().ends_with("tells you something."), "{cleaned}");
    }

    #[test]
    fn a_cut_in_a_sentence_leaves_no_trace() {
        let join = |before: &str, cleaned: &str, piece: &str, output: &str| {
            let mut text = cleaned.to_string();
            append_piece(&mut text, before, output, piece);
            text
        };
        let halves = ("put the money we save into the ", "um workshop on the second day");
        assert_eq!(
            join(
                halves.0,
                "Put the money we save into the.",
                halves.1,
                "Workshop on the second day."
            ),
            "Put the money we save into the workshop on the second day."
        );
        // After a real sentence end nothing changes.
        assert_eq!(
            join("It is done. ", "It is done.", "we ship friday", "We ship Friday."),
            "It is done. We ship Friday."
        );
        // Nor do names the speech model capitalised, or "I".
        assert_eq!(
            join("then i asked ", "Then I asked.", "Priya about it", "Priya about it."),
            "Then I asked Priya about it."
        );
        assert_eq!(
            join("and then ", "And then.", "i left early", "I left early."),
            "And then I left early."
        );
        // The first piece, and text without spaces.
        assert_eq!(join("", "", "so we did", "So we did."), "So we did.");
        assert_eq!(
            join("明日の会議は", "明日の会議は。", "三時から", "三時から。"),
            "明日の会議は三時から。"
        );
    }

    #[test]
    fn repeating_a_whole_line_is_a_loop() {
        let ids = |ids: &mut dyn Iterator<Item = i32>| ids.map(LlamaToken::new).collect::<Vec<_>>();
        let none = |_| String::new();
        assert!(!is_looping(&ids(&mut (0..600)), none));
        // A line of 40 tokens, something else, and the same line again.
        let looped = ids(&mut (0..500).chain(1000..1040).chain(2000..2030).chain(1000..1040));
        assert!(is_looping(&looped, none));
        // A phrase said twice is not.
        let twice = ids(&mut (0..100).chain(1000..1015).chain(200..300).chain(1000..1015));
        assert!(!is_looping(&twice, none));
        assert!(is_looping(&ids(&mut (0..50).chain([7, 8, 7, 8, 7, 8, 7, 8])), none));
    }

    #[test]
    #[ignore = "Requires the installed FlowScribe model; runs native inference."]
    fn large_amounts_are_cleaned() {
        let gpu = std::env::var("FLOWSCRIBE_TEST_GPU").is_ok();
        let mut engine = LLMEngine::new(gpu).expect("FlowScribe must be installed");
        let req = FlowRequest {
            engine: "qwen3".into(),
            level: "clean".into(),
            app: "notes".into(),
            vocab: vec![],
            prev: None,
        };
        for (said, amounts) in [
            (
                "um the budget is uh five million dollars and we ship on friday",
                &["$5 million"][..],
            ),
            (
                "um we raised two point five million dollars last year",
                &["$2.5 million"],
            ),
            (
                "um they spent three million dollars on ads and it did nothing",
                &["$3 million"],
            ),
            ("um revenue was up to one billion dollars", &["$1 billion"]),
            (
                "it grew by um fifteen percent to forty million users",
                &["15%", "40 million"],
            ),
            ("we need uh twenty five hundred dollars by march", &["$2,500"]),
            ("um the rent is eighteen hundred a month plus uh utilities", &["1800"]),
            ("um it is five to ten million dollars", &["$5 to $10 million"]),
            // Written out, this one makes the model repeat itself.
            (
                "so uh sales went from three hundred thousand to one point four million in two years",
                &["300,000", "1.4 million"],
            ),
        ] {
            let cleaned = engine.clean_transcript(said, &req).expect("cleaned");
            assert!(
                !cleaned.contains("um ") && !cleaned.contains("uh "),
                "{said} => {cleaned}"
            );
            for amount in amounts {
                // The model may add the comma a plain number is written without.
                let plain = !amount.contains(',') && cleaned.replace(',', "").contains(amount);
                assert!(cleaned.contains(amount) || plain, "{said} => {cleaned}");
            }
        }
    }

    /// A token per character, as the model writes digits.
    fn loops_on(text: &str) -> bool {
        let tokens: Vec<LlamaToken> = text.chars().map(|c| LlamaToken::new(c as i32)).collect();
        (1..=tokens.len()).any(|end| {
            is_looping(&tokens[..end], |token| {
                char::from_u32(token.0 as u32).unwrap_or_default().to_string()
            })
        })
    }

    #[test]
    fn numbers_with_repeated_digits_are_not_a_loop() {
        for written in [
            "We shipped 10000 units.",
            "Call 555-5555 after lunch.",
            "The gate code is 0000.",
            "Flat 1111, Park Avenue.",
            "Invoice 100000123 is due.",
            "The PIN is 12121212.",
            "It costs $20,000,000.",
            "Account 0000 0000 0000 0000.",
        ] {
            assert!(!loops_on(written), "{written}");
        }
        assert!(!output_looks_broken(
            "Card 0000 0000 0000 0000",
            "card zero zero zero zero zero zero zero zero zero zero zero zero zero zero zero zero"
        ));
        assert!(output_looks_broken(&"12 ".repeat(8), &"twelve ".repeat(8)));
    }

    #[test]
    fn a_model_stuck_on_digits_or_punctuation_is_still_stopped() {
        for written in [
            format!("Code {}", "0".repeat(40)),
            format!("It is {}", "12".repeat(20)),
            format!("It is {}", "5-".repeat(20)),
            format!("Wait{}", ".".repeat(8)),
            "no no no no no".to_string(),
        ] {
            assert!(loops_on(&written), "{written}");
        }
    }

    #[test]
    fn correct_digits_for_spoken_numbers_pass_the_check() {
        let mut rejected = Vec::new();
        for (written, said) in [
            ("The meeting is in room 402.", "the meeting is in room four oh two"),
            ("It opened in 1905.", "it opened in nineteen oh five"),
            ("Flight 103 is late.", "flight one oh three is late"),
            ("Meet at 3:05.", "meet at three oh five"),
            ("Back in the 1990s.", "back in the nineteen nineties"),
            ("He grew up in the 80s.", "he grew up in the eighties"),
            ("Built in the 1800s.", "built in the eighteen hundreds"),
            ("Let's meet at 4:30.", "lets meet at half past four"),
            ("The call is at 3:15.", "the call is at quarter past three"),
            ("The train leaves at 8:45.", "the train leaves at quarter to nine"),
            ("Order a 12-pack.", "order a dozen pack"),
            ("Buy 24 eggs and 6 rolls.", "buy two dozen eggs and half a dozen rolls"),
            ("Dial 555-0142.", "dial five five five oh one four two"),
            ("Gate 55.", "gate double five"),
            ("Agent 007.", "agent double oh seven"),
            (
                "My number is 5551234.",
                "my number is five five five one two three four",
            ),
            ("The PIN is 472916.", "the pin is four seven two nine one six"),
            ("The PIN is 472916.", "the pin is four, seven, two, nine, one, six"),
            ("Oh, 9:30 works.", "oh nine thirty works"),
            ("Oh, 25 people came.", "oh twenty five people came"),
        ] {
            if !numbers_supported(written, said) {
                rejected.push(format!("{written:?} for {said:?}"));
            }
        }
        assert!(rejected.is_empty(), "rejected:\n{}", rejected.join("\n"));
    }

    #[test]
    fn a_lost_yes_or_no_fails_the_check() {
        assert!(!answers_kept("No, maybe tomorrow.", "Yes. Yes. No. Maybe tomorrow."));
        assert!(!answers_kept("Tomorrow works.", "No. Tomorrow works."));
        assert!(!answers_kept("", "Yes"));
        assert!(!answers_kept(
            "I know yesterday was bad.",
            "Yes. No! I know yesterday was bad."
        ));
        assert!(answers_kept(
            "Yes, yes, no, maybe tomorrow.",
            "Yes. Yes. No. Maybe tomorrow."
        ));
        assert!(answers_kept("YES! Ship it.", "yes. ship it"));
        assert!(answers_kept("Meet Wednesday.", "meet tuesday no wait wednesday"));
        assert!(answers_kept("Send it.", "Um. Send it."));
    }

    #[test]
    fn numbers_that_were_not_said_fail_the_check() {
        let mut accepted = Vec::new();
        for (written, said) in [
            (
                "My flight is one 3 and its late.",
                "my flight is one oh three and its late",
            ),
            ("The room is 42.", "the room is four oh two"),
            ("It opened in 1950.", "it opened in nineteen oh five"),
            ("Let's meet at 4:15.", "lets meet at half past four"),
            ("Gate 5555.", "gate double five"),
            ("It is $12.50.", "it is one thousand two hundred and fifty"),
            ("The PIN is 472916.", "the pin is four seven two. nine one six"),
            ("Order 21.", "order two dozen"),
            ("We need 30 chairs.", "lets meet at half past four"),
        ] {
            if numbers_supported(written, said) {
                accepted.push(format!("{written:?} for {said:?}"));
            }
        }
        assert!(accepted.is_empty(), "accepted:\n{}", accepted.join("\n"));
    }

    #[test]
    #[ignore = "Requires the installed FlowScribe model; runs native inference."]
    fn dictations_holding_numbers_with_repeated_digits_are_cleaned() {
        let gpu = std::env::var("FLOWSCRIBE_TEST_GPU").is_ok();
        let mut engine = LLMEngine::new(gpu).expect("FlowScribe must be installed");
        let req = FlowRequest {
            engine: "granite".into(),
            level: "clean".into(),
            app: "notes".into(),
            vocab: vec![],
            prev: None,
        };
        let mut failed = Vec::new();
        for said in [
            "um can you call me back on 555-5555 after lunch",
            "so uh the gate code is 0000",
            "um we shipped 10000 units in march",
            "uh the flat is at 1111 park avenue",
        ] {
            match engine.clean_transcript(said, &req) {
                Ok(cleaned) => println!("{said:?} => {cleaned:?}"),
                Err(error) => failed.push(format!("{said:?}: {error}")),
            }
        }
        assert!(failed.is_empty(), "left uncleaned:\n{}", failed.join("\n"));
    }

    #[test]
    #[ignore = "Requires the installed FlowScribe model; runs native inference."]
    fn a_long_spoken_amount_is_pasted_whole() {
        let gpu = std::env::var("FLOWSCRIBE_TEST_GPU").is_ok();
        let mut engine = LLMEngine::new(gpu).expect("FlowScribe must be installed");
        let req = FlowRequest {
            engine: "granite".into(),
            level: "clean".into(),
            app: "notes".into(),
            vocab: vec![],
            prev: None,
        };
        for (said, amount) in [
            (
                "um we raised two million five hundred thousand two hundred dollars",
                2_500_200,
            ),
            (
                "um the total came to three million two hundred thousand five hundred dollars",
                3_200_500,
            ),
        ] {
            let cleaned = engine.clean_transcript(said, &req).unwrap();
            println!("{said:?} => {cleaned:?}");
            assert!(ordered_numbers(&cleaned).contains(&amount), "{said} => {cleaned}");
        }
    }

    #[test]
    fn broken_outputs_are_detected() {
        assert!(output_looks_broken("Um, I, I, I, I, I, I", "um i think"));
        assert!(output_looks_broken(
            "the car is making a car is making a car is making a car is making a",
            "the car is making a noise"
        ));
        assert!(!output_looks_broken(
            "Send the invoice to finance.",
            "um send the the invoice to finance"
        ));
        assert!(!output_looks_broken("I I think so.", "i i think so"));
        let t = |v: &[i32]| v.iter().map(|&x| LlamaToken::new(x)).collect::<Vec<_>>();
        let words = |_| " word".to_string();
        assert!(is_looping(&t(&[5, 9, 9, 9, 9]), words));
        assert!(is_looping(&t(&[1, 2, 3, 1, 2, 3, 1, 2, 3, 1, 2, 3]), words));
        assert!(!is_looping(&t(&[1, 2, 3, 4, 5, 6]), words));
    }

    #[test]
    fn number_guard_matches_prototype() {
        let cases = [
            ("25% reduction", "twenty five percent reduction", true),
            ("20% reduction", "twenty five percent reduction", false),
            (
                "$2,345.60 by the 28th",
                "two thousand three hundred and forty five dollars and sixty cents by the twenty eighth",
                true,
            ),
            (
                "$2,300 by the 28th",
                "two thousand three hundred and forty five dollars and sixty cents by the twenty eighth",
                false,
            ),
            ("October 2025", "october twenty twenty five", true),
            ("October 2020", "october twenty twenty five", false),
            ("at 3:30", "at three thirty", true),
            ("api-7f92b", "api dash seven f nine two b", true),
            (
                "5-minute warm-up, 3 sets of 12",
                "five minute warm up three sets of twelve",
                true,
            ),
            ("1,500 dollars", "fifteen hundred dollars", true),
            ("a 100 people", "a hundred people", true),
            ("from $5,000 to $7,000", "from $5,000 to $7,000", true),
            ("Friday at 4:00", "friday at four", true),
            ("Send the invoice to finance.", "um send the invoice to finance", true),
            // A number and its scale in words are one amount.
            ("The budget is $5 million.", "the budget is five million dollars", true),
            ("The budget is $6 million.", "the budget is five million dollars", false),
            ("The budget is $5 billion.", "the budget is five million dollars", false),
            ("The budget is $5.", "the budget is five million dollars", false),
            (
                "a $2.75 million round",
                "a two point seven five million dollar round",
                true,
            ),
            (
                "a $2.85 million round",
                "a two point seven five million dollar round",
                false,
            ),
            ("5.2 million users", "five million two hundred thousand users", true),
            ("25 thousand people", "twenty five thousand people", true),
            ("It is $5M.", "it is five million dollars", true),
            ("It is $5K.", "it is five million dollars", false),
            ("It is $5.", "it is $5 million", false),
            ("$3,000 for 3,000 people", "$3 million for three thousand people", false),
            ("3,000 of 3,000 people", "three thousand of three thousand people", true),
        ];
        for (out, inp, want) in cases {
            assert_eq!(numbers_supported(out, inp), want, "{out} <- {inp}");
        }
    }

    #[test]
    fn spoken_numbers_are_read_in_order() {
        assert_eq!(ordered_numbers("two thousand three hundred and forty five"), vec![2345]);
        assert_eq!(ordered_numbers("one million two hundred thousand"), vec![1_200_000]);
        assert_eq!(
            ordered_numbers("two billion three million four thousand"),
            vec![2_003_004_000]
        );
        assert_eq!(
            ordered_numbers("one million, two million. three billion"),
            vec![1_000_000, 2_000_000, 3_000_000_000]
        );
        assert_eq!(
            ordered_numbers("$5 million, 2.75 million, 40 users"),
            vec![5_000_000, 2_750_000, 40]
        );
        assert_eq!(ordered_numbers("a hundred and five"), vec![105]);
        assert_eq!(ordered_numbers("three thirty"), vec![3, 30]);
        assert_eq!(ordered_numbers("twenty twenty five"), vec![20, 25]);
        assert_eq!(ordered_numbers("the 3rd of $1,250.75"), vec![3, 1250, 75]);
        assert_eq!(ordered_numbers("twenty-one"), vec![21]);
        assert_eq!(ordered_numbers("no numbers here"), Vec::<u64>::new());
    }

    #[test]
    fn huge_spoken_numbers_do_not_overflow() {
        let words = vec!["hundred"; 40].join(" ");
        assert_eq!(ordered_numbers(&format!("one {words}")), vec![u64::MAX]);
        let billions = vec!["nine hundred ninety nine billion"; 30].join(" ");
        assert!(!ordered_numbers(&billions).is_empty());
        assert!(!numbers_supported("5", &format!("one {words}")));
    }

    #[test]
    fn number_guard_edge_cases() {
        // Leading zeros and a bare "0" are fine; digits glued to letters still count.
        assert!(numbers_supported("Room 007", "room zero zero seven"));
        assert!(numbers_supported("at 4:00", "at four"));
        assert!(!numbers_supported("v2 launch", "the launch"));
        // A trailing period or comma is punctuation, not a decimal.
        assert!(numbers_supported("I have 3.", "i have three"));
        assert!(numbers_supported("Buy 2, then 5.", "buy two then five"));
        // Wrong decimals are caught.
        assert!(!numbers_supported("$4.99", "four dollars ninety five"));
    }

    #[test]
    fn dotted_numbers_are_checked_one_group_at_a_time() {
        // Versions, addresses and dotted dates the transcript already contains.
        assert!(numbers_supported("Update to version 2.3.1.", "update to version 2.3.1"));
        assert!(numbers_supported("Ping 192.168.1.1 first.", "ping 192.168.1.1 first"));
        assert!(numbers_supported("Version 2.3.1", "version two point three point one"));
        assert_eq!(ordered_numbers("version 2.3.1"), vec![2, 3, 1]);
        // A changed group is still caught.
        assert!(!numbers_supported("Version 2.3.4", "version two point three point one"));
        // Zero cents are padding, like the minutes in "4:00".
        assert!(numbers_supported("It costs $4.00.", "it costs four dollars"));
    }

    proptest::proptest! {
        #[test]
        fn a_copy_of_the_input_always_passes_the_number_guard(text in "\\PC{0,80}") {
            proptest::prop_assert!(numbers_supported(&text, &text), "{}", text);
        }
    }

    #[test]
    fn broken_output_length_limit() {
        let input = "a".repeat(100);
        assert!(!output_looks_broken(&"b".repeat(200), &input));
        assert!(output_looks_broken(&"b".repeat(201), &input));
        assert!(!output_looks_broken("", ""));
        assert!(!is_looping(&[], |_| String::new()));
    }

    #[test]
    fn prompt_strips_tag_characters_and_limits_vocab() {
        let req = FlowRequest {
            engine: "whisper".into(),
            level: "clean".into(),
            app: "generic".into(),
            vocab: (0..50).map(|i| format!("<w{i}>")).chain(["  ".to_string()]).collect(),
            prev: Some("line one\n<b>two</b>  ".into()),
        };
        let p = prompt_parts("  hello  ", &req, ChatTemplate::Granite).1;
        assert!(p.contains("<vocab=w0; w1;"));
        assert!(p.contains("w39>") && !p.contains("w40"));
        assert!(p.contains("<prev>line one btwo/b</prev>"));
        assert!(p.contains("<text>hello</text>"));
        let bare = FlowRequest {
            vocab: vec![],
            prev: Some("   ".into()),
            ..req
        };
        let p = prompt_parts("x", &bare, ChatTemplate::Granite).1;
        assert!(!p.contains("<vocab=") && !p.contains("<prev>"));
    }

    #[test]
    fn legacy_styles_map_to_clean() {
        assert_eq!(level_for_style(Some("Verbatim")), "verbatim");
        assert_eq!(level_for_style(Some("Formatted")), "formatted");
        assert_eq!(level_for_style(Some("Casual")), "clean");
        assert_eq!(level_for_style(None), "clean");
    }
}
