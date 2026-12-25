import { expect, test } from "bun:test";
import { advanceWaveform } from "../../../src/dictation/waveform";

test("waveform shows short syllables and leaves quiet gaps between them", () => {
    let wave = Array(15).fill(0);
    wave = advanceWaveform(wave, 0.7);
    expect(wave[7]).toBeCloseTo(0.63);
    for (let i = 0; i < 4; i++) wave = advanceWaveform(wave, 0);
    expect(wave[7]).toBeLessThan(0.003);
    expect(Math.max(...wave)).toBeGreaterThan(0.6);
    wave = advanceWaveform(wave, 0.3);
    expect(wave[7]).toBeGreaterThan(0.25);
    expect(wave[7]).toBeLessThan(0.35);
    for (let i = 0; i < 30; i++) wave = advanceWaveform(wave, 0);
    expect(Math.max(...wave)).toBeLessThan(0.001);
});
test("invalid microphone samples cannot overfill the bars", () => {
    for (const sample of [NaN, Infinity, -5, 100]) {
        expect(advanceWaveform(Array(15).fill(0), sample).every(level => Number.isFinite(level) && level >= 0 && level <= 1)).toBe(true);
    }
});
