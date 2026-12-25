import { expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";

const calls: string[] = [];
const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({ ...realCore, invoke: async (cmd: string) => {
    calls.push(cmd);
    if (cmd === "get_current_model") return "whisper-old";
    if (cmd === "switch_model") return { ok: true, data: "loaded", error: null };
    if (cmd === "get_backend_info") return "Metal";
    return null;
} }));
const { useEngineSwitch } = await import("../../../src/models/useEngineSwitch");

test("a model picked while a file transcribes loads after that file, holding the queue meanwhile", async () => {
    const noop = () => {};
    const fileRunning = { current: true };
    const h = renderHook(() => useEngineSwitch({
        models: [{ id: "whisper-old" }, { id: "whisper-new" }], graniteModels: [], cohere2Models: [],
        currentModel: "whisper-old", currentGraniteModel: null, currentCohere2Model: null,
        setCurrentModel: noop, setCurrentGraniteModel: noop, setCurrentCohere2Model: noop,
        setBackendInfo: noop, setHeaderStatus: noop, setTrayState: async () => {},
        storeRef: { current: null }, asrBackend: "gpu", setAsrBackend: noop,
        isRecordingRef: { current: false }, isFileTranscribingRef: fileRunning, downloadProgressRef: { current: {} },
    } as any));
    const switching = h.handle.current.handleModelChange("whisper-new");
    await new Promise((resolve) => setTimeout(resolve, 400)); await h.settle();
    // Waiting: nothing loaded yet, and the loading state holds the Files queue.
    expect(calls).not.toContain("switch_model");
    expect(h.handle.current.isLoading).toBe(true);
    fileRunning.current = false;
    await switching; await h.settle();
    expect(calls).toContain("switch_model");
    expect(h.handle.current.isLoading).toBe(false);
});
