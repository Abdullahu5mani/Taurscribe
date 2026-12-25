// Regression tests for dictation / hotkey bugs: dictating into a recorded
// meeting, the no-model check, and Settings closing on a hotkey dictation.
import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";

const listeners = new Map<string, (event: any) => unknown>();
const invoked: { cmd: string; args: any }[] = [];
let responses: Map<string, (args: any) => unknown>;
const realEvent = { ...(await import("@tauri-apps/api/event")) };
mock.module("@tauri-apps/api/event", () => ({
    ...realEvent,
    listen: async (name: string, cb: (event: any) => unknown) => {
        listeners.set(name, cb);
        return () => { if (listeners.get(name) === cb) listeners.delete(name); };
    },
    emit: async () => {},
}));
const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({
    ...realCore,
    invoke: async (cmd: string, args?: any) => {
        invoked.push({ cmd, args });
        const respond = responses.get(cmd);
        if (respond) return respond(args);
        switch (cmd) {
            case "get_granite_status": return { loaded: true, model_id: "granite-test" };
            case "get_audio_source_mode": return "mic";
            case "start_recording": return { ok: true, data: "ok" };
            default: return null;
        }
    },
}));
const { useHotkeyListeners } = await import("../../../src/dictation/useHotkeyListeners");
const { useRecording } = await import("../../../src/dictation/useRecording");
const { useEngineSwitch } = await import("../../../src/models/useEngineSwitch");

let events: string[];
let refs: any;
beforeEach(() => {
    listeners.clear();
    invoked.length = 0;
    responses = new Map();
    events = [];
    refs = {
        // A meeting the hotkey didn't start is recording.
        isRecordingRef: { current: true },
        hotkeyMayStopRef: { current: () => false },
        isLoadingRef: { current: false },
        activeEngineRef: { current: "granite" },
        isFileTranscribingRef: { current: false },
        enableOverlayRef: { current: true },
        asrModelCountsRef: { current: { whisper: 0, granite: 1, cohere2: 0 } },
        handleStartRecordingRef: { current: async () => { events.push("start"); } },
        handleStopRecordingRef: { current: async () => { events.push("stop"); } },
        handleTranscriptionChunkRef: { current: () => {} },
        playErrorRef: { current: () => events.push("error-sound") },
        setHeaderStatusRef: { current: () => {} },
        triggerNoModelAttentionRef: { current: () => events.push("no-model") },
        setLoadedEngine: () => {},
        silenceTimerRef: { current: null },
        setShowSilenceWarning: () => {},
        refreshMacPermissions: async () => {},
    };
});
const mount = async () => {
    const view = renderHook(() => useHotkeyListeners(refs));
    await view.settle();
    return view;
};
const fire = (name: string, payload?: unknown) => listeners.get(name)!({ payload });
const commands = () => invoked.map((c) => c.cmd);
const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));

// The backend cancels a dictation into a meeting when the meeting ends
// (meeting_live::end) and says so with a meeting-live-status event.
test("a meeting dictation cut off by the meeting ending doesn't eat the next meeting's first press", async () => {
    await mount();
    await fire("hotkey-toggle-recording"); // dictate into the call
    expect(commands()).toContain("start_meeting_dictation");
    refs.isRecordingRef.current = false; // the meeting ends (backend cancels the dictation)
    await fire("meeting-live-status", { active: false });
    refs.isRecordingRef.current = true;  // a later meeting is recording
    await fire("hotkey-toggle-recording"); // first press in the new meeting
    expect(commands().filter((c) => c === "start_meeting_dictation")).toHaveLength(2);
    expect(commands()).not.toContain("stop_meeting_dictation");
});

test("the overlay is hidden when the meeting ends during a dictation into it", async () => {
    await mount();
    await fire("hotkey-toggle-recording");
    refs.isRecordingRef.current = false; // the meeting ends
    await fire("meeting-live-status", { active: false });
    await wait(10);
    const overlay = invoked.filter((c) => c.cmd === "set_overlay_state").map((c) => c.args.phase);
    expect(overlay.at(-1)).not.toBe("recording");
});

