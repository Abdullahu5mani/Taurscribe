import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";

// The app-wide event listeners (useHotkeyListeners): the global hotkey's
// start / stop / toggle rules, and what happens when the microphone
// disconnects, falls back to another device, or the recording writer fails.
const listeners = new Map<string, (event: any) => unknown>();
const invoked: string[] = [];
const realEvent = { ...(await import("@tauri-apps/api/event")) };
mock.module("@tauri-apps/api/event", () => ({
    ...realEvent,
    listen: async (name: string, cb: (event: any) => unknown) => {
        listeners.set(name, cb);
        return () => { if (listeners.get(name) === cb) listeners.delete(name); };
    },
}));
const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({
    ...realCore,
    invoke: async (cmd: string) => { invoked.push(cmd); return null; },
}));
const { useHotkeyListeners } = await import("../../../src/dictation/useHotkeyListeners");
const { setInFlightLoad, mayStartDuringLoad } = await import("../../../src/models/inFlightLoad");

let events: string[];
let statuses: string[];
let refs: any;
let stopGate: Promise<void> | null;
let startGate: Promise<void> | null;
beforeEach(() => {
    listeners.clear();
    invoked.length = 0;
    events = [];
    statuses = [];
    stopGate = null;
    startGate = null;
    refs = {
        isRecordingRef: { current: false },
        isLoadingRef: { current: false },
        activeEngineRef: { current: "whisper" },
        isFileTranscribingRef: { current: false },
        enableOverlayRef: { current: true },
        asrModelCountsRef: { current: { whisper: 1, granite: 0, cohere2: 0 } },
        handleStartRecordingRef: { current: async () => { events.push("start"); if (startGate) await startGate; refs.isRecordingRef.current = true; } },
        handleStopRecordingRef: { current: async () => { events.push("stop"); if (stopGate) await stopGate; refs.isRecordingRef.current = false; } },
        handleTranscriptionChunkRef: { current: () => {} },
        playErrorRef: { current: () => events.push("error-sound") },
        setHeaderStatusRef: { current: (msg: string) => statuses.push(msg) },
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
const fire = async (name: string, payload?: unknown) => { await listeners.get(name)!({ payload }); };
const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));

test("the hotkey starts, then stops after the debounce window", async () => {
    await mount();
    await fire("hotkey-start-recording");
    expect(events).toEqual(["start"]);
    await fire("hotkey-stop-recording");
    expect(events).toEqual(["start", "stop"]);
    expect(invoked).toContain("cli_ui_ready");
});

test("a start that failed is not retried by presses within 350 ms", async () => {
    refs.handleStartRecordingRef.current = async () => { events.push("start"); }; // never records
    await mount();
    await fire("hotkey-start-recording");
    await fire("hotkey-start-recording");
    expect(events).toEqual(["start"]);
    await wait(360);
    await fire("hotkey-start-recording");
    expect(events).toEqual(["start", "start"]);
});

test("hold-to-talk: let go and held again while it starts keeps recording", async () => {
    let release!: () => void;
    startGate = new Promise((r) => { release = r; });
    await mount();
    const starting = fire("hotkey-start-recording");
    await wait(0);
    await fire("hotkey-stop-recording");
    await fire("hotkey-start-recording"); // held down again
    release();
    await starting;
    await wait(300);
    expect(events).toEqual(["start"]);
    expect(refs.isRecordingRef.current).toBe(true);
    await fire("hotkey-stop-recording");
    expect(events).toEqual(["start", "stop"]);
});

test("a second dictation right after a quick one starts at once", async () => {
    await mount();
    await fire("hotkey-start-recording");
    await fire("hotkey-stop-recording");
    await fire("hotkey-start-recording");
    expect(events).toEqual(["start", "stop", "start"]);
    expect(refs.isRecordingRef.current).toBe(true);
});

test("held again while the last dictation is stopping: it starts once the stop is done", async () => {
    let release!: () => void;
    await mount();
    await fire("hotkey-start-recording");
    stopGate = new Promise((r) => { release = r; });
    const stopping = fire("hotkey-stop-recording");
    await wait(0);
    refs.isRecordingRef.current = true; // still winding down
    await fire("hotkey-start-recording");
    release();
    await stopping;
    await wait(0);
    expect(events).toEqual(["start", "stop", "start"]);
    expect(refs.isRecordingRef.current).toBe(true);
});

for (const presses of [2, 3, 4, 5]) {
    test(`toggle pressed ${presses} times while it starts ends in the state of the last press`, async () => {
        let release!: () => void;
        startGate = new Promise((r) => { release = r; });
        await mount();
        const starting = fire("hotkey-toggle-recording");
        await wait(0);
        for (let i = 1; i < presses; i++) await fire("hotkey-toggle-recording");
        release();
        await starting;
        await wait(300);
        expect(refs.isRecordingRef.current).toBe(presses % 2 === 1);
        expect(events).toEqual(presses % 2 === 1 ? ["start"] : ["start", "stop"]);
    });
}

test("toggle: press to start, press to stop", async () => {
    await mount();
    await fire("hotkey-toggle-recording");
    await fire("hotkey-toggle-recording");
    expect(events).toEqual(["start", "stop"]);
});

test("a stop pressed while the recording is still starting stops it once it has started", async () => {
    let release!: () => void;
    startGate = new Promise((r) => { release = r; });
    await mount();
    const starting = fire("hotkey-start-recording");
    await wait(0);
    await fire("hotkey-stop-recording"); // key released before start finished
    expect(events).toEqual(["start"]);
    release();
    await starting;
    await wait(300);
    expect(events).toEqual(["start", "stop"]);
});

test("the hotkey accepts file jobs and still refuses model loading or missing models", async () => {
    await mount();
    refs.isLoadingRef.current = true;
    await fire("hotkey-start-recording");
    expect(events).toEqual(["error-sound"]);
    expect(invoked).toContain("show_overlay");

    refs.isLoadingRef.current = false;
    refs.isFileTranscribingRef.current = true;
    await wait(360);
    await fire("hotkey-start-recording");
    expect(events).toEqual(["error-sound", "start"]);
    refs.isRecordingRef.current = false;

    refs.isFileTranscribingRef.current = false;
    refs.activeEngineRef.current = "granite";
    await wait(360);
    await fire("hotkey-start-recording");
    expect(events).toEqual(["error-sound", "start", "error-sound", "no-model"]);
});

test("the hotkey starts during the launch load of the active engine's model, not another engine's", async () => {
    await mount();
    refs.isLoadingRef.current = true;
    setInFlightLoad({ engine: "whisper", modelId: "base.en" });
    try {
        await fire("hotkey-start-recording");
        expect(events).toEqual(["start"]);
        await fire("hotkey-stop-recording");
        expect(events).toEqual(["start", "stop"]);

        setInFlightLoad({ engine: "granite", modelId: "granite-speech-5" });
        await wait(360);
        await fire("hotkey-start-recording");
        expect(events).toEqual(["start", "stop", "error-sound"]);
    } finally {
        setInFlightLoad(null);
        refs.isLoadingRef.current = false;
    }
});

test("only a known load of the same engine lets a dictation start", () => {
    expect(mayStartDuringLoad(null, "whisper")).toBe(false);
    expect(mayStartDuringLoad({ engine: "whisper", modelId: "base.en" }, "whisper")).toBe(true);
    expect(mayStartDuringLoad({ engine: "cohere2", modelId: "c" }, "granite")).toBe(false);
});

test("a disconnected microphone stops the recording once and says why", async () => {
    let release!: () => void;
    stopGate = new Promise((r) => { release = r; });
    refs.isRecordingRef.current = true;
    // As useRecording does: not recording any more from the moment it stops.
    const stop = refs.handleStopRecordingRef.current;
    refs.handleStopRecordingRef.current = () => { const stopping = stop(); refs.isRecordingRef.current = false; return stopping; };
    await mount();
    await fire("audio-disconnected", { code: "audio_device_disconnected", message: "The requested device is no longer available." });
    await fire("audio-disconnected", { code: "audio_device_disconnected", message: "The requested device is no longer available." });
    await fire("hotkey-stop-recording"); // the user also presses stop
    release();
    await wait(0);
    expect(events).toEqual(["stop"]);
    expect(statuses[0]).toBe("Microphone disconnected: The requested device is no longer available.");
});

test("the hotkey dictates while a meeting that ended by itself is still being transcribed", async () => {
    refs.isRecordingRef.current = true;
    // As useRecording does: the recording ends at once, the promise only once the meeting is transcribed.
    let transcribed!: () => void;
    refs.handleStopRecordingRef.current = async () => {
        events.push("stop"); refs.isRecordingRef.current = false;
        await new Promise<void>((r) => { transcribed = r; });
    };
    await mount();
    await fire("audio-disconnected", { code: "meeting_capture_lost", message: "lost" });
    await wait(0);
    await fire("hotkey-start-recording");
    await wait(20);
    expect(events).toEqual(["stop", "start"]);
    transcribed();
});

test("a disconnect when not recording only shows the message; older string payloads still work", async () => {
    await mount();
    await fire("audio-disconnected", "device removed");
    expect(events).toEqual([]);
    expect(statuses).toEqual(["Microphone disconnected: device removed"]);
});

test("after a disconnect stops the recording, the next start works (retry)", async () => {
    refs.isRecordingRef.current = true;
    await mount();
    await fire("audio-disconnected", { message: "gone" });
    await wait(0);
    expect(refs.isRecordingRef.current).toBe(false);
    await fire("hotkey-start-recording");
    expect(events).toEqual(["stop", "start"]);
});

test("a lost meeting capture stops the recording and says it is being saved", async () => {
    refs.isRecordingRef.current = true;
    await mount();
    await fire("audio-disconnected", { code: "meeting_capture_lost", message: "Meeting audio capture could not recover" });
    await wait(0);
    expect(events).toEqual(["stop"]);
    expect(statuses[0]).toBe("Meeting recording stopped: Meeting audio capture could not recover. Saving what was recorded.");
});

test("a missing chosen mic falls back to another device with a notice", async () => {
    await mount();
    await fire("audio-fallback", "MacBook Air Microphone");
    expect(statuses).toEqual(["Mic lost, using fallback: MacBook Air Microphone"]);
});

test("a failing recording writer stops the recording and keeps the message up", async () => {
    refs.isRecordingRef.current = true;
    await mount();
    await fire("recording-write-error", "Could not write recording /tmp/r.wav: disk full");
    await wait(0);
    expect(events).toEqual(["stop"]);
    expect(statuses[0]).toContain("disk full");
});

test("a brief disk stall that drops audio warns but keeps recording", async () => {
    refs.isRecordingRef.current = true;
    await mount();
    await fire("recording-audio-dropped", "The disk fell behind and a moment of audio was lost. Recording continues; the recording will be kept.");
    await wait(0);
    expect(events).toEqual([]);
    expect(statuses[0]).toContain("Recording continues");
});

test("a full recording file stops the recording so the saved part is processed", async () => {
    refs.isRecordingRef.current = true;
    await mount();
    await fire("recording-length-limit", "Recording reached the longest a single recording can be (about 3.1 hours).");
    await wait(0);
    expect(events).toEqual(["stop"]);
});

test("unmounting removes every listener", async () => {
    const view = await mount();
    expect(listeners.size).toBeGreaterThanOrEqual(10);
    view.unmount();
    expect(listeners.size).toBe(0);
});

test("a meeting import can finish in the background while a new capture starts", async () => {
    await mount();
    await fire("hotkey-start-recording");
    expect(events).toEqual(["start"]);
});

test("hold-to-talk during a meeting recording dictates into it and leaves the meeting running", async () => {
    refs.isRecordingRef.current = true;
    refs.hotkeyMayStopRef = { current: () => false };
    await mount();
    await fire("hotkey-start-recording");
    await wait(360);
    await fire("hotkey-stop-recording");
    // The meeting is never stopped or restarted; the dictation taps its mic.
    expect(events).toEqual([]);
    expect(invoked).toContain("start_meeting_dictation");
    expect(invoked).toContain("stop_meeting_dictation");
    expect(invoked.indexOf("start_meeting_dictation")).toBeLessThan(invoked.indexOf("stop_meeting_dictation"));
});

test("the toggle hotkey dictates during a meeting recording it didn't start, without ending it", async () => {
    refs.isRecordingRef.current = true;
    refs.hotkeyMayStopRef = { current: () => false };
    await mount();
    await fire("hotkey-toggle-recording");
    expect(events).toEqual([]);
    expect(invoked).toContain("start_meeting_dictation");
    // A second press ends the dictation, not the meeting.
    await fire("hotkey-toggle-recording");
    expect(events).toEqual([]);
    expect(invoked).toContain("stop_meeting_dictation");
});

test("`taurscribe stop` still ends a meeting recording, and the hotkey ends one it started", async () => {
    refs.isRecordingRef.current = true;
    refs.hotkeyMayStopRef = { current: () => false };
    const cli = await mount();
    await fire("hotkey-stop-recording", { source: "cli" });
    expect(events).toEqual(["stop"]);

    refs.isRecordingRef.current = true;
    await fire("hotkey-toggle-recording", { source: "cli" });
    expect(events).toEqual(["stop", "stop"]);
    expect(invoked).not.toContain("start_meeting_dictation");
    cli.unmount();

    // Anything that is not exactly source "cli" still hits the meeting block.
    for (const payload of [undefined, null, {}, { source: "hotkey" }, { source: "CLI" }, { source: "" }, "cli"]) {
        events.length = 0;
        invoked.length = 0;
        refs.isRecordingRef.current = true;
        refs.hotkeyMayStopRef = { current: () => false };
        const view = await mount();
        await fire("hotkey-stop-recording", payload);
        await fire("hotkey-toggle-recording", payload);
        expect(events).toEqual([]);
        expect(invoked).toContain("start_meeting_dictation");
        view.unmount();
    }

    events.length = 0;
    refs.isRecordingRef.current = true;
    refs.hotkeyMayStopRef = { current: () => true };
    await mount();
    await wait(360);
    await fire("hotkey-toggle-recording");
    expect(events).toEqual(["stop"]);
});

const withSilenceClock = async (check: (clock: { advance: (ms: number) => void; pending: () => number; warnings: boolean[] }) => Promise<void>) => {
    const warnings: boolean[] = [];
    refs.setShowSilenceWarning = (value: boolean) => warnings.push(value);
    const view = await mount();
    const originalSet = globalThis.setTimeout, originalClear = globalThis.clearTimeout;
    let now = 0, next = 0;
    const tasks = new Map<number, { at: number; callback: () => void }>();
    globalThis.setTimeout = ((callback: () => void, ms = 0) => { const id = ++next; tasks.set(id, { at: now + ms, callback }); return id; }) as any;
    globalThis.clearTimeout = ((id: number) => { tasks.delete(id); }) as any;
    try {
        await check({ warnings, pending: () => tasks.size, advance: (ms) => {
            now += ms;
            for (const [id, task] of [...tasks]) if (task.at <= now) { tasks.delete(id); task.callback(); }
        } });
    } finally {
        view.unmount();
        globalThis.setTimeout = originalSet; globalThis.clearTimeout = originalClear;
    }
};

test("meeting listeners stay quiet through a full minute of microphone silence", async () => {
    refs.isRecordingRef.current = true;
    refs.isMeetingRecordingRef = { current: true };
    await withSilenceClock(async clock => {
        await fire("audio-level", .5);
        await fire("audio-level", 0);
        clock.advance(60_000);
        await fire("audio-level", 0);
        expect(clock.pending()).toBe(0);
        expect(clock.warnings).not.toContain(true);
    });
});

test("switching to a meeting cancels a pending dictation silence warning", async () => {
    refs.isRecordingRef.current = true;
    refs.isMeetingRecordingRef = { current: false };
    await withSilenceClock(async clock => {
        await fire("audio-level", 0);
        expect(clock.pending()).toBe(1);
        refs.isMeetingRecordingRef.current = true;
        await fire("audio-level", 0);
        clock.advance(60_000);
        expect(clock.pending()).toBe(0);
        expect(clock.warnings).not.toContain(true);
    });
});

test("dictation still warns for a silent microphone and clears when sound returns", async () => {
    refs.isRecordingRef.current = true;
    await withSilenceClock(async clock => {
        await fire("audio-level", 0);
        clock.advance(3000);
        expect(clock.warnings.at(-1)).toBe(true);
        await fire("audio-level", .5);
        expect(clock.warnings.at(-1)).toBe(false);
    });
});
