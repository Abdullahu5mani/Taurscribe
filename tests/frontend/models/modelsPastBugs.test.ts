// Regression tests for speech model / engine selection: a finished download
// loading, the chosen engine being saved and restored, a model-list refresh
// keeping the selection, and Whisper loading at launch.
import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";

type Call = { cmd: string; args?: any };
let calls: Call[];
let saved: Record<string, unknown>;
let whisperList: { id: string }[];
let cohereList: { id: string }[];
let engineState: any;

const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({
    ...realCore,
    invoke: async (cmd: string, args?: any) => {
        calls.push({ cmd, args });
        switch (cmd) {
            case "take_factory_reset_completed": return false;
            case "get_backend_info": return "CPU";
            case "get_download_status": return [];
            case "list_models": return whisperList;
            case "list_granite_models": return [];
            case "list_cohere2_models": return cohereList;
            case "get_engine_selection_state": return engineState;
            case "switch_model": case "init_cohere2": case "init_granite":
                return { ok: true, data: "loaded" };
            case "get_cohere2_status": return { loaded: false, model_id: null };
            case "get_current_model": return null;
            default: return null;
        }
    },
}));
const fakeStore = () => ({
    get: async (key: string) => saved[key],
    entries: async () => Object.entries(saved),
    set: async (key: string, value: unknown) => { saved[key] = value; },
    delete: async (key: string) => { delete saved[key]; },
    save: async () => {},
});
const realStore = { ...(await import("@tauri-apps/plugin-store")) };
mock.module("@tauri-apps/plugin-store", () => ({ ...realStore, Store: { load: async () => fakeStore() } }));

const { useInitialLoad } = await import("../../../src/shared/useInitialLoad");
const { useEngineSwitch } = await import("../../../src/models/useEngineSwitch");
const { useModels, bestInstalledModel } = await import("../../../src/models/useModels");
const { whisperListId, whisperCatalogId } = await import("../../../src/models/engineUtils");
const { MODELS } = await import("../../../src/settings/types");

const invoked = (cmd: string) => calls.filter((c) => c.cmd === cmd);
const noop = () => {};

beforeEach(() => {
    calls = [];
    saved = {};
    whisperList = [{ id: "tiny.en" }, { id: "base.en" }];
    cohereList = [{ id: "cohere-transcribe-2.0-nano" }];
    engineState = { active_engine: "whisper", selected_model_id: null, loaded_engine: null, loaded_model_id: null };
});

let state: Record<string, unknown>;
const launch = async () => {
    state = {};
    const set = (key: string) => (v: unknown) => { state[key] = v; };
    const activeEngineRef = { current: "whisper" as any };
    const view = renderHook(() => useInitialLoad({
        setModels: set("models"), setCurrentModel: set("currentModel"),
        setGraniteModels: noop, setCurrentGraniteModel: noop,
        setCohere2Models: set("cohere2Models"), setCurrentCohere2Model: set("currentCohere2"),
        setSettingsModels: noop,
        setLoadedEngine: set("loadedEngine"), setActiveEngine: set("activeEngine"),
        activeEngineRef, isLoadingRef: { current: false },
        setIsLoading: noop, setLoadingMessage: noop, setBackendInfo: noop, setHeaderStatus: noop,
        setShowSetupWizard: noop, setIsInitialLoading: noop, setCloseBehavior: noop,
        storeRef: { current: null as any },
    } as any));
    await view.settle();
    return { view, activeEngineRef };
};

const engineSwitch = (over: Record<string, unknown> = {}) => {
    const storeRef = { current: fakeStore() };
    return renderHook(() => useEngineSwitch({
        models: whisperList, graniteModels: [], cohere2Models: cohereList,
        currentModel: "tiny.en", currentGraniteModel: null, currentCohere2Model: cohereList[0]?.id ?? null,
        setCurrentModel: noop, setCurrentGraniteModel: noop, setCurrentCohere2Model: noop,
        setBackendInfo: noop, setHeaderStatus: noop, setTrayState: async () => {},
        storeRef, asrBackend: "cpu", setAsrBackend: noop,
        isRecordingRef: { current: false }, downloadProgressRef: { current: {} },
        ...over,
    } as any));
};

// ── Finding 2 (hook level): the download's own progress entry blocks the load ──
// App.tsx's onModelDownloaded runs while useDownloads still holds the model's
// entry (status "finalizing", cleared only after the callback resolves).
test("a just-finished Cohere Transcribe download can be loaded while its progress entry is 'finalizing'", async () => {
    const view = engineSwitch({
        downloadProgressRef: { current: { "cohere-transcribe-2.0-nano": { bytes: 100, total: 100, status: "finalizing" } } },
    });
    await view.handle.current.handleSwitchToCohere2("cohere-transcribe-2.0-nano");
    await view.settle();
    expect(invoked("init_cohere2").map((c) => c.args?.modelId)).toEqual(["cohere-transcribe-2.0-nano"]);
});

// ── Finding 3a: choosing an engine with nothing installed is never saved ──
test("picking an engine before its model is installed saves that engine", async () => {
    const picks = [
        { engine: "cohere2", fn: "handleSwitchToCohere2", models: { cohere2Models: [] } },
        { engine: "granite", fn: "handleSwitchToGranite", models: { graniteModels: [] } },
    ] as const;
    for (const pick of picks) {
        calls = [];
        saved = {};
        const view = engineSwitch(pick.models);
        await view.handle.current[pick.fn]();
        await view.settle();
        expect(view.handle.current.activeEngine).toBe(pick.engine);
        expect(saved.active_engine).toBe(pick.engine);
        // The choice sticks. It does not fall back to Whisper or load a model.
        expect(invoked("switch_model")).toHaveLength(0);
        expect(invoked("init_granite")).toHaveLength(0);
        expect(invoked("init_cohere2")).toHaveLength(0);
        view.unmount();
    }
});

