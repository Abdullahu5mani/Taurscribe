import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "../frontend/hookHarness";

const listeners = new Map<string, (event: { payload: any }) => void>();
let calls: string[];
let argumentsByCommand: Map<string, any>;
let responses: Map<string, (args?: any) => unknown>;
const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({ ...realCore, invoke: async (cmd: string, args?: unknown) => {
    calls.push(cmd);
    argumentsByCommand.set(cmd, args);
    if (responses.has(cmd)) return responses.get(cmd)!(args);
    switch (cmd) {
        case "get_granite_status": return { loaded: true, model_id: "granite-test" };
        case "get_audio_source_mode": return "mic";
        case "check_meeting_permissions": return { microphone: "granted", system_audio: "granted" };
        case "start_recording": case "pause_recording": case "resume_recording": case "type_text": case "cancel_recording":
            return { ok: true, data: "ok" };
        case "stop_recording": return stopped();
        default: return null;
    }
} }));
const realEvent = { ...(await import("@tauri-apps/api/event")) };
mock.module("@tauri-apps/api/event", () => ({ ...realEvent,
    listen: async (name: string, callback: any) => {
        listeners.set(name, callback);
        return () => { if (listeners.get(name) === callback) listeners.delete(name); };
    }, emit: async () => {},
}));
const { useRecording } = await import("../../src/hooks/useRecording");
const stopped = () => ({ ok: true, data: {
    kind: "dictation", transcript: "final text", warnings: [], recording_path: null,
    meeting_id: null, duration_ms: 2000, too_short: false, history: { status: "saved", id: 1 },
} });
function deferred<T>() {
    let resolve!: (value: T) => void;
    let reject!: (error: unknown) => void;
    const promise = new Promise<T>((done, failed) => { resolve = done; reject = failed; });
    return { promise, resolve, reject };
}
function fixture(options: { grammar?: boolean; mute?: boolean; overlay?: boolean; profiles?: any[]; tray?: (state: string) => Promise<void> } = {}) {
    const phases: string[] = [], notices: any[] = [], transcripts: string[] = [], headers: string[] = [], trays: string[] = [];
    const sounds: string[] = [], saved: number[] = [];
    const noop = () => {};
    const hook = renderHook(() => useRecording({
        profilesRef: { current: options.profiles ?? [] },
        playStart: () => sounds.push("start"), playError: () => sounds.push("error"),
        onHistorySaved: () => saved.push(1),
        activeEngineRef: { current: "granite" }, models: [], graniteModels: [{ id: "granite-test" }], cohere2Models: [],
        currentModel: null, currentGraniteModel: "granite-test", currentCohere2Model: null, asrBackend: "cpu",
        setCurrentModel: noop, setLoadedEngine: noop, enableGrammarLMRef: { current: options.grammar ?? false },
        enableDenoiseRef: { current: true }, enableOverlayRef: { current: options.overlay ?? false },
        muteBackgroundAudioRef: { current: options.mute ?? false }, transcriptionStyleRef: { current: "Clean" },
        setHeaderStatus: (s: string) => headers.push(s), setTrayState: async (state: string) => { trays.push(state); await options.tray?.(state); }, setIsSettingsOpen: noop,
        dictionaryRef: { current: [] }, snippetsRef: { current: [] },
        setSessionPhase: (s: string) => phases.push(s), setSessionNotice: (n: any) => notices.push(n),
        setSessionTranscript: (s: string) => transcripts.push(s),
    } as any));
    return { ...hook, phases, notices, transcripts, headers, trays, sounds, saved };
}
const fire = (event: string, payload: unknown) => listeners.get(event)!({ payload });
beforeEach(() => { calls = []; argumentsByCommand = new Map(); responses = new Map(); listeners.clear(); });
// What start_recording does when it can't record: it announces that nothing is
// recording, then replies with the error.
const refusedStart = (message: string) => () => {
    fire("recording-state", { is_recording: false, is_dual_channel: false, is_in_person: false });
    return { ok: false, error: { code: "start_failed", message } };
};

// Discovery assertions express the required behavior. Run explicitly with
// bun test tests/frontend; failures identify product bugs, not accepted outcomes.

