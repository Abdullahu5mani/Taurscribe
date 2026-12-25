import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";

// App shell startup: when the main window is shown.
type Calls = { cmd: string; args?: any }[];
let calls: Calls;
let saved: Record<string, unknown>;
let holdLoad: Promise<void> | null;
let engineState: any;

const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({
    ...realCore,
    invoke: async (cmd: string, args?: any) => {
        calls.push({ cmd, args });
        switch (cmd) {
            case "take_factory_reset_completed": return false;
            case "get_backend_info": return "Metal";
            case "get_download_status": return [];
            case "list_models": return [{ id: "base.en" }];
            case "list_granite_models": return [{ id: "granite-speech-5-q4" }];
            case "list_cohere2_models": return [];
            case "get_engine_selection_state": return engineState;
            case "init_granite":
                if (holdLoad) await holdLoad;
                return { ok: true, data: "" };
            default: return null;
        }
    },
}));
const realStore = { ...(await import("@tauri-apps/plugin-store")) };
mock.module("@tauri-apps/plugin-store", () => ({
    ...realStore,
    Store: {
        load: async () => ({
            get: async (key: string) => saved[key],
            entries: async () => Object.entries(saved),
            set: async (key: string, value: unknown) => { saved[key] = value; },
            delete: async (key: string) => { delete saved[key]; },
            save: async () => {},
        }),
    },
}));
const { useInitialLoad } = await import("../../../src/shared/useInitialLoad");

const params = () => {
    const nop = () => {};
    return {
        setModels: nop, setCurrentModel: nop, setGraniteModels: nop, setCurrentGraniteModel: nop,
        setCohere2Models: nop, setCurrentCohere2Model: nop, setSettingsModels: nop,
        setLoadedEngine: nop, setActiveEngine: nop,
        activeEngineRef: { current: "whisper" as any }, isLoadingRef: { current: false },
        setIsLoading: nop, setLoadingMessage: nop, setBackendInfo: nop, setHeaderStatus: nop,
        setShowSetupWizard: nop, setIsInitialLoading: nop, setCloseBehavior: nop, storeRef: { current: null as any },
    };
};
const invoked = (cmd: string) => calls.filter((c) => c.cmd === cmd);
const tick = () => new Promise((r) => setTimeout(r, 0));

beforeEach(() => {
    calls = [];
    saved = {};
    holdLoad = null;
    engineState = { active_engine: "whisper", selected_model_id: null, loaded_engine: null, loaded_model_id: null };
});

// The window must not wait for a launch-time model load: its loading state is
// part of the window.
test("the window is shown while a saved Granite model loads at launch, not after", async () => {
    saved = { setup_complete: true, active_engine: "granite", granite_model: "granite-speech-5-q4" };
    let release!: () => void;
    holdLoad = new Promise((r) => { release = r; });
    const view = renderHook(() => useInitialLoad(params() as any));
    for (let i = 0; i < 50 && invoked("init_granite").length === 0; i++) await tick();
    expect(invoked("init_granite")).toHaveLength(1); // the load is in flight
    try {
        expect(invoked("show_main_window")).toHaveLength(1);
    } finally {
        release();
        for (let i = 0; i < 10; i++) await tick();
        view.unmount();
    }
});

// On Windows/Linux there is no Dock, so with no tray icon a hidden launch
// would leave no way to the window.
test("Start hidden still shows the window on Windows when the tray icon is off", async () => {
    const nav = globalThis.navigator as any;
    const original = Object.getOwnPropertyDescriptor(nav, "platform");
    Object.defineProperty(nav, "platform", { value: "Win32", configurable: true });
    try {
        saved = { setup_complete: true, start_hidden: true, show_tray_icon: false };
        const view = renderHook(() => useInitialLoad(params() as any));
        await view.settle();
        expect(invoked("show_main_window")).toHaveLength(1);
        view.unmount();
    } finally {
        if (original) Object.defineProperty(nav, "platform", original);
        else delete nav.platform;
    }
});