// ── Finding 3b: launch ignores the backend's selected engine when settings lack one ──
test("with no saved active_engine, launch keeps the backend's idle Cohere Transcribe selection instead of Whisper", async () => {
    saved = { setup_complete: true }; // active_engine was never written (3a / finding 2)
    engineState = { active_engine: "cohere2", selected_model_id: "cohere-transcribe-2.0-nano", loaded_engine: null, loaded_model_id: null };
    const { activeEngineRef } = await launch();
    // It used to stay on useEngineSwitch's default "whisper" (tiny.en).
    expect(state.activeEngine).toBe("cohere2");
    expect(activeEngineRef.current).toBe("cohere2");
    expect(state.currentCohere2).toBe("cohere-transcribe-2.0-nano");
});

// ── Finding 4: a model-list refresh silently replaces the selection with list[0] ──
test("a listing that briefly lacks the selected Whisper model does not reselect tiny.en", async () => {
    const view = renderHook(() => useModels(noop));
    view.handle.current.setCurrentModel("base.en");
    await view.settle();
    whisperList = [{ id: "tiny.en" }]; // base.en momentarily missing (watcher/poll on an external drive)
    await view.handle.current.refreshModels(false);
    await view.settle();
    whisperList = [{ id: "tiny.en" }, { id: "base.en" }]; // it is back on the next poll
    await view.handle.current.refreshModels(false);
    await view.settle();
    expect(view.handle.current.currentModel).toBe("base.en");
});

// ── Finding 7: "Load model when Taurscribe starts" never loads Whisper ──
test("load-on-launch preloads the saved Whisper model like the other engines", async () => {
    saved = { setup_complete: true, active_engine: "whisper", whisper_model: "base.en", load_model_on_launch: true };
    await launch();
    expect(invoked("switch_model").map((c) => c.args?.modelId)).toEqual(["base.en"]);
});

// ── Finding 1: catalog ids map to the ids the Whisper loader uses ──
test("Whisper catalog ids convert to list ids and back", () => {
    expect(whisperListId("whisper-tiny-en")).toBe("tiny.en");
    expect(whisperListId("whisper-medium-en-q5_0")).toBe("medium.en-q5_0");
    expect(whisperListId("whisper-large-v3-turbo-q5_0")).toBe("large-v3-turbo-q5_0");
    expect(whisperListId("whisper-tiny-en-coreml")).toBeNull();
    expect(whisperListId("tiny.en")).toBe("tiny.en");
    for (const m of MODELS.filter((m) => m.type === "Whisper")) {
        const listId = whisperListId(m.id);
        expect(listId).not.toBeNull();
        expect(whisperCatalogId(listId!)).toBe(m.id);
    }
});

// ── Finding 4: a confirmed-empty selection picks the strongest installed model ──
test("an empty selection falls back to the largest installed model, not the first", async () => {
    expect(bestInstalledModel([{ id: "tiny.en", size_mb: 75 }, { id: "small.en", size_mb: 466 }, { id: "base.en", size_mb: 142 }])).toBe("small.en");
    expect(bestInstalledModel([])).toBeNull();
    whisperList = [{ id: "tiny.en", size_mb: 75 }, { id: "base.en", size_mb: 142 }] as any;
    const view = renderHook(() => useModels(noop));
    await view.handle.current.refreshModels(false);
    await view.settle();
    expect(view.handle.current.currentModel).toBe("base.en");
});

// ── Finding 3a, other half: a load of a just-downloaded model is not skipped
// because this render's list doesn't have it yet.
test("a just-downloaded Cohere Transcribe model loads even before the list shows it", async () => {
    cohereList = [];
    const view = engineSwitch({ cohere2Models: [] });
    await view.handle.current.handleSwitchToCohere2("cohere-transcribe-2.0-nano");
    await view.settle();
    expect(invoked("init_cohere2").map((c) => c.args?.modelId)).toEqual(["cohere-transcribe-2.0-nano"]);
    expect(saved.active_engine).toBe("cohere2");
});

// Cohere Transcribe's default is named before it is downloaded, and gives way
// to the Cohere model that is downloaded; a real selection is kept.
test("Cohere's empty selection names the default, then takes the downloaded Cohere model", async () => {
    cohereList = [];
    const view = renderHook(() => useModels(noop));
    await view.handle.current.refreshModels(false);
    await view.settle();
    expect(view.handle.current.currentCohere2Model).toBe("cohere-transcribe-2.0-nano");
    cohereList = [{ id: "cohere-transcribe-2.0" }];
    await view.handle.current.refreshModels(false);
    await view.settle();
    expect(view.handle.current.currentCohere2Model).toBe("cohere-transcribe-2.0");
    cohereList = [{ id: "cohere-transcribe-2.0" }, { id: "cohere-transcribe-2.0-nano" }];
    await view.handle.current.refreshModels(false);
    await view.settle();
    expect(view.handle.current.currentCohere2Model).toBe("cohere-transcribe-2.0");
});