// A hold-to-talk release that arrives while start_meeting_dictation is still
// in flight stops the dictation as soon as it has started.
test("a quick hold-to-talk tap during a meeting doesn't leave the dictation running", async () => {
    let release!: () => void;
    const gate = new Promise<void>((r) => { release = r; });
    responses.set("start_meeting_dictation", () => gate);
    responses.set("stop_meeting_dictation", () => ({ text: "", history_id: null }));
    await mount();
    const starting = fire("hotkey-start-recording");
    await wait(0);
    await fire("hotkey-stop-recording"); // released before the start replied
    release();
    await starting;
    await wait(10);
    const ended = commands().some((c) => c === "stop_meeting_dictation" || c === "cancel_meeting_dictation");
    expect(ended).toBe(true);
});

// The hotkey's no-model check covers every engine, even one without a count.
test("the hotkey with Cohere Transcribe active and no count for it gives the no-model feedback", async () => {
    refs.isRecordingRef.current = false;
    refs.hotkeyMayStopRef.current = () => true;
    refs.activeEngineRef.current = "cohere2";
    refs.asrModelCountsRef.current = { whisper: 1, granite: 0 } as any; // no Cohere count at all
    await mount();
    await fire("hotkey-start-recording");
    expect(events).toContain("no-model");
    expect(events).not.toContain("start");
});

// A hotkey dictation closes forgotten Settings, but not while Taurscribe has
// focus: the field it will paste into may be inside Settings.
test("a hotkey dictation into a field inside Settings keeps Settings open", async () => {
    const settingsCalls: boolean[] = [];
    const g = globalThis as any;
    const hadDocument = "document" in g;
    const previous = g.document;
    // Focus is in the dictionary input inside the Settings modal.
    const modal = { id: "settings-modal" };
    g.document = { hasFocus: () => true, activeElement: { tagName: "INPUT", closest: (sel: string) => (sel.includes("settings-modal") || sel.includes("dialog") ? modal : null) } };
    try {
        const noop = () => {};
        const hook = renderHook(() => useRecording({
            profilesRef: { current: [] },
            activeEngineRef: { current: "granite" }, models: [], graniteModels: [{ id: "granite-test" }], cohere2Models: [],
            isFileTranscribingRef: { current: false },
            currentModel: null, currentGraniteModel: "granite-test", currentCohere2Model: null, asrBackend: "cpu",
            setCurrentModel: noop, setLoadedEngine: noop, enableGrammarLMRef: { current: false },
            enableDenoiseRef: { current: true }, enableOverlayRef: { current: false },
            muteBackgroundAudioRef: { current: false }, transcriptionStyleRef: { current: "Clean" },
            setHeaderStatus: noop, setTrayState: async () => {}, setIsSettingsOpen: (open: boolean) => settingsCalls.push(open),
            dictionaryRef: { current: [] }, snippetsRef: { current: [] },
            setSessionPhase: noop, setSessionNotice: noop, setSessionTranscript: noop,
        } as any));
        await hook.handle.current.handleStartRecording(true);
        await hook.settle();
        expect(hook.handle.current.isRecording).toBe(true);
        expect(settingsCalls).not.toContain(false);
    } finally {
        if (hadDocument) g.document = previous; else delete g.document;
    }
});

test("a hotkey dictation while Taurscribe is in the background still closes Settings", async () => {
    const settingsCalls: boolean[] = [];
    const g = globalThis as any;
    const hadDocument = "document" in g;
    const previous = g.document;
    g.document = { hasFocus: () => false };
    try {
        const noop = () => {};
        const hook = renderHook(() => useRecording({
            profilesRef: { current: [] },
            activeEngineRef: { current: "granite" }, models: [], graniteModels: [{ id: "granite-test" }], cohere2Models: [],
            isFileTranscribingRef: { current: false },
            currentModel: null, currentGraniteModel: "granite-test", currentCohere2Model: null, asrBackend: "cpu",
            setCurrentModel: noop, setLoadedEngine: noop, enableGrammarLMRef: { current: false },
            enableDenoiseRef: { current: true }, enableOverlayRef: { current: false },
            muteBackgroundAudioRef: { current: false }, transcriptionStyleRef: { current: "Clean" },
            setHeaderStatus: noop, setTrayState: async () => {}, setIsSettingsOpen: (open: boolean) => settingsCalls.push(open),
            dictionaryRef: { current: [] }, snippetsRef: { current: [] },
            setSessionPhase: noop, setSessionNotice: noop, setSessionTranscript: noop,
        } as any));
        await hook.handle.current.handleStartRecording(true);
        await hook.settle();
        expect(settingsCalls).toEqual([false]);
    } finally {
        if (hadDocument) g.document = previous; else delete g.document;
    }
});

