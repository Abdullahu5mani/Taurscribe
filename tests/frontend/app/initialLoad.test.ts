import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";

// Launch / restore: the whole useInitialLoad sequence against a fake backend
// and settings store — first launch, returning user, a saved model that is
// gone, unreadable settings, start hidden, a backend failure, and the window
// closing mid-startup.
type Calls = { cmd: string; args?: any }[];
let calls: Calls;
let saved: Record<string, unknown>;
let storeFails: boolean;
let backendFails: boolean;
let listsFail: string | null;
let granite = [{ id: "granite-speech-5-nc" }, { id: "granite-speech-5-q4" }];
let cohere: { id: string }[] = [];
let engineState: any;
let holdLoad: Promise<void> | null;
let loadError: string | null;
let resetJustRan = false;
let resetFailure: string | null = null;
let notice: any = null;

const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({
    ...realCore,
    invoke: async (cmd: string, args?: any) => {
        calls.push({ cmd, args });
        switch (cmd) {
            case "take_factory_reset_completed": { const ran = resetJustRan; resetJustRan = false; return ran; }
            case "take_factory_reset_failure": { const why = resetFailure; resetFailure = null; return why; }
            case "get_backend_info": if (backendFails) throw "backend unavailable"; return "Metal";
            case "get_download_status": return [];
            case "list_models": if (listsFail) throw listsFail; return [{ id: "base.en" }, { id: "small.en" }];
            case "list_granite_models": if (listsFail) throw listsFail; return granite;
            case "list_cohere2_models": return cohere;
            case "init_cohere2": case "switch_model": return { ok: true, data: "loaded" };
            case "get_engine_selection_state": return engineState;
            case "init_granite":
                if (holdLoad) await holdLoad;
                return loadError ? { ok: false, error: { code: "model_load_failed", message: loadError } } : { ok: true, data: "" };
            default: return null;
        }
    },
}));
const realStore = { ...(await import("@tauri-apps/plugin-store")) };
mock.module("@tauri-apps/plugin-store", () => ({
    ...realStore,
    Store: {
        load: async () => {
            if (storeFails) throw new Error("settings.json: expected value at line 1 column 1");
            return {
                get: async (key: string) => saved[key],
                entries: async () => Object.entries(saved),
                set: async (key: string, value: unknown) => { saved[key] = value; },
                delete: async (key: string) => { delete saved[key]; },
                save: async () => {},
            };
        },
    },
}));
const { useInitialLoad } = await import("../../../src/shared/useInitialLoad");

let state: Record<string, unknown>;
let statuses: string[];
const params = () => {
    const set = (key: string) => (v: unknown) => { state[key] = v; };
    return {
        setModels: set("models"), setCurrentModel: set("currentModel"),
        setGraniteModels: set("graniteModels"), setCurrentGraniteModel: set("currentGranite"),
        setCohere2Models: set("cohere2Models"), setCurrentCohere2Model: set("currentCohere2"),
        setSettingsModels: () => {},
        setLoadedEngine: set("loadedEngine"), setActiveEngine: set("activeEngine"),
        activeEngineRef: { current: "whisper" as any }, isLoadingRef: { current: false },
        setIsLoading: set("isLoading"), setLoadingMessage: set("loadingMessage"),
        setBackendInfo: set("backend"), setHeaderStatus: (msg: string) => { statuses.push(msg); },
        setShowSetupWizard: set("showSetup"), setIsInitialLoading: set("initialLoading"),
        setCloseBehavior: set("closeBehavior"), storeRef: { current: null as any },
        setSessionNotice: (next: unknown) => { notice = next; },
    };
};
const launch = async () => {
    const view = renderHook(() => useInitialLoad(params() as any));
    await view.settle();
    return view;
};
const invoked = (cmd: string) => calls.filter((c) => c.cmd === cmd);

beforeEach(() => {
    calls = [];
    saved = {};
    state = {};
    statuses = [];
    storeFails = false;
    backendFails = false;
    listsFail = null;
    holdLoad = null;
    loadError = null;
    resetJustRan = false;
    resetFailure = null;
    notice = null;
    granite = [{ id: "granite-speech-5-nc" }, { id: "granite-speech-5-q4" }];
    cohere = [];
    engineState = { active_engine: "whisper", selected_model_id: null, loaded_engine: null, loaded_model_id: null };
});