test("a completed Stop cannot be undone by a delayed Start response", async () => {
    const pending = deferred<any>(); responses.set("start_recording", () => pending.promise);
    const h = fixture(); await h.settle();
    const start = h.handle.current.handleStartRecording(); await h.settle();
    fire("recording-state", { is_recording: true, is_dual_channel: false }); await h.settle();
    await h.handle.current.handleStopRecording();
    fire("recording-state", { is_recording: false, is_dual_channel: false });
    pending.resolve({ ok: true, data: "started" }); await start; await h.settle();
    expect(calls.filter(c => c === "stop_recording")).toHaveLength(1);
    expect(h.handle.current.isRecording).toBe(false);
    expect(h.phases.at(-1)).not.toBe("recording");
});

test("a rejected Stop keeps the still-running capture visible and retryable", async () => {
    const h = fixture(); await h.handle.current.handleStartRecording();
    responses.set("stop_recording", () => { throw "A recording is starting or finishing; try again in a moment"; });
    await h.handle.current.handleStopRecording(); await h.settle();
    expect(h.handle.current.isProcessingTranscript).toBe(false);
    expect(h.handle.current.isRecording).toBe(true);
    expect(h.handle.current.isRecordingRef.current).toBe(true);
});

test("a failed old Start cannot clear a newer externally started session", async () => {
    const pending = deferred<any>(); responses.set("start_recording", () => pending.promise);
    const h = fixture(); await h.settle();
    const start = h.handle.current.handleStartRecording(); await h.settle();
    fire("recording-state", { is_recording: true, is_dual_channel: true });
    pending.reject("A recording is starting or finishing; try again in a moment");
    await start; await h.settle();
    expect(h.handle.current.isRecording).toBe(true);
    expect(h.handle.current.isDualChannelRecording).toBe(true);
});

test("a Start whose own recording event arrives before its reply finishes starting", async () => {
    // The backend emits recording-state before start_recording replies.
    const pending = deferred<any>(); responses.set("start_recording", () => pending.promise);
    const h = fixture(); await h.settle();
    const start = h.handle.current.handleStartRecording(); await h.settle();
    fire("recording-state", { is_recording: true, is_dual_channel: false });
    pending.resolve({ ok: true, data: "started" });
    await start; await h.settle();
    expect(h.handle.current.isRecording).toBe(true);
    expect(h.headers).toContain("Recording started");
});

test("a Stop between a Start's event and its reply still wins", async () => {
    const pending = deferred<any>(); responses.set("start_recording", () => pending.promise);
    const h = fixture(); await h.settle();
    const start = h.handle.current.handleStartRecording(); await h.settle();
    fire("recording-state", { is_recording: true, is_dual_channel: false });
    fire("recording-state", { is_recording: false, is_dual_channel: false });
    pending.resolve({ ok: true, data: "started" });
    await start; await h.settle();
    expect(h.handle.current.isRecording).toBe(false);
    expect(h.headers).not.toContain("Recording started");
});

test("a quick Stop replaces \"Recording started\", whichever engine transcribes", async () => {
    const stop = deferred<any>(); responses.set("stop_recording", () => stop.promise);
    const h = fixture(); await h.settle();
    await h.handle.current.handleStartRecording(); await h.settle();
    expect(h.headers.at(-1)).toBe("Recording started");
    const stopping = h.handle.current.handleStopRecording(); await h.settle();
    expect(h.headers.at(-1)).toBe("Processing transcription...");
    stop.reject("stopped by the test"); await stopping;
});

test("backend mode reconciliation wins over the delayed UI Start mode", async () => {
    const pending = deferred<any>(); responses.set("start_recording", () => pending.promise);
    const h = fixture(); await h.settle();
    const start = h.handle.current.handleStartRecording(false, "mic"); await h.settle();
    // The backend accepted a meeting start while the UI command was pending.
    fire("recording-state", { is_recording: true, is_dual_channel: true });
    pending.resolve({ ok: false, error: { code: "already_recording", message: "Already recording" } });
    await start; await h.settle();
    expect(h.handle.current.isRecording).toBe(true);
    expect(h.handle.current.isDualChannelRecording).toBe(true);
});

test("duplicate voice busy events do not prevent recording after enrollment finishes", async () => {
    const h = fixture(); await h.settle();
    fire("voice-enrollment-state", { active: true });
    fire("voice-enrollment-state", { active: true });
    await h.handle.current.handleStartRecording();
    fire("voice-enrollment-state", { active: false });
    await h.handle.current.handleStartRecording(); await h.settle();
    expect(calls.filter(c => c === "start_recording")).toHaveLength(1);
    expect(h.handle.current.isVoiceEnrolling).toBe(false);
});

