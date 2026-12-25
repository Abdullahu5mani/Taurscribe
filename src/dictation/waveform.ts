/** One 50 ms sample enters in the middle; older samples travel outwards.
 * Only smooth the incoming sample. Smoothing neighbours smears words into a wall. */
export function advanceWaveform(previous: number[], input: number): number[] {
    const mid = Math.floor(previous.length / 2);
    const level = Number.isFinite(input) ? Math.max(0, Math.min(1, input)) : 0;
    const alpha = level > previous[mid] ? 0.9 : 0.75;
    return previous.map((_, i) => i === mid
        ? previous[mid] + alpha * (level - previous[mid])
        : previous[i < mid ? i + 1 : i - 1]);
}
