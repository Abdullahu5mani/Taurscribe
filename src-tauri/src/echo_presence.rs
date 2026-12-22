//! Tells whether the microphone really hears the callers.
//!
//! AEC3 assumes it does. With headphones, or a loopback, there is no echo to
//! find, and when both sides talk at once it turns the local voice down by up
//! to 14 dB and loses words. An echo is a delayed copy: the two tracks'
//! spectra then line up at one delay, block after block. Without one, no delay
//! stands out, whoever is talking.

use rustfft::{num_complex::Complex32, Fft, FftPlanner};
use std::sync::Arc;

/// Blocks are compared at 16 kHz: speech is all below 8 kHz.
const DECIMATE: usize = 3;
const BLOCK: usize = 8_192; // 0.51 s @ 16 kHz
/// Delays looked at. The echo can seem early, since the tracks are paired by
/// arrival, and comes late through a Bluetooth speaker.
const EARLIEST: usize = 1_600; // 100 ms
const LATEST: usize = 6_400; // 400 ms
/// How far a delay must stand out from the rest, in standard deviations. The
/// highest of 8,000 unrelated values is about 4.
const STANDS_OUT: f32 = 7.0;
/// Quieter than this, the callers are silent and nothing can be learned.
const CALLERS_TALK: f32 = 0.002;
/// Blocks of callers' talk without an echo before saying there is none: few at
/// the start, so the first words are safe, more once there has been an echo.
const SURE_AFTER: u32 = 2; // 1 s
const SURE_AFTER_AN_ECHO: u32 = 6; // 3 s
/// Weight of the past in the running average, about seven blocks.
const MEMORY: f32 = 0.85;
/// The voices' band. Outside it both tracks hold hum, offsets and the edges of
/// their own filters, whose phases agree without any echo.
const BAND_HZ: std::ops::Range<usize> = 250..4_000;

pub(crate) struct EchoPresence {
    forward: Arc<dyn Fft<f32>>,
    inverse: Arc<dyn Fft<f32>>,
    mic: Vec<f32>,
    sys: Vec<f32>,
    /// The part of a 48 kHz sample group left from the last call.
    partial: (f32, f32, usize),
    /// The running average of the whitened cross-spectrum.
    average: Vec<Complex32>,
    without_echo: u32,
    heard: bool,
    /// `heard` comes from the sound, no longer only assumed.
    known: bool,
    /// There has been an echo in this recording.
    ever: bool,
}

impl EchoPresence {
    pub(crate) fn new() -> Self {
        let mut planner = FftPlanner::new();
        Self {
            forward: planner.plan_fft_forward(BLOCK * 2),
            inverse: planner.plan_fft_inverse(BLOCK * 2),
            mic: Vec::with_capacity(BLOCK),
            sys: Vec::with_capacity(BLOCK),
            partial: (0.0, 0.0, 0),
            average: vec![Complex32::default(); BLOCK * 2],
            without_echo: 0,
            heard: true,
            known: false,
            ever: false,
        }
    }

    /// Whether to take the microphone for one that hears the callers. True
    /// until enough of their talk has gone by without an echo.
    pub(crate) fn heard(&self) -> bool {
        self.heard
    }

    /// Whether `heard` is known, or still to be learned from the callers' talk.
    pub(crate) fn known(&self) -> bool {
        self.known
    }

    /// Takes equal spans of both tracks at 48 kHz.
    pub(crate) fn listen(&mut self, mic: &[f32], sys: &[f32]) {
        for (&m, &s) in mic.iter().zip(sys) {
            self.partial.0 += m;
            self.partial.1 += s;
            self.partial.2 += 1;
            if self.partial.2 == DECIMATE {
                self.mic.push(self.partial.0 / DECIMATE as f32);
                self.sys.push(self.partial.1 / DECIMATE as f32);
                self.partial = (0.0, 0.0, 0);
                if self.mic.len() == BLOCK {
                    self.compare();
                    self.mic.clear();
                    self.sys.clear();
                }
            }
        }
    }

    fn compare(&mut self) {
        let power = |track: &[f32]| (track.iter().map(|v| v * v).sum::<f32>() / track.len() as f32).sqrt();
        // A silent or muted microphone has no echo, but may be unmuted later.
        if power(&self.sys) < CALLERS_TALK || power(&self.mic) < 1e-5 {
            return;
        }
        let spectrum = |track: &[f32], fft: &Arc<dyn Fft<f32>>| {
            let mut out: Vec<Complex32> = track.iter().map(|&v| Complex32::new(v, 0.0)).collect();
            out.resize(BLOCK * 2, Complex32::default());
            fft.process(&mut out);
            out
        };
        let mic = spectrum(&self.mic, &self.forward);
        let sys = spectrum(&self.sys, &self.forward);
        // Only the phase counts: loudness and the room's colour do not.
        let bin = |hz: usize| hz * BLOCK * 2 / 16_000;
        let voices = bin(BAND_HZ.start)..bin(BAND_HZ.end);
        for (at, (average, (m, s))) in self.average.iter_mut().zip(mic.iter().zip(&sys)).enumerate() {
            if !voices.contains(&at.min(BLOCK * 2 - at)) {
                continue;
            }
            let cross = m * s.conj();
            let size = cross.norm();
            let phase = if size > 1e-12 {
                cross / size
            } else {
                Complex32::default()
            };
            *average = *average * MEMORY + phase * (1.0 - MEMORY);
        }
        #[cfg(test)]
        tests::SCORES.with_borrow_mut(|scores| scores.push(self.stands_out()));
        if self.stands_out() >= STANDS_OUT {
            self.without_echo = 0;
            (self.heard, self.known, self.ever) = (true, true, true);
        } else {
            self.without_echo += 1;
            if self.without_echo >= if self.ever { SURE_AFTER_AN_ECHO } else { SURE_AFTER } {
                (self.heard, self.known) = (false, true);
            }
        }
    }

    /// How far the likeliest delay stands out from the others.
    fn stands_out(&self) -> f32 {
        let mut delays = self.average.clone();
        self.inverse.process(&mut delays);
        let looked_at = || {
            delays[..LATEST]
                .iter()
                .chain(&delays[BLOCK * 2 - EARLIEST..])
                .map(|v| v.re)
        };
        let count = (LATEST + EARLIEST) as f32;
        let mean = looked_at().sum::<f32>() / count;
        let spread = (looked_at().map(|v| (v - mean).powi(2)).sum::<f32>() / count).sqrt();
        let highest = looked_at().map(|v| (v - mean).abs()).fold(0.0, f32::max);
        if spread > 0.0 {
            highest / spread
        } else {
            0.0
        }
    }
}

#[cfg(test)]
#[path = "echo_presence_tests.rs"]
mod tests;