test.each(["call", "in-person"])("a stopped session cannot paste into or overwrite a newer external %s meeting", async (mode) => {
    const h = fixture(); await h.handle.current.handleStartRecording();
    const pending = deferred<any>(); responses.set("stop_recording", () => pending.promise);
    const stop = h.handle.current.handleStopRecording(); await h.settle();
    fire("recording-state", { is_recording: false, is_dual_channel: false });
    fire("recording-state", { is_recording: true, is_dual_channel: mode === "call", is_in_person: mode === "in-person" });
    h.handle.current.handleTranscriptionChunk("new meeting speech");
    pending.resolve(stopped()); await stop; await h.settle();
    expect(h.handle.current.isRecording).toBe(true);
    expect(h.handle.current.isDualChannelRecording).toBe(mode === "call");
    expect(h.handle.current.isInPersonRecording).toBe(mode === "in-person");
    expect(calls.filter(c => c === "type_text")).toHaveLength(0);
    expect(h.transcripts.at(-1)).toBe("new meeting speech");
});

test("a dictation that stops as a call starts is typed only into the window it was made in", async () => {
    const h = fixture(); await h.handle.current.handleStartRecording();
    const pending = deferred<any>(); responses.set("stop_recording", () => pending.promise);
    let typed: any; responses.set("type_text", (args: any) => { typed = args; return { ok: true, data: null }; });
    const stop = h.handle.current.handleStopRecording(); await h.settle();
    fire("recording-state", { is_recording: false, is_dual_channel: false });
    fire("recording-state", { is_recording: true, is_dual_channel: true });
    const outcome = stopped(); outcome.data = { ...outcome.data, target_window: "w1" } as any;
    pending.resolve(outcome); await stop; await h.settle();
    expect(calls.filter(c => c === "type_text")).toHaveLength(1);
    expect(typed.onlyInto).toBe("w1");
    expect(h.handle.current.isDualChannelRecording).toBe(true);
});

test("a stop-state event preserves the transcript while native tail chunks drain", async () => {
    const h = fixture(); await h.handle.current.handleStartRecording();
    h.handle.current.handleTranscriptionChunk("before Stop");
    const pending = deferred<any>(); responses.set("stop_recording", () => pending.promise);
    const stop = h.handle.current.handleStopRecording(); await h.settle();
    fire("recording-state", { is_recording: false, is_dual_channel: false });
    h.handle.current.handleTranscriptionChunk("tail after Stop");
    const visibleTail = h.transcripts.at(-1);
    pending.resolve(stopped()); await stop;
    expect(visibleTail).toBe("before Stop tail after Stop");
});

test("a rejected Stop preserves a paused capture and its background-audio mute", async () => {
    const h = fixture({ mute: true }); await h.handle.current.handleStartRecording();
    await h.handle.current.handlePauseRecording();
    responses.set("stop_recording", () => { throw "A recording is starting or finishing; try again in a moment"; });
    await h.handle.current.handleStopRecording(); await h.settle();
    expect(h.handle.current.isRecording).toBe(true);
    expect(h.handle.current.isPaused).toBe(true);
    expect(calls.filter(c => c === "unmute_system_audio")).toHaveLength(0);
});

test("a delayed Cancel cannot clear a newer externally started recording", async () => {
    const h = fixture(); await h.handle.current.handleStartRecording();
    const pending = deferred<any>(); responses.set("cancel_recording", () => pending.promise);
    const cancel = h.handle.current.handleCancelRecording(); await h.settle();
    fire("recording-state", { is_recording: false, is_dual_channel: false });
    fire("recording-state", { is_recording: true, is_dual_channel: true });
    pending.resolve({ ok: true, data: null }); await cancel; await h.settle();
    expect(h.handle.current.isRecording).toBe(true);
    expect(h.handle.current.isDualChannelRecording).toBe(true);
    expect(h.notices.at(-1)?.title).not.toBe("Recording discarded");
});

test("a structured Cancel error must not claim that the recording was discarded", async () => {
    const h = fixture(); await h.handle.current.handleStartRecording();
    responses.set("cancel_recording", () => ({ ok: false, error: { code: "not_recording", message: "Not recording" } }));
    await h.handle.current.handleCancelRecording(); await h.settle();
    expect(h.headers.at(-1)).toContain("Not recording");
    expect(h.notices.at(-1)?.title).not.toBe("Recording discarded");
});

