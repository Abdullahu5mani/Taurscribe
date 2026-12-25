import { describe, expect, test } from "bun:test";
import { beautifyModelName, engineShortName, formatModelDisplay, formatSize } from "../../../src/models/modelDisplay";
import { getEngineForModelId } from "../../../src/models/engineUtils";
import { levelToPercent } from "../../../src/shared/audioLevel";
import { formatTimeoutLabel } from "../../../src/models/useAutoUnload";

describe("beautifyModelName", () => {
  test("turns ggml filenames into short labels", () => {
    expect(beautifyModelName("ggml-small.en.bin")).toBe("Small");
    expect(beautifyModelName("ggml-medium-q8_0.bin")).toBe("Medium (Fast)");
    expect(beautifyModelName("ggml-tiny.en-q5_1.bin")).toBe("Tiny (Balanced)");
  });

  test("replaces every dash and underscore, not just the first", () => {
    expect(beautifyModelName("ggml-large-v3-turbo-q5_0.bin")).toBe("Large V3 Turbo Q5_0");
    expect(beautifyModelName("some_model-name_here")).toBe("Some Model Name Here");
  });

  test("keeps quantization names as written", () => {
    expect(beautifyModelName("Base English (Q5_1)")).toBe("Base English (Q5_1)");
    expect(beautifyModelName("Qwen3 ASR (q4_k_m)")).toBe("Qwen3 ASR (Q4_K_M)");
  });

  test("keeps backend display names readable", () => {
    expect(beautifyModelName("Large V3 Turbo Multilingual")).toBe("Large V3 Turbo Multilingual");
    expect(beautifyModelName("Granite Speech 5 (470M)")).toBe("Granite Speech 5 (470M)");
  });
});

describe("formatModelDisplay", () => {
  test.each([
    ["whisper-small-en-q5_1", "Small EN"],
    ["whisper-medium-en-q5_0", "Medium EN"],
    ["whisper-large-v3-turbo-q5_0", "Large V3 Turbo"],
    ["whisper-large-v3", "Large V3"],
    ["whisper-base-q5_1", "Base"],
    ["whisper-tiny-en-coreml", "Tiny EN"],
    ["granite-tdt-0.6b-v2", "TDT 0.6b V2"],
    ["cohere-transcribe-2.0-nano", "Nano"],
    ["cohere-transcribe-2.0", "2B"],
  ])("%s -> %s", (id, label) => {
    expect(formatModelDisplay(id)).toBe(label);
  });

  test("returns null for missing ids", () => {
    expect(formatModelDisplay(null)).toBeNull();
    expect(formatModelDisplay(undefined)).toBeNull();
    expect(formatModelDisplay("")).toBeNull();
    expect(formatModelDisplay("whisper-")).toBeNull();
  });
});

test("formatSize switches to GB at 1024 MB", () => {
  expect(formatSize(0)).toBe("0 MB");
  expect(formatSize(487.4)).toBe("487 MB");
  expect(formatSize(1024)).toBe("1.0 GB");
  expect(formatSize(1536)).toBe("1.5 GB");
});

test("getEngineForModelId maps id prefixes to engines", () => {
  expect(getEngineForModelId("whisper-base-en")).toBe("whisper");
  expect(getEngineForModelId("granite-speech-5-nc")).toBe("granite");
  expect(getEngineForModelId("cohere-transcribe-2.0-nano")).toBe("cohere2");
  expect(getEngineForModelId("cohere-transcribe-2.0")).toBe("cohere2");
  // Retired engines and the old Cohere speech ids only label history; nothing loads them.
  expect(getEngineForModelId("qwen3-asr-0.6b")).toBeNull();
  expect(getEngineForModelId("parakeet-tdt-0.6b-v3")).toBeNull();
  expect(getEngineForModelId("cohere-speech-3b-a800m")).toBeNull();
  expect(getEngineForModelId("flowscribe-qwen3.5-0.8b-v3")).toBeNull();
  expect(getEngineForModelId("")).toBeNull();
});

test("engine short names keep Whisper for ggml and distil, Granite for granite-tdt, old Qwen3 and Parakeet history, and Cohere", () => {
  expect(engineShortName("ggml-small.en.bin")).toBe("Whisper");
  expect(engineShortName("ggml-large-v3-turbo.bin")).toBe("Whisper");
  expect(engineShortName("distil-medium.en")).toBe("Whisper");
  expect(engineShortName("distil-large-v3")).toBe("Whisper");
  expect(engineShortName("granite-tdt-0.6b-v2")).toBe("Granite");
  expect(engineShortName("qwen3-asr-0.6b")).toBe("Qwen3");
  expect(engineShortName("qwen-asr")).toBe("Qwen3");
  expect(engineShortName("parakeet-tdt-0.6b-v3")).toBe("Parakeet");
  expect(engineShortName("cohere-speech-3b-a800m")).toBe("Cohere");
  expect(engineShortName("cohere-transcribe-2.0-nano")).toBe("Cohere Transcribe");
});

test("granite-tdt stays the granite engine", () => {
  expect(getEngineForModelId("granite-tdt-0.6b-v2")).toBe("granite");
  expect(getEngineForModelId("granite-tdt-0.6b-v3")).toBe("granite");
});

describe("levelToPercent", () => {
  test("maps -60..0 dBFS onto 0..100", () => {
    expect(levelToPercent(1)).toBe(100);
    expect(levelToPercent(0.001)).toBe(0);
    expect(levelToPercent(0.01)).toBe(33);
    expect(levelToPercent(0.1)).toBe(67);
  });

  test("clamps out-of-range and invalid input", () => {
    expect(levelToPercent(0)).toBe(0);
    expect(levelToPercent(-0.5)).toBe(0);
    expect(levelToPercent(Number.NaN)).toBe(0);
    expect(levelToPercent(1e-9)).toBe(0);
    expect(levelToPercent(5)).toBe(100);
  });
});

describe("auto-unload labels", () => {
  test("formatTimeoutLabel names presets and rounds other values", () => {
    expect(formatTimeoutLabel(0)).toBe("Never");
    expect(formatTimeoutLabel(1)).toBe("Instant");
    expect(formatTimeoutLabel(1800)).toBe("30m");
    expect(formatTimeoutLabel(45)).toBe("45s");
    expect(formatTimeoutLabel(120)).toBe("2m");
    expect(formatTimeoutLabel(7200)).toBe("2h");
  });
});
