import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";

const listeners = new Map<string, (event: any) => void>();
let voice: any;
let calls: string[];
let recordResult: (value: any) => void;
const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({
    ...realCore,
    invoke: async (cmd: string) => {
        calls.push(cmd);
        if (cmd === "get_my_voice") return voice;
        if (cmd === "record_my_voice") return new Promise((r) => { recordResult = r; });
        if (cmd === "stop_my_voice") return null;
        throw new Error(cmd);
    },
}));
const realEvent = { ...(await import("@tauri-apps/api/event")) };
mock.module("@tauri-apps/api/event", () => ({
    ...realEvent,
    listen: async (name: string, callback: (event: any) => void) => {
        listeners.set(name, callback);
        return () => { if (listeners.get(name) === callback) listeners.delete(name); };
    },
}));

const { VoiceEnrollment, meterLevel, wordsRead } = await import("../../../src/meetings/VoiceEnrollment");

const nodes = (root: any): any[] => {
    if (root == null || typeof root !== "object") return [];
    if (Array.isArray(root)) return root.flatMap(nodes);
    return [root, ...nodes(root.props?.children)];
};
const byTest = (root: any, id: string) => nodes(root).find((n) => n.props?.["data-testid"] === id);
const textOf = (root: any): string => {
    if (root == null || typeof root === "boolean") return "";
    if (typeof root !== "object") return String(root);
    if (Array.isArray(root)) return root.map(textOf).join("");
    return textOf(root.props?.children);
};

let statuses: any[];
beforeEach(() => {
    listeners.clear();
    calls = [];
    statuses = [];
    voice = { enrolled: false, speech_seconds: null, created_at: null, speaker_model_installed: true, pending: false };
});
const render = (extra: any = {}) =>
    renderHook(() => VoiceEnrollment({ idPrefix: "t", description: "Read this", onStatus: (s: any) => statuses.push(s), ...extra }));
const progress = (p: any) => listeners.get("my-voice-progress")!({ payload: { elapsed_ms: 0, total_ms: 40000, level: 0.05, ...p } });

test("the passage shows before recording starts", async () => {
    const view = render(); await view.settle();
    expect(textOf(byTest(view.handle.current, "t-voice-script"))).toContain("Thursday afternoon");
    expect(byTest(view.handle.current, "t-record-voice-btn").props.disabled).toBe(false);
    expect(byTest(view.handle.current, "t-voice-live")).toBeUndefined();
});

test("while reading it shows speech heard so far, and Done stops the recording", async () => {
    const view = render(); await view.settle();
    byTest(view.handle.current, "t-record-voice-btn").props.onClick();
    await view.settle();
    progress({ elapsed_ms: 6000, speech_ms: 5000, device: "Desk mic" });
    await view.settle();
    expect(textOf(byTest(view.handle.current, "t-voice-status"))).toBe("Listening · 5 s of speech");
    progress({ elapsed_ms: 11000, speech_ms: 9000 });
    await view.settle();
    expect(textOf(byTest(view.handle.current, "t-voice-status"))).toContain("enough to save");
    byTest(view.handle.current, "t-voice-done-btn").props.onClick();
    await view.settle();
    expect(calls).toContain("stop_my_voice");
    recordResult({ ok: true, data: { ...voice, enrolled: true, speech_seconds: 9.4 } });
    await view.settle();
    expect(byTest(view.handle.current, "t-voice-saved")).toBeDefined();
    expect(textOf(byTest(view.handle.current, "t-voice-result"))).toContain("9 s of clear speech");
    expect(byTest(view.handle.current, "t-voice-again-btn")).toBeDefined();
    expect(statuses.at(-1).enrolled).toBe(true);
});

test("silence is called out while recording", async () => {
    const view = render(); await view.settle();
    byTest(view.handle.current, "t-record-voice-btn").props.onClick();
    await view.settle();
    for (let t = 100; t <= 4000; t += 100) progress({ elapsed_ms: t, level: 0.001, speech_ms: 0 });
    await view.settle();
    expect(textOf(byTest(view.handle.current, "t-voice-status"))).toContain("can’t hear you");
});

test("too little speech shows the reason and offers another try", async () => {
    const view = render(); await view.settle();
    byTest(view.handle.current, "t-record-voice-btn").props.onClick();
    await view.settle();
    recordResult({ ok: false, error: { code: "too_little_speech", message: "Only 3 s of speech was heard" } });
    await view.settle();
    expect(textOf(byTest(view.handle.current, "t-voice-error"))).toContain("Only 3 s");
    expect(textOf(byTest(view.handle.current, "t-record-voice-btn"))).toContain("Try again");
});

test("recorded before the speaker model downloads, it waits and then saves", async () => {
    voice = { ...voice, speaker_model_installed: false };
    const view = render({ speakerModel: { progress: { pct: 40, label: "40%" } } }); await view.settle();
    byTest(view.handle.current, "t-record-voice-btn").props.onClick();
    await view.settle();
    recordResult({ ok: true, data: { ...voice, pending: true } });
    await view.settle();
    expect(textOf(byTest(view.handle.current, "t-voice-pending"))).toContain("saved as soon as the speaker model");
    listeners.get("my-voice-saved")!({ payload: { ok: true, status: { ...voice, enrolled: true, pending: false, speech_seconds: 16 } } });
    await view.settle();
    expect(byTest(view.handle.current, "t-voice-saved")).toBeDefined();
});

test("the meter and highlight scale sensibly", () => {
    expect(meterLevel(0)).toBe(0);
    expect(meterLevel(0.3)).toBe(1);
    expect(meterLevel(0.05)).toBeGreaterThan(meterLevel(0.01));
    expect(wordsRead(0)).toBe(0);
    expect(wordsRead(1000)).toBe(3);
    expect(wordsRead(1e6)).toBeGreaterThan(50);
});
