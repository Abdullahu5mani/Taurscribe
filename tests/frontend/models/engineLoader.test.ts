import { beforeEach, describe, expect, mock, test } from "bun:test";

type Call = { cmd: string; args?: Record<string, unknown> };
let calls: Call[] = [];
let responses: Record<string, unknown> = {};

// Keep the real module's other exports: mock.module is process-wide, and later
// test files import modules (plugin-store) that need e.g. transformCallback.
const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({
  ...realCore,
  invoke: async (cmd: string, args?: Record<string, unknown>) => {
    calls.push({ cmd, args });
    const r = responses[cmd];
    return typeof r === "function" ? (r as (a?: unknown) => unknown)(args) : r;
  },
}));

const { ensureEngineModel, isEngineModelLoaded, loadEngineModel } = await import("../../../src/models/engineLoader");

beforeEach(() => {
  calls = [];
  responses = {};
});

describe("isEngineModelLoaded", () => {
  test("whisper compares the loaded model id", async () => {
    responses.get_current_model = " small.en ";
    expect(await isEngineModelLoaded("whisper", "small.en")).toBe(true);
    expect(await isEngineModelLoaded("whisper", "base.en")).toBe(false);
    responses.get_current_model = null;
    expect(await isEngineModelLoaded("whisper", "small.en")).toBe(false);
  });

  test("granite and cohere2 read their status commands", async () => {
    responses.get_granite_status = { loaded: true, model_id: "granite-speech-5-nc" };
    expect(await isEngineModelLoaded("granite", "granite-speech-5-nc")).toBe(true);
    responses.get_cohere2_status = { loaded: false, model_id: null };
    expect(await isEngineModelLoaded("cohere2", "cohere-transcribe-2.0-nano")).toBe(false);
    responses.get_cohere2_status = { loaded: true, model_id: "cohere-transcribe-2.0-nano" };
    expect(await isEngineModelLoaded("cohere2", "cohere-transcribe-2.0-nano")).toBe(true);
    expect(await isEngineModelLoaded("cohere2", "cohere-transcribe-2.0")).toBe(false);
    expect(calls.map((c) => c.cmd)).toEqual(["get_granite_status", "get_cohere2_status", "get_cohere2_status", "get_cohere2_status"]);
  });
});

describe("loadEngineModel", () => {
  test("calls the engine's load command with model and backend", async () => {
    responses.switch_model = { ok: true, data: "Backend: Metal", error: null };
    responses.init_granite = { ok: true, data: "Granite loaded", error: null };
    responses.init_cohere2 = { ok: true, data: "Cohere loaded", error: null };
    expect(await loadEngineModel("whisper", "small.en", true)).toBe("Backend: Metal");
    await loadEngineModel("granite", "granite-speech-5-nc", false);
    await loadEngineModel("cohere2", "cohere-transcribe-2.0-nano", true);
    await loadEngineModel("cohere2", "cohere-transcribe-2.0", false);
    expect(calls).toEqual([
      { cmd: "switch_model", args: { modelId: "small.en", useGpu: true } },
      { cmd: "init_granite", args: { modelId: "granite-speech-5-nc", useGpu: false } },
      { cmd: "init_cohere2", args: { modelId: "cohere-transcribe-2.0-nano", useGpu: true } },
      { cmd: "init_cohere2", args: { modelId: "cohere-transcribe-2.0", useGpu: false } },
    ]);
  });

  test("throws the backend's error code", async () => {
    responses.init_granite = { ok: false, data: null, error: { code: "model_missing", message: "not downloaded" } };
    const err = await loadEngineModel("granite", "x", true).catch((e) => e);
    expect(err).toBeInstanceOf(Error);
    expect(err).toMatchObject({ code: "model_missing", message: "not downloaded" });
    expect(`${err}`).toBe("EngineLoadError: not downloaded");
    responses.init_cohere2 = { ok: false, data: null, error: null };
    await expect(loadEngineModel("cohere2", "x", true)).rejects.toMatchObject({ code: "model_load_failed" });
  });
});

describe("ensureEngineModel", () => {
  test("does nothing when the model is already loaded", async () => {
    responses.get_cohere2_status = { loaded: true, model_id: "cohere-transcribe-2.0-nano" };
    let loading = false;
    expect(await ensureEngineModel("cohere2", "cohere-transcribe-2.0-nano", true, () => (loading = true))).toBe("already");
    expect(loading).toBe(false);
    expect(calls.map((c) => c.cmd)).toEqual(["get_cohere2_status"]);
  });

  test("loads when a different model or none is loaded", async () => {
    responses.get_current_model = "base.en";
    responses.switch_model = { ok: true, data: "ok", error: null };
    let loading = 0;
    expect(await ensureEngineModel("whisper", "small.en", false, () => loading++)).toBe("loaded");
    expect(loading).toBe(1);
    expect(calls.at(-1)).toEqual({ cmd: "switch_model", args: { modelId: "small.en", useGpu: false } });
  });

  test("propagates load failures", async () => {
    responses.get_granite_status = { loaded: false, model_id: null };
    responses.init_granite = { ok: false, data: null, error: { code: "engine_loading", message: "busy" } };
    await expect(ensureEngineModel("granite", "g", true)).rejects.toMatchObject({ code: "engine_loading" });
  });
});