for (const active of ["granite", "cohere2"] as const) {
    test(`immediate-unload mode restores ${active} without loading weights at startup`, async () => {
        cohere = [{ id: "cohere-transcribe-2.0-nano" }];
        saved = { setup_complete: true, active_engine: active, granite_model: "granite-speech-5-q4",
            cohere2_model: "cohere-transcribe-2.0-nano", auto_unload_timeout_secs: 1 };
        const view = await launch();
        expect(state.activeEngine).toBe(active);
        expect(state.currentGranite).toBe("granite-speech-5-q4");
        expect(state.currentCohere2).toBe("cohere-transcribe-2.0-nano");
        expect(invoked("init_granite")).toHaveLength(0);
        expect(invoked("init_cohere2")).toHaveLength(0);
        expect(invoked("select_idle_asr_engine")[0].args).toEqual({ engine: active });
        expect(state.initialLoading).toBe(false);
        view.unmount();
    });
}

test("with loading at launch switched off, the saved model waits for the first recording", async () => {
    saved = { setup_complete: true, active_engine: "granite", granite_model: "granite-speech-5-q4",
        auto_unload_timeout_secs: 1800, load_model_on_launch: false };
    const view = await launch();
    expect(state.activeEngine).toBe("granite");
    expect(state.currentGranite).toBe("granite-speech-5-q4");
    expect(invoked("init_granite")).toHaveLength(0);
    expect(invoked("select_idle_asr_engine")[0].args).toEqual({ engine: "granite" });
    expect(state.initialLoading).toBe(false);
    view.unmount();
});

test("loading at launch switched on still preloads the saved model", async () => {
    saved = { setup_complete: true, active_engine: "granite", granite_model: "granite-speech-5-q4", load_model_on_launch: true };
    await launch();
    expect(invoked("init_granite")[0].args).toMatchObject({ modelId: "granite-speech-5-q4" });
    expect(state.loadedEngine).toBe("granite");
});

test("a first launch opens the setup wizard and shows the window", async () => {
    await launch();
    expect(state.showSetup).toBe(true);
    expect(state.initialLoading).toBe(false);
    expect(invoked("show_main_window")).toHaveLength(1);
    expect(invoked("init_granite")).toHaveLength(0);
});

test("a returning user skips setup and gets settings and the saved Granite model back", async () => {
    saved = {
        setup_complete: true, active_engine: "granite", granite_model: "granite-speech-5-q4", asr_backend: "cpu",
        hotkey_binding: { keys: ["Control", "Alt"] }, input_device: "USB Mic", close_behavior: "quit",
    };
    await launch();
    expect(state.showSetup).toBe(false);
    expect(state.activeEngine).toBe("granite");
    expect(invoked("set_hotkey")[0].args).toEqual({ binding: { keys: ["Control", "Alt"] } });
    expect(invoked("set_input_device")[0].args).toEqual({ name: "USB Mic" });
    expect(state.closeBehavior).toBe("quit");
    expect(invoked("init_granite")[0].args).toMatchObject({ modelId: "granite-speech-5-q4", useGpu: false });
    expect(state.loadedEngine).toBe("granite");
    expect(state.isLoading).toBe(false);
});

test("a saved model that was deleted falls back to an installed one", async () => {
    saved = { setup_complete: true, active_engine: "granite", granite_model: "granite-removed" };
    await launch();
    expect(invoked("init_granite")[0].args).toMatchObject({ modelId: "granite-speech-5-nc" });
    expect(state.currentGranite).toBe("granite-speech-5-nc");

    calls = [];
    saved = { setup_complete: true, active_engine: "whisper", whisper_model: "large-v3-removed" };
    await launch();
    expect(state.currentModel).toBe("base.en");
});

test("a retired engine name is migrated instead of lost", async () => {
    // "cohere" is an old Granite 4 id, not Cohere Transcribe: it goes to Whisper.
    saved = { setup_complete: true, active_engine: "cohere", cohere_model: "x" };
    await launch();
    expect(saved.active_engine).toBe("whisper");
    expect("cohere_model" in saved).toBe(false);
    expect(state.activeEngine).toBe("whisper");
});

for (const retired of ["qwen3", "parakeet"] as const) {
    test(`a saved ${retired} engine becomes Cohere Transcribe and its old model choices are dropped`, async () => {
        cohere = [{ id: "cohere-transcribe-2.0-nano" }];
        saved = { setup_complete: true, active_engine: retired, qwen3_model: "qwen3-asr-1.7b-q8", parakeet_model: "parakeet-tdt-0.6b-v3" };
        await launch();
        expect(saved.active_engine).toBe("cohere2");
        expect("qwen3_model" in saved).toBe(false);
        expect("parakeet_model" in saved).toBe(false);
        expect(state.activeEngine).toBe("cohere2");
        expect(state.currentCohere2).toBe("cohere-transcribe-2.0-nano");
        expect(invoked("init_cohere2")[0].args).toMatchObject({ modelId: "cohere-transcribe-2.0-nano" });
    });
}

