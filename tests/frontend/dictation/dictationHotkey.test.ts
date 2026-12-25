// The dictation hotkey while a meeting it didn't start is being recorded
// (useHotkeyListeners): dictating into a call, and the in-person case where
// the meeting can't lend its microphone.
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
}));
const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({
    ...realCore,
    invoke: async (cmd: string, args?: any) => {
        invoked.push({ cmd, args });
        const respond = responses.get(cmd);
        return respond ? respond(args) : null;
    },
}));
const { useHotkeyListeners } = await import("../../../src/dictation/useHotkeyListeners");

let events: string[];
let statuses: string[];
let refs: any;
beforeEach(() => {
    listeners.clear();
    invoked.length = 0;
    responses = new Map();
    events = [];
    statuses = [];
    refs = {
        isRecordingRef: { current: true },
        hotkeyMayStopRef: { current: () => false },
        isLoadingRef: { current: false },
        activeEngineRef: { current: "granite" },
        isFileTranscribingRef: { current: false },
        enableOverlayRef: { current: false },
        asrModelCountsRef: { current: { whisper: 0, granite: 1, cohere2: 0 } },
        handleStartRecordingRef: { current: async () => { events.push("start"); } },
        handleStopRecordingRef: { current: async () => { events.push("stop"); } },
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
const commands = () => invoked.map((c) => c.cmd);

test("during an in-person meeting the hotkey says to stop it in Meetings, and leaves it recording", async () => {
    responses.set("start_meeting_dictation", () => { throw new Error("in-person meetings use the microphone"); });
    await mount();
    await fire("hotkey-toggle-recording");
    expect(statuses).toEqual(["A meeting is being recorded. Stop it in Meetings to dictate."]);
    expect(events).toEqual(["error-sound"]);
    // A second press tries again rather than "stopping" a dictation that never began.
    await fire("hotkey-toggle-recording");
    expect(commands().filter((c) => c === "start_meeting_dictation")).toHaveLength(2);
    expect(commands()).not.toContain("stop_meeting_dictation");
    expect(events).not.toContain("stop");
});

test("hold-to-talk during an in-person meeting: the release does nothing after the refusal", async () => {
    responses.set("start_meeting_dictation", () => { throw new Error("refused"); });
    await mount();
    await fire("hotkey-start-recording");
    await fire("hotkey-stop-recording");
    expect(statuses).toEqual(["A meeting is being recorded. Stop it in Meetings to dictate."]);
    expect(commands()).not.toContain("stop_meeting_dictation");
    expect(events).not.toContain("stop");
});

test("a dictation into a call pastes its text; an empty one pastes nothing", async () => {
    responses.set("stop_meeting_dictation", () => ({ text: "Send the deck to Priya.", history_id: null }));
    responses.set("type_text", () => ({ ok: true }));
    await mount();
    await fire("hotkey-toggle-recording");
    await fire("hotkey-toggle-recording");
    expect(invoked.filter((c) => c.cmd === "type_text").map((c) => c.args)).toEqual([{ text: "Send the deck to Priya." }]);

    invoked.length = 0;
    responses.set("stop_meeting_dictation", () => ({ text: "   ", history_id: null }));
    await fire("hotkey-toggle-recording");
    await fire("hotkey-toggle-recording");
    expect(commands()).toContain("stop_meeting_dictation");
    expect(commands()).not.toContain("type_text");
    expect(events).toEqual([]);
});

test("a failed dictation into a call says why and the meeting keeps recording", async () => {
    responses.set("stop_meeting_dictation", () => { throw new Error("model unloaded"); });
    await mount();
    await fire("hotkey-toggle-recording");
    await fire("hotkey-toggle-recording");
    expect(statuses).toEqual(["Couldn't transcribe that dictation: Error: model unloaded"]);
    expect(commands()).not.toContain("type_text");
    expect(events).toEqual([]);
});
