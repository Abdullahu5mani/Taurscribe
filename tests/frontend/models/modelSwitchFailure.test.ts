import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";
let failCohere = false;
let failGranite = false;
let nativeLoaded: string | null;
const calls: string[] = [];
function deferred<T>() { let resolve!: (v: T) => void; const promise = new Promise<T>(r => { resolve = r; }); return { promise, resolve }; }
let graniteStatusGate: ReturnType<typeof deferred<any>> | null = null;
let graniteLoadGate: ReturnType<typeof deferred<any>> | null = null;
const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({ ...realCore, invoke: async (cmd: string) => {
    calls.push(cmd);
    if (cmd === "init_granite") {
        if (graniteLoadGate) return graniteLoadGate.promise;
        if (failGranite) return { ok: false, error: { code: "model_load_failed", message: "Unable to allocate on this GPU" } };
        nativeLoaded = "granite"; return { ok: true, data: "loaded" };
    }
    if (cmd === "init_cohere2") {
        // speech/commands/models.rs init_gguf unloads the competing engines first,
        // then can return a load error for its target.
        nativeLoaded = null;
        if (failCohere) return { ok: false, error: { code: "model_load_failed", message: "Unable to allocate target model" } };
        nativeLoaded = "cohere2"; return { ok: true, data: "loaded" };
    }
    if (cmd === "get_engine_selection_state") return { loaded_engine: nativeLoaded };
    if (cmd === "get_backend_info") return "test CPU";
    if (cmd === "get_granite_status" && graniteStatusGate) return graniteStatusGate.promise;
    if (cmd === "get_granite_status") return { loaded: nativeLoaded === "granite", model_id: "granite-test" };
    if (cmd === "get_cohere2_status") return { loaded: nativeLoaded === "cohere2", model_id: "cohere-test" };
    throw new Error(`Unexpected ${cmd}`);
} }));
const { useEngineSwitch } = await import("../../../src/models/useEngineSwitch");
const noop = () => {};
function fixture(cohereInstalled = true, extra: Record<string, unknown> = {}) {
    return renderHook(() => useEngineSwitch({
        models: [], graniteModels: [{ id: "granite-test" }], cohere2Models: cohereInstalled ? [{ id: "cohere-test" }] : [],
        currentModel: null, currentGraniteModel: "granite-test", currentCohere2Model: "cohere-test",
        setCurrentModel: noop, setCurrentGraniteModel: noop, setCurrentCohere2Model: noop,
        setBackendInfo: noop, setHeaderStatus: noop, setTrayState: async () => {},
        storeRef: { current: null }, asrBackend: "cpu", setAsrBackend: noop,
        isRecordingRef: { current: false }, downloadProgressRef: { current: {} },
        ...extra,
    } as any));
}
beforeEach(() => { failGranite = false; failCohere = false; nativeLoaded = null; calls.length = 0; graniteStatusGate = null; graniteLoadGate = null; });

test("a successful engine switch updates the loaded engine", async () => {
    const h = fixture(); await h.handle.current.handleSwitchToGranite(); await h.settle();
    await h.handle.current.handleSwitchToCohere2(); await h.settle();
    expect(nativeLoaded).toBe("cohere2");
    expect(h.handle.current.loadedEngine).toBe("cohere2");
    expect(h.handle.current.isLoading).toBe(false);
});

test("a failed switch cannot advertise an engine that native code already unloaded", async () => {
    const h = fixture(); await h.handle.current.handleSwitchToGranite(); await h.settle();
    expect(h.handle.current.loadedEngine).toBe("granite");
    failCohere = true;
    await h.handle.current.handleSwitchToCohere2(); await h.settle();
    expect(nativeLoaded).toBeNull();
    expect(h.handle.current.isLoading).toBe(false);
    expect(h.handle.current.loadedEngine).toBeNull();
});

test("simultaneous reloads cannot both pass an asynchronous status preflight", async () => {
    const h = fixture(); await h.handle.current.handleSwitchToGranite(); await h.settle();
    nativeLoaded = null; calls.length = 0;
    graniteStatusGate = deferred<any>(); graniteLoadGate = deferred<any>();
    const first = h.handle.current.handleSwitchToGranite();
    const second = h.handle.current.handleSwitchToGranite(); await h.settle();
    graniteStatusGate.resolve({ loaded: false }); await h.settle();
    const dispatched = calls.filter(c => c === "init_granite").length;
    graniteLoadGate.resolve({ ok: true, data: "loaded" });
    await Promise.all([first, second]); await h.settle();
    expect(dispatched).toBe(1);
});

test("an empty engine tab cannot change selection during another engine load", async () => {
    const h = fixture(false); graniteLoadGate = deferred<any>();
    const loading = h.handle.current.handleSwitchToGranite(); await h.settle();
    expect(h.handle.current.isLoading).toBe(true);
    await h.handle.current.handleSwitchToCohere2(); await h.settle();
    const activeWhileLoading = h.handle.current.activeEngine;
    graniteLoadGate.resolve({ ok: true, data: "loaded" }); await loading; await h.settle();
    expect(activeWhileLoading).toBe("whisper");
});

test.each([[true, "auto"], [false, "gpu:1"]])("a graphics card the model cannot load on does not stay selected (fails: %p)", async (fails, expected) => {
    let device = "auto";
    const h = fixture(true, { asrBackend: "gpu", computeDevice: device, setComputeDevice: async (id: string) => { device = id; } });
    await h.handle.current.handleSwitchToGranite(); await h.settle();
    failGranite = fails as boolean;
    await h.handle.current.handleToggleAsrBackend("gpu", "gpu:1", "Second GPU"); await h.settle();
    expect(device).toBe(expected as string);
});