test("toggle pressed twice while a meeting dictation starts starts it once, then stops it", async () => {
    let release!: () => void;
    const gate = new Promise<void>((r) => { release = r; });
    responses.set("start_meeting_dictation", () => gate);
    responses.set("stop_meeting_dictation", () => ({ text: "", history_id: null }));
    await mount();
    const starting = fire("hotkey-toggle-recording");
    await wait(0);
    await fire("hotkey-toggle-recording"); // the second press: stop
    release();
    await starting;
    await wait(10);
    expect(commands().filter((c) => c === "start_meeting_dictation")).toHaveLength(1);
    expect(commands()).toContain("stop_meeting_dictation");
});

test("hold-to-talk let go and held again while it starts keeps dictating", async () => {
    let release!: () => void;
    const gate = new Promise<void>((r) => { release = r; });
    responses.set("start_meeting_dictation", () => gate);
    await mount();
    const starting = fire("hotkey-start-recording");
    await wait(0);
    await fire("hotkey-stop-recording");
    await fire("hotkey-start-recording");
    release();
    await starting;
    await wait(10);
    expect(commands().filter((c) => c === "start_meeting_dictation")).toHaveLength(1);
    expect(commands()).not.toContain("stop_meeting_dictation");
});

test("a meeting that ends while its dictation starts leaves no dictation running", async () => {
    let release!: () => void;
    const gate = new Promise<void>((r) => { release = r; });
    responses.set("start_meeting_dictation", () => gate);
    await mount();
    const starting = fire("hotkey-toggle-recording");
    await wait(0);
    refs.isRecordingRef.current = false;
    await fire("meeting-live-status", { active: false });
    release();
    await starting;
    await wait(10);
    expect(commands()).toContain("cancel_meeting_dictation");
    const overlay = invoked.filter((c) => c.cmd === "set_overlay_state").map((c) => c.args.phase);
    expect(overlay).not.toContain("recording");
});

test("an engine switch times out and clears loading state if file transcription never clears", async () => {
    const statuses: string[] = [];
    const notices: any[] = [];
    const noop = () => {};
    const hook = renderHook(() => useEngineSwitch({
        models: [{ id: "whisper-old" }, { id: "whisper-new" }],
        graniteModels: [],
        cohere2Models: [],
        currentModel: "whisper-old",
        currentGraniteModel: null,
        currentCohere2Model: null,
        setCurrentModel: noop,
        setCurrentGraniteModel: noop,
        setCurrentCohere2Model: noop,
        setBackendInfo: noop,
        setHeaderStatus: (msg: string) => statuses.push(msg),
        setTrayState: async () => {},
        storeRef: { current: null },
        asrBackend: "gpu",
        setAsrBackend: noop,
        isRecordingRef: { current: false },
        isFileTranscribingRef: { current: true },
        fileWaitTimeoutMs: 30,
        downloadProgressRef: { current: {} },
        setSessionNotice: (n: any) => { if (n) notices.push(n); },
    } as any));

    await hook.handle.current.handleModelChange("whisper-new");
    await hook.settle();

    expect(hook.handle.current.isLoading).toBe(false);
    expect(hook.handle.current.isLoadingRef.current).toBe(false);
    expect(commands()).not.toContain("switch_model");
    expect(statuses.at(-1)).toContain("Timed out waiting for file transcription to finish");
    expect(notices.at(-1)?.level).toBe("error");
    expect(notices.at(-1)?.message).toContain("Timed out waiting for file transcription to finish");
});