test("an old Stop cannot clear the processing flag owned by a newer Stop", async () => {
    const h = fixture(); await h.handle.current.handleStartRecording();
    const old = deferred<any>(); responses.set("stop_recording", () => old.promise);
    const firstStop = h.handle.current.handleStopRecording(); await h.settle();
    fire("recording-state", { is_recording: false, is_dual_channel: false });
    fire("recording-state", { is_recording: true, is_dual_channel: true }); await h.settle();
    expect(h.handle.current.isProcessingTranscript).toBe(false);
    const current = deferred<any>(); responses.set("stop_recording", () => current.promise);
    const secondStop = h.handle.current.handleStopRecording(); await h.settle();
    expect(calls.filter(c => c === "stop_recording")).toHaveLength(2);
    old.resolve(stopped()); await firstStop; await h.settle();
    const stillBusy = h.handle.current.isProcessingTranscript;
    current.resolve({ ...stopped(), data: { ...stopped().data, kind: "meeting" } }); await secondStop;
    expect(stillBusy).toBe(true);
});

test("Cancel holds the busy state until native discard finishes", async () => {
    const h = fixture(); await h.handle.current.handleStartRecording();
    const pending = deferred<any>(); responses.set("cancel_recording", () => pending.promise);
    const cancel = h.handle.current.handleCancelRecording(); await h.settle();
    fire("recording-state", { is_recording: false, is_dual_channel: false }); await h.settle();
    const busyDuringDiscard = h.handle.current.isProcessingTranscript;
    pending.resolve({ ok: true, data: null }); await cancel; await h.settle();
    expect(busyDuringDiscard).toBe(true);
    expect(h.handle.current.isProcessingTranscript).toBe(false);
});

test("a cancelled Start releases a mute command that completed after Stop", async () => {
    let muted = false;
    const pending = deferred<null>();
    responses.set("mute_system_audio", () => pending.promise.then(() => { muted = true; }));
    responses.set("unmute_system_audio", () => { muted = false; return null; });
    responses.set("stop_recording", () => ({ ok: false, error: { code: "not_recording", message: "Not recording" } }));
    const h = fixture({ mute: true });
    const start = h.handle.current.handleStartRecording(); await h.settle();
    await h.handle.current.handleStopRecording();
    pending.resolve(null); await start; await h.settle();
    expect(muted).toBe(false);
    expect(calls.filter(c => c === "start_recording")).toHaveLength(0);
});

test("a dictation pastes while the stopped meeting before it is still being transcribed", async () => {
    const h = fixture(); await h.settle();
    await h.handle.current.handleStartRecording(false, "dual_channel"); await h.settle();
    const meeting = deferred<any>(); responses.set("stop_recording", () => meeting.promise);
    const meetingStop = h.handle.current.handleStopRecording(); await h.settle();
    fire("recording-state", { is_recording: false, is_dual_channel: false }); await h.settle();
    // The meeting's final pass is still running: it is not a dictation clip.
    expect(h.handle.current.pendingDictations).toBe(0);

    responses.delete("stop_recording");
    await h.handle.current.handleStartRecording();
    fire("recording-state", { is_recording: true, is_dual_channel: false }); await h.settle();
    await h.handle.current.handleStopRecording(); await h.settle();
    expect(calls).toContain("type_text");
    expect(h.handle.current.pendingDictations).toBe(0);

    meeting.resolve({ ...stopped(), data: { ...stopped().data, kind: "meeting", transcript: "meeting text" } });
    await meetingStop; await h.settle();
    expect(calls.filter(c => c === "type_text")).toHaveLength(1);
    expect(argumentsByCommand.get("type_text").text).toBe("final text");
});

// Dec 16 on the MacBook Air: a dictation pressed as a meeting ended never
// started, while the tray said "Recording".
test("a start waits while the meeting that just ended finishes closing", async () => {
    let refusals = 40; // 2 s of "starting or finishing"; the old limit was 1.5 s
    responses.set("start_recording", () => {
        if (refusals-- > 0) throw "A recording is starting or finishing; try again in a moment";
        return { ok: true, data: "started" };
    });
    const h = fixture(); await h.settle();
    await h.handle.current.handleStartRecording(true); await h.settle();
    expect(h.handle.current.isRecording).toBe(true);
    expect(calls.filter(c => c === "start_recording").length).toBe(41);
});

