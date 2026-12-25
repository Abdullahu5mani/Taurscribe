import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";

let calls: string[] = [];
let lastArgs = new Map<string, Record<string, unknown> | undefined>();
/** "deny" is the capture-busy file: no selector may query or load. */
let invokeMode: "deny" | "allow" = "deny";
let statusError: string | null = null;
const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({ ...realCore, invoke: async (cmd: string, args?: Record<string, unknown>) => {
    calls.push(cmd);
    lastArgs.set(cmd, args);
    if (invokeMode === "deny") throw new Error("Busy capture must not query or load models");
    if (statusError && /^get_(granite|cohere2)_status$/.test(cmd)) throw new Error(statusError);
    if (cmd === "get_backend_info") return "Metal";
    if (cmd === "get_engine_selection_state") return { loaded_engine: null };
    if (cmd === "init_granite" || cmd === "init_cohere2" || cmd === "switch_model") {
        return { ok: true, data: "loaded", error: null };
    }
    if (cmd === "get_granite_status" || cmd === "get_cohere2_status") {
        return { loaded: false, model_id: null };
    }
    return null;
} }));
const { useEngineSwitch } = await import("../../../src/models/useEngineSwitch");

beforeEach(() => {
    calls = [];
    lastArgs = new Map();
    invokeMode = "deny";
    statusError = null;
});

test("capture and enrollment busy state blocks all engine selectors, even empty model tabs", async () => {
    for (const installed of [true, false]) {
        calls = [];
        const noop = () => {};
        const h = renderHook(() => useEngineSwitch({
            models: installed ? [{ id: "whisper-test" }] : [],
            graniteModels: installed ? [{ id: "granite-test" }] : [],
            cohere2Models: installed ? [{ id: "cohere-transcribe-test" }] : [],
            currentModel: null, currentGraniteModel: null, currentCohere2Model: null,
            setCurrentModel: noop, setCurrentGraniteModel: noop, setCurrentCohere2Model: noop,
            setBackendInfo: noop, setHeaderStatus: noop, setTrayState: async () => {},
            storeRef: { current: null }, asrBackend: "gpu", setAsrBackend: noop,
            isRecordingRef: { current: true }, downloadProgressRef: { current: {} },
        } as any));
        await h.handle.current.handleModelChange("whisper-test");
        await h.handle.current.handleSwitchToWhisper();
        await h.handle.current.handleSwitchToGranite();
        await h.handle.current.handleSwitchToCohere2();
        await h.handle.current.handleToggleAsrBackend("cpu");
        await h.settle();
        expect(calls).toHaveLength(0);
        expect(h.handle.current.activeEngine).toBe("whisper");
        expect(h.handle.current.isLoading).toBe(false);
    }
});

const noop = () => {};
const tick = (id: string, status: string) => ({ [id]: { bytes: 40, total: 100, status } });

function switchHarness(over: Record<string, unknown> = {}) {
    const headers: string[] = [];
    const saved: Record<string, unknown> = {};
    const store = {
        get: async (key: string) => saved[key],
        set: async (key: string, value: unknown) => { saved[key] = value; },
        save: async () => { saved.saved = true; },
    };
    const h = renderHook(() => useEngineSwitch({
        models: [], graniteModels: [], cohere2Models: [],
        currentModel: null, currentGraniteModel: null, currentCohere2Model: null,
        setCurrentModel: noop, setCurrentGraniteModel: noop, setCurrentCohere2Model: noop,
        setBackendInfo: noop, setHeaderStatus: (msg: string) => { headers.push(msg); }, setTrayState: async () => {},
        storeRef: { current: store }, asrBackend: "cpu", setAsrBackend: noop,
        isRecordingRef: { current: false }, downloadProgressRef: { current: {} },
        ...over,
    } as any));
    return { ...h, headers, saved };
}

// engine, switch, model id, load command, status command, list prop, selected prop, busy notice
const engines = [
    ["granite", "handleSwitchToGranite", "granite-speech-5", "init_granite", "get_granite_status", "graniteModels", "currentGraniteModel", "Granite is still downloading"],
    ["cohere2", "handleSwitchToCohere2", "cohere-transcribe-2.0-nano", "init_cohere2", "get_cohere2_status", "cohere2Models", "currentCohere2Model", "Cohere Transcribe is still downloading"],
] as const;

test.each(engines)("%s: a busy download blocks a switch unless the caller names a just-downloaded model", async (engine, fn, id, load, _status, modelsKey, currentKey, notice) => {
    invokeMode = "allow";
    const installed = [{ id, display_name: engine }];
    const busy = switchHarness({
        [modelsKey]: installed,
        [currentKey]: id,
        downloadProgressRef: { current: tick(id, "downloading") },
    });
    await busy.handle.current[fn]();
    await busy.settle();
    expect(calls.filter((cmd) => cmd === load)).toHaveLength(0);
    expect(busy.headers.some((msg) => msg.includes(notice))).toBe(true);
    expect(busy.handle.current.activeEngine).toBe("whisper");
    expect(busy.saved.active_engine).toBeUndefined();

    // Naming the model skips the wait: its row can still show the last
    // "downloading" tick, and another model of the family may still be busy.
    // The list from this render may not contain it yet.
    calls = [];
    const named = switchHarness({
        downloadProgressRef: { current: { ...tick(id, "downloading"), ...tick(`${id}-still-busy`, "verifying") } },
    });
    await named.handle.current[fn](id);
    await named.settle();
    expect(lastArgs.get(load)).toMatchObject({ modelId: id });
    expect(named.handle.current.activeEngine).toBe(engine);

    // "finalizing" is the completed download, so an unnamed switch loads.
    calls = [];
    const finishing = switchHarness({
        [modelsKey]: installed,
        [currentKey]: id,
        downloadProgressRef: { current: tick(id, "finalizing") },
    });
    await finishing.handle.current[fn]();
    await finishing.settle();
    expect(calls.filter((cmd) => cmd === load)).toHaveLength(1);

    // A different engine's download does not block this one.
    calls = [];
    const other = switchHarness({
        [modelsKey]: installed,
        [currentKey]: id,
        downloadProgressRef: { current: tick("whisper-tiny", "downloading") },
    });
    await other.handle.current[fn]();
    await other.settle();
    expect(calls.filter((cmd) => cmd === load)).toHaveLength(1);
});

test.each(engines)("%s: a failed status check still loads the model already chosen", async (engine, fn, id, load, status, modelsKey, currentKey) => {
    invokeMode = "allow";
    const h = switchHarness({
        [modelsKey]: [{ id, display_name: engine }],
        [currentKey]: id,
    });
    await h.handle.current[fn]();
    await h.settle();
    expect(calls.filter((cmd) => cmd === load)).toHaveLength(1);
    expect(h.handle.current.activeEngine).toBe(engine);

    statusError = "status unavailable";
    calls = [];
    await h.handle.current[fn]();
    await h.settle();
    expect(calls).toContain(status);
    expect(calls.filter((cmd) => cmd === load)).toHaveLength(1);
    expect(lastArgs.get(load)).toMatchObject({ modelId: id });
    expect(h.handle.current.activeEngine).toBe(engine);
    expect(h.handle.current.isLoading).toBe(false);
});
