import { classifyModelId } from "./engineUtils";

/**
 * Formats a model size in MB to a human-readable string.
 */
export function formatSize(sizeMb: number): string {
  if (sizeMb >= 1024) return `${(sizeMb / 1024).toFixed(1)} GB`;
  return `${Math.round(sizeMb)} MB`;
}

/**
 * Converts a raw model filename/display_name into a human-readable label.
 *
 * Examples:
 *   ggml-small.en.bin → "Small"
 *   ggml-medium-q8_0.bin → "Medium (Fast)"
 */
export function beautifyModelName(rawName: string): string {
  const name = rawName
    .replace("Nemotron (Streaming)", "Nemotron Streaming")
    .replace("nemotron streaming", "Nemotron Streaming")
    .replace("ggml-", "")
    .replace(".bin", "")
    .replace("distil-", "Distil ")
    .replace("medium.en", "Medium")
    .replace("small.en", "Small")
    .replace("tiny.en", "Tiny")
    .replace("base.en", "Base")
    .replace("-q8_0", " (Fast)")
    .replace("-q5_1", " (Balanced)")
    .replace("nemotron", "Nemotron Streaming")
    .replace("granite", "")
    .replace("ctc-", "CTC ")
    .replace("tdt-", "TDT ")
    .replace("streaming", "Streaming")
    // Dashes and underscores become spaces, except inside quantization names
    // (Q5_1, Q8_0, Q4_K_M), which are shown as written.
    .replace(/\b[qQ]\d+(?:_[0-9a-zA-Z]+)+\b|[-_]/g, (m) => (m.length > 1 ? m.toUpperCase() : " "))
    .trim();
  return name
    .replace(/Nemotron Streaming\s+Streaming/gi, "Nemotron Streaming")
    .replace(/\b\w/g, l => l.toUpperCase());
}

/**
 * Converts a raw model ID into a human-readable display label.
 *
 * Examples:
 *   whisper-small-en-q5_1       → "Small EN"
 *   whisper-medium-en-q5_0      → "Medium EN"
 *   whisper-large-v3-turbo-q5_0 → "Large V3 Turbo"
 *   whisper-large-v3            → "Large V3"
 *   whisper-base-q5_1           → "Base"
 *   granite-tdt-0.6b-v2        → "TDT 0.6b V2"
 *   cohere-speech-3b-a800m     → "3b A800m"
 *   cohere-transcribe-2.0-nano → "Nano"
 *   cohere-transcribe-2.0      → "2B"
 */
export function formatModelDisplay(modelId: string | null | undefined): string | null {
    if (!modelId) return null;
    // Cohere Transcribe's sizes are named, not numbered.
    if (/^cohere-transcribe-[\d.]+-nano$/.test(modelId)) return 'Nano';
    if (/^cohere-transcribe-[\d.]+$/.test(modelId)) return '2B';

    const m = modelId
        .replace(/^whisper-/, '')
        .replace(/^granite-/, '')
        .replace(/^cohere-speech-/, '')
        .replace(/-q\d[\w]*$/i, '')  // strip quantization: -q5_1, -q5_0, -q4_k_m
        .replace(/-coreml$/, '');    // strip CoreML encoder suffix

    if (!m) return null;

    return m
        .split('-')
        .map(s => {
            const lower = s.toLowerCase();
            if (lower === 'en') return 'EN';
            if (lower === 'v3') return 'V3';
            if (lower === 'v2') return 'V2';
            if (lower === 'v1') return 'V1';
            if (lower === 'tdt') return 'TDT';
            return s.charAt(0).toUpperCase() + s.slice(1);
        })
        .join(' ');
}

/**
 * The family name a model is shown by outside Settings: "Granite",
 * "Cohere Transcribe", "Whisper", and for old history "Parakeet", "Qwen3", "Cohere". The full name goes in a tooltip.
 * The label comes from the same id table as `getEngineForModelId`.
 */
export function engineShortName(modelId: string | null | undefined): string | null {
    if (!modelId) return null;
    return classifyModelId(modelId).label;
}
