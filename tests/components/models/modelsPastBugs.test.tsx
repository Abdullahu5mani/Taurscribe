// Speech model auto-load after a download, through the whole App: the
// download wiring in App.tsx.
import "../dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { backend, installBackend } from "../backend";

await installBackend();
// Window/webview APIs (TitleBar) read Tauri's internals directly.
(window as any).__TAURI_EVENT_PLUGIN_INTERNALS__ ??= { unregisterListener: () => {} };
(window as any).__TAURI_INTERNALS__ ??= {
    invoke: async (cmd: string, args?: any) => { backend.calls.push({ cmd, args }); return backend.handlers.get(cmd)?.(args) ?? null; },
    transformCallback: () => 0,
    unregisterCallback: () => {},
    convertFileSrc: (p: string) => p,
    metadata: { currentWindow: { label: "main" }, currentWebview: { windowLabel: "main", label: "main" } },
};
const { render, cleanup, waitFor, act } = await import("@testing-library/react");
const { default: App } = await import("../../../src/App");

let engineState: any;
beforeEach(() => {
    backend.reset();
    engineState = { active_engine: "whisper", selected_model_id: null, loaded_engine: null, loaded_model_id: null,
        asr_models_loaded: false, can_unload_asr: false, engine_loading: false, backend: "CPU" };
    const h = backend.handlers;
    h.set("take_factory_reset_completed", () => false);
    h.set("get_backend_info", () => "CPU");
    h.set("get_download_status", () => []);
    h.set("list_models", () => [{ id: "tiny.en", display_name: "Tiny (English)", file_name: "ggml-tiny.en.bin", size_mb: 75, has_coreml: false }]);
    h.set("list_granite_models", () => []);
    h.set("list_cohere2_models", () => [{ id: "cohere-transcribe-2.0-nano", display_name: "Cohere Transcribe 2 Nano", size_mb: 528 }]);
    h.set("get_engine_selection_state", () => engineState);
    h.set("get_current_model", () => null);
    h.set("get_cohere2_status", () => ({ loaded: false, model_id: null }));
    for (const cmd of ["switch_model", "init_cohere2", "init_granite"]) h.set(cmd, () => ({ ok: true, data: "loaded" }));
    h.set("list_transcript_history", () => []);
    h.set("list_input_devices", () => []);
    h.set("get_platform", () => "macos");
});
afterEach(() => cleanup());

const settleApp = async () => {
    // Startup finished: the engine selection was read and settings restored.
    await waitFor(() => expect(backend.called("select_idle_asr_engine").length + backend.called("get_engine_selection_state").length).toBeGreaterThan(0), { timeout: 4000 });
    await act(async () => { await new Promise((r) => setTimeout(r, 300)); });
};
const finishDownload = async (modelId: string) => {
    await act(async () => {
        backend.emit("download-progress", { model_id: modelId, request_id: null, status: "downloading", total_bytes: 100, downloaded_bytes: 50, current_file: 1, total_files: 1 });
        await new Promise((r) => setTimeout(r, 50));
    });
    await act(async () => {
        backend.emit("download-progress", { model_id: modelId, request_id: null, status: "done", total_bytes: 100, downloaded_bytes: 100, current_file: 1, total_files: 1 });
        await new Promise((r) => setTimeout(r, 500));
    });
};

// ── Finding 1: App passes catalog ids ("whisper-base-en") to switch_model,
// which resolves `ggml-<id>.bin` (whisper.rs) and so wants "base.en".
test("a finished Whisper download is loaded by its list id (base.en), not its catalog id", async () => {
    backend.settings = { setup_complete: true, active_engine: "whisper", whisper_model: "tiny.en", load_model_on_launch: false };
    render(<App />);
    await settleApp();
    backend.handlers.set("list_models", () => [
        { id: "tiny.en", display_name: "Tiny (English)", file_name: "ggml-tiny.en.bin", size_mb: 75, has_coreml: false },
        { id: "base.en", display_name: "Base (English)", file_name: "ggml-base.en.bin", size_mb: 142, has_coreml: false },
    ]);
    await finishDownload("whisper-base-en");
    await waitFor(() => expect(backend.called("switch_model").length).toBeGreaterThan(0), { timeout: 2000 });
    expect(backend.called("switch_model").map((c) => c.args?.modelId)).toEqual(["base.en"]);
});

// ── Finding 2: the same auto-load for a Cohere Transcribe download is always refused ──
test("a finished Cohere Transcribe download is auto-loaded when Cohere Transcribe is the (unloaded) active engine", async () => {
    engineState = { ...engineState, active_engine: "cohere2", selected_model_id: "cohere-transcribe-2.0-nano" };
    backend.settings = { setup_complete: true, active_engine: "cohere2", cohere2_model: "cohere-transcribe-2.0-nano", load_model_on_launch: false };
    render(<App />);
    await settleApp();
    backend.handlers.set("list_cohere2_models", () => [
        { id: "cohere-transcribe-2.0-nano", display_name: "Cohere Transcribe 2 Nano", size_mb: 528 },
        { id: "cohere-transcribe-2.0", display_name: "Cohere Transcribe 2", size_mb: 2350 },
    ]);
    await finishDownload("cohere-transcribe-2.0");
    await act(async () => { await new Promise((r) => setTimeout(r, 300)); });
    expect(backend.called("init_cohere2").map((c) => c.args?.modelId)).toEqual(["cohere-transcribe-2.0"]);
});

// Setup finished while the Cohere Transcribe model it chose was still downloading:
// when the download ends, Cohere Transcribe becomes the engine in use (not left on Whisper).
test("the model chosen in setup is switched to when its download finishes later", async () => {
    backend.settings = { setup_complete: true, active_engine: "whisper", whisper_model: "tiny.en", load_model_on_launch: false };
    render(<App />);
    await settleApp();
    await act(async () => {
        (window as any).__TAURSCRIBE_TEST__.completeSetup({ openSettings: false, useCase: "dictation", pendingModelId: "cohere-transcribe-2.0" });
    });
    backend.handlers.set("list_cohere2_models", () => [{ id: "cohere-transcribe-2.0", display_name: "Cohere Transcribe 2", size_mb: 2350 }]);
    await finishDownload("cohere-transcribe-2.0");
    await act(async () => { await new Promise((r) => setTimeout(r, 300)); });
    expect(backend.called("init_cohere2").map((c) => c.args?.modelId)).toEqual(["cohere-transcribe-2.0"]);
});

// A download from Settings on another engine doesn't switch engines.
test("a download from Settings for another engine leaves the engine in use alone", async () => {
    backend.settings = { setup_complete: true, active_engine: "whisper", whisper_model: "tiny.en", load_model_on_launch: false };
    render(<App />);
    await settleApp();
    backend.handlers.set("list_cohere2_models", () => [{ id: "cohere-transcribe-2.0", display_name: "Cohere Transcribe 2", size_mb: 2350 }]);
    await finishDownload("cohere-transcribe-2.0");
    await act(async () => { await new Promise((r) => setTimeout(r, 300)); });
    expect(backend.called("init_cohere2")).toHaveLength(0);
});