test("a model-less parakeet engine also becomes Cohere Transcribe, and nothing loads before its download", async () => {
    saved = { setup_complete: true, active_engine: "parakeet" };
    await launch();
    expect(saved.active_engine).toBe("cohere2");
    expect(state.activeEngine).toBe("cohere2");
    // Nothing downloaded: the default is named so Settings shows what a download would load.
    expect(state.currentCohere2).toBe("cohere-transcribe-2.0-nano");
    expect(invoked("init_cohere2")).toHaveLength(0);
    expect(statuses.some((msg) => msg.startsWith("Failed"))).toBe(false);
});

test("leftover Qwen3-ASR and Parakeet model choices are dropped even when another engine is active", async () => {
    saved = { setup_complete: true, active_engine: "granite", qwen3_model: "qwen3-asr-1.7b-q8" };
    await launch();
    expect(saved.active_engine).toBe("granite");
    expect("qwen3_model" in saved).toBe(false);
});

test("Cohere's fallback prefers the downloaded Nano, then any downloaded Cohere model", async () => {
    cohere = [{ id: "cohere-transcribe-2.0" }, { id: "cohere-transcribe-2.0-nano" }];
    saved = { setup_complete: true, active_engine: "whisper" };
    await launch();
    expect(state.currentCohere2).toBe("cohere-transcribe-2.0-nano");
    cohere = [{ id: "cohere-transcribe-2.0" }];
    await launch();
    expect(state.currentCohere2).toBe("cohere-transcribe-2.0");
});

test("unreadable settings open setup instead of a broken app", async () => {
    storeFails = true;
    await launch();
    expect(state.showSetup).toBe(true);
    expect(invoked("show_main_window")).toHaveLength(1);
});

test("Start hidden keeps the window closed, but never before setup is done", async () => {
    saved = { setup_complete: true, start_hidden: true };
    await launch();
    expect(invoked("show_main_window")).toHaveLength(0);

    calls = [];
    saved = { start_hidden: true };
    await launch();
    expect(invoked("show_main_window")).toHaveLength(1);
});

test("a failed model load is reported and leaves the app usable", async () => {
    saved = { setup_complete: true, active_engine: "granite" };
    granite = [{ id: "granite-speech-5-nc" }];
    loadError = "model file is corrupt";
    await launch();
    expect(statuses).toContain("Failed to auto-load Granite: model file is corrupt");
    expect(state.isLoading).toBe(false);
    expect(state.loadedEngine).toBeUndefined();
    expect(invoked("show_main_window")).toHaveLength(1);
});

test("a models folder on a missing drive doesn't take the saved settings with it", async () => {
    listsFail = "The models folder is on a drive that is not connected";
    saved = { setup_complete: true, start_hidden: true, close_behavior: "quit", hotkey_binding: { keys: ["ControlLeft", "Space"] }, input_device: "USB Mic",
        active_engine: "granite", granite_model: "granite-speech-5-q4" };
    await launch();
    expect(invoked("set_hotkey")[0].args).toEqual({ binding: { keys: ["ControlLeft", "Space"] } });
    expect(invoked("set_input_device")[0].args).toEqual({ name: "USB Mic" });
    expect(state.closeBehavior).toBe("quit");
    expect(state.showSetup).toBe(false);
    expect(state.activeEngine).toBe("granite");
    // Still the chosen model: it couldn't be looked for, which isn't the same as gone.
    expect(state.currentGranite).toBe("granite-speech-5-q4");
    expect(invoked("init_granite")).toHaveLength(0);
    expect(saved.granite_model).toBe("granite-speech-5-q4");
    expect(statuses).toEqual([`Error loading models: ${listsFail}`]);
    // Start hidden holds too.
    expect(invoked("show_main_window")).toHaveLength(0);
});

test("a backend that cannot start still shows the window with the error", async () => {
    backendFails = true;
    await launch();
    expect(state.backend).toBe("Unknown");
    expect(statuses[0]).toContain("Error loading models: backend unavailable");
    expect(state.initialLoading).toBe(false);
    expect(invoked("show_main_window")).toHaveLength(1);
});