test("the tray says Recording only once the recording has started", async () => {
    responses.set("start_recording", refusedStart("No microphone"));
    const failed = fixture(); await failed.settle();
    await failed.handle.current.handleStartRecording(true); await failed.settle();
    expect(failed.trays).not.toContain("recording");
    responses.delete("start_recording");
    const started = fixture(); await started.settle();
    await started.handle.current.handleStartRecording(true); await started.settle();
    expect(started.trays).toContain("recording");
});

// Audit F7: the start waits for the tray, then must still be current.
test("a Stop pressed while the tray switches to Recording is not undone", async () => {
    const trayGate = deferred<void>();
    const h = fixture({ tray: (state) => state === "recording" ? trayGate.promise : Promise.resolve() });
    await h.settle();
    const start = h.handle.current.handleStartRecording(true); await h.settle();
    fire("recording-state", { is_recording: false, is_dual_channel: false });
    trayGate.resolve();
    await start; await h.settle();
    expect(h.handle.current.isRecording).toBe(false);
    expect(h.headers).not.toContain("Recording started");
});

// Audit F16: a dictation refused while a meeting is processing.
test("a failed start while a meeting is processing keeps the processing tray", async () => {
    const h = fixture(); await h.settle();
    await h.handle.current.handleStartRecording(false, "dual_channel"); await h.settle();
    const stopping = deferred<any>(); responses.set("stop_recording", () => stopping.promise);
    const stop = h.handle.current.handleStopRecording(); await h.settle();
    expect(h.handle.current.isProcessingTranscript).toBe(true);
    responses.set("start_recording", refusedStart("Use an already loaded speech model"));
    h.trays.length = 0;
    await h.handle.current.handleStartRecording(true); await h.settle();
    expect(h.trays).not.toContain("ready");
    stopping.resolve({ ok: true, data: { kind: "meeting", transcript: "", warnings: [], recording_path: null, meeting_id: 1, duration_ms: 1000, too_short: false, history: { status: "skipped" } } });
    await stop; await h.settle();
});

// Audit F8: with the window closed, a refused hotkey start used to just hide the overlay.
test("a refused hotkey start says so in the overlay", async () => {
    const phases: string[] = [];
    responses.set("set_overlay_state", () => { phases.push(argumentsByCommand.get("set_overlay_state")?.phase); return null; });
    responses.set("start_recording", refusedStart("No microphone"));
    const h = fixture({ overlay: true }); await h.settle();
    await h.handle.current.handleStartRecording(true); await h.settle();
    await new Promise(r => setTimeout(r, 20)); await h.settle();
    expect(phases).toContain("start_failed");
    expect(calls).toContain("show_overlay");
});

test("a start the backend refuses says why, with the error sound", async () => {
    responses.set("get_granite_status", () => ({ loaded: false, model_id: null }));
    responses.set("start_recording", refusedStart("No input device found."));
    const h = fixture(); await h.settle();
    await h.handle.current.handleStartRecording(); await h.settle();
    expect(h.handle.current.isRecording).toBe(false);
    expect(h.notices.at(-1)).toMatchObject({ title: "Recording failed to start", message: "No input device found." });
    // Not left on "Loading Granite… you can start talking".
    expect(h.headers.at(-1)).toBe("Error: No input device found.");
    expect(h.phases.at(-1)).toBe("error");
    expect(h.sounds).toEqual(["start", "error"]);
});

test.each(["dual_channel", "in_person"])("a %s meeting that cannot start says why", async (source) => {
    responses.set("start_recording", refusedStart("Could not open the call audio"));
    const h = fixture(); await h.settle();
    await h.handle.current.handleStartRecording(false, source); await h.settle();
    expect(h.notices.at(-1)).toMatchObject({ title: "Recording failed to start" });
    expect(h.handle.current.isDualChannelRecording || h.handle.current.isInPersonRecording).toBe(false);
});

test("a refused start is still reported when its announcement arrives after the reply", async () => {
    const tray = deferred<void>();
    responses.set("start_recording", () => ({ ok: false, error: { code: "start_failed", message: "No microphone" } }));
    const h = fixture({ tray: (state) => state === "ready" ? tray.promise : Promise.resolve() });
    await h.settle();
    const start = h.handle.current.handleStartRecording(); await h.settle();
    fire("recording-state", { is_recording: false, is_dual_channel: false });
    tray.resolve(); await start; await h.settle();
    expect(h.notices.at(-1)).toMatchObject({ title: "Recording failed to start" });
});

const transcribing = async (h: ReturnType<typeof fixture>, fromHotkey = false) => {
    await h.handle.current.handleStartRecording(fromHotkey); await h.settle();
    const pending = deferred<any>(); responses.set("stop_recording", () => pending.promise);
    const stop = h.handle.current.handleStopRecording(); await h.settle();
    calls.length = 0;
    return { finish: async () => { pending.resolve(stopped()); await stop; await h.settle(); } };
};

test("a call started while the last dictation is transcribing can be heard", async () => {
    const h = fixture({ mute: true }); await h.settle();
    const first = await transcribing(h);
    await h.handle.current.handleStartRecording(false, "dual_channel"); await h.settle();
    // Audible from the start of the call, not once the dictation is done.
    expect(calls).toContain("unmute_system_audio");
    expect(calls.indexOf("unmute_system_audio")).toBeLessThan(calls.indexOf("start_recording"));
    await first.finish();
});

test("a meeting started from outside while a dictation is transcribing can be heard", async () => {
    const h = fixture({ mute: true }); await h.settle();
    const first = await transcribing(h);
    fire("recording-state", { is_recording: true, is_dual_channel: true }); await h.settle();
    expect(calls).toContain("unmute_system_audio");
    await first.finish();
});

test("a new dictation started while the last is transcribing stays muted", async () => {
    const h = fixture({ mute: true }); await h.settle();
    const first = await transcribing(h);
    await h.handle.current.handleStartRecording(); await h.settle();
    // The older one pastes only after the newer stops, so don't wait for it here.
    const done = first.finish(); await h.settle();
    expect(h.handle.current.isRecording).toBe(true);
    expect(calls).not.toContain("unmute_system_audio");
    responses.delete("stop_recording");
    await h.handle.current.handleStopRecording(); await done; await h.settle();
    expect(calls).toContain("unmute_system_audio");
});

test("an app set to Original leaves the processing status once pasted", async () => {
    responses.set("get_active_context_preview", () => ({ active_window: "Terminal" }));
    const h = fixture({ grammar: true, profiles: [{ id: "t", name: "Terminal", pattern: "Terminal", enabled: true, style: "Original", vocabulary: [] }] });
    await h.settle();
    await h.handle.current.handleStartRecording(); await h.settle();
    await h.handle.current.handleStopRecording(); await h.settle();
    expect(calls).toContain("type_text");
    expect(calls).not.toContain("correct_text");
    expect(h.headers.at(-1)).toBe("Done!");
});

test("a dictation held back because a call started is announced", async () => {
    const h = fixture(); await h.settle();
    const first = await transcribing(h);
    await h.handle.current.handleStartRecording(false, "dual_channel"); await h.settle();
    await first.finish();
    expect(calls).not.toContain("type_text");
    expect(h.notices.at(-1)?.title).toBe("Dictation not pasted");
    expect(h.notices.at(-1)?.message).toContain("History");
    // The call keeps the status.
    expect(h.phases.at(-1)).toBe("recording");
    expect(h.handle.current.isDualChannelRecording).toBe(true);
});

test("a paste that fails after a newer dictation started stays announced when that one finishes", async () => {
    let pastes = 0;
    responses.set("type_text", () => ++pastes === 1 ? { ok: false, error: { code: "paste_failed", message: "no" } } : { ok: true });
    const h = fixture(); await h.settle();
    const first = await transcribing(h);
    await h.handle.current.handleStartRecording(); await h.settle();
    const done = first.finish(); await h.settle();
    responses.delete("stop_recording");
    await h.handle.current.handleStopRecording(); await done; await h.settle();
    expect(pastes).toBe(2);
    expect(h.notices.at(-1)?.title).toBe("Dictation not pasted");
});

test("a failed transcription shows up in the history list", async () => {
    responses.set("stop_recording", () => ({ ok: true, data: { ...stopped().data, transcript: "" } }));
    const h = fixture(); await h.settle();
    await h.handle.current.handleStartRecording(); await h.settle();
    await h.handle.current.handleStopRecording(); await h.settle();
    expect(h.saved).toHaveLength(1);
});