test("closing during startup stops the sequence: no late state, no window", async () => {
    saved = { setup_complete: true, active_engine: "granite" };
    let release!: () => void;
    holdLoad = new Promise((r) => { release = r; });
    const view = renderHook(() => useInitialLoad(params() as any));
    for (let i = 0; i < 20 && invoked("init_granite").length === 0; i++) await new Promise((r) => setTimeout(r, 0));
    expect(state.isLoading).toBe(true);
    view.unmount();
    const before = { ...state };
    // The window was shown before the model load began (its loading state is
    // part of the window); closing mid-load must not show it again.
    const shownBefore = invoked("show_main_window").length;
    release();
    for (let i = 0; i < 10; i++) await new Promise((r) => setTimeout(r, 0));
    expect(state).toEqual(before);
    expect(invoked("show_main_window")).toHaveLength(shownBefore);
});

for (const active of ["whisper", "granite", "cohere2"] as const) {
    test(`startup restores every installed model choice when ${active} is active`, async () => {
        cohere = [{ id: "cohere-transcribe-2.0-nano" }, { id: "cohere-transcribe-2.0" }];
        saved = { setup_complete: true, active_engine: active, whisper_model: "small.en", granite_model: "granite-speech-5-q4", cohere2_model: "cohere-transcribe-2.0" };
        const view = await launch();
        expect(state.currentModel).toBe("small.en");
        expect(state.currentGranite).toBe("granite-speech-5-q4");
        expect(state.currentCohere2).toBe("cohere-transcribe-2.0");
        expect(saved.whisper_model).toBe("small.en");
        // Load-on-launch preloads the active engine's model, Whisper included.
        expect(invoked("switch_model")).toHaveLength(active === "whisper" ? 1 : 0);
        expect(invoked("init_granite")).toHaveLength(active === "granite" ? 1 : 0);
        expect(invoked("init_cohere2")).toHaveLength(active === "cohere2" ? 1 : 0);
        view.unmount();
    });
}

test("missing inactive model choices fall back to installed models without changing saved preferences", async () => {
    cohere = [{ id: "cohere-transcribe-2.0" }];
    saved = { setup_complete: true, active_engine: "whisper", whisper_model: "small.en", granite_model: "deleted-granite", cohere2_model: "deleted-cohere" };
    const view = await launch();
    expect(state.currentModel).toBe("small.en");
    expect(state.currentGranite).toBe("granite-speech-5-nc");
    expect(state.currentCohere2).toBe("cohere-transcribe-2.0");
    expect(saved.granite_model).toBe("deleted-granite");
    expect(invoked("init_granite")).toHaveLength(0);
    view.unmount();
});

test("the first launch after a factory reset empties the webview's storage before reading it", async () => {
    const kept = new Map([["taurscribe.actionDrafts.1", "[\"old draft\"]"], ["meeting_transcription_model", "whisper-tiny"]]);
    (globalThis as any).localStorage = { clear: () => kept.clear(), getItem: (k: string) => kept.get(k) ?? null, setItem: () => {}, removeItem: (k: string) => kept.delete(k) };
    try {
        resetJustRan = true;
        const view = await launch();
        expect(kept.size).toBe(0);
        expect(calls[0].cmd).toBe("take_factory_reset_completed");
        expect(invoked("set_meeting_transcription_model")).toHaveLength(0);
        view.unmount();

        kept.set("taurscribe.actionDrafts.2", "[]");
        const again = await launch();
        expect(kept.size).toBe(1);
        again.unmount();
    } finally {
        delete (globalThis as any).localStorage;
    }
});

test("a factory reset that didn't finish is shown until the user dismisses it", async () => {
    saved = { setup_complete: true };
    resetFailure = "A file couldn't be removed.";
    const view = await launch();
    expect(notice.title).toBe("Factory reset didn't finish");
    expect(notice.message).toBe("A file couldn't be removed.");
    expect(notice.level).toBe("error");
    notice.actions[0].onClick();
    expect(notice).toBeNull();
    view.unmount();
});

test("an ordinary launch shows no reset notice", async () => {
    saved = { setup_complete: true };
    const view = await launch();
    expect(notice).toBeNull();
    view.unmount();
});

test("a load refused at launch leaves the backend on the saved engine, not Whisper", async () => {
    // With too little free memory the tray said "No speech model downloaded"
    // and a file asked for a Whisper model, though Granite was installed.
    loadError = "Not enough free memory to load Granite Speech 5";
    saved = { setup_complete: true, active_engine: "granite", granite_model: "granite-speech-5-q4" };
    await launch();
    const order = calls.map((c) => c.cmd).filter((c) => c === "select_idle_asr_engine" || c === "init_granite");
    expect(order).toEqual(["select_idle_asr_engine", "init_granite"]);
    expect(invoked("select_idle_asr_engine")[0].args).toEqual({ engine: "granite" });
    expect(state.activeEngine).toBe("granite");
    expect(statuses.some((s) => s.includes("Not enough free memory"))).toBe(true);
});
