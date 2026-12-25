import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";

let status: any;
let calls: { cmd: string; args: any }[] = [];
let failPause = false;
const handlers: Record<string, (e: any) => void> = {};
const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({ ...realCore, invoke: async (cmd: string, args: any) => {
    calls.push({ cmd, args });
    if (cmd === "copy_text_to_clipboard") return navigator.clipboard.writeText(args.text);
    if (cmd === "get_meeting_live_transcript") return status;
    if (cmd === "set_meeting_live_paused") {
        if (failPause) throw new Error("engine busy");
        status = { ...status, paused: args.paused, catch_up_done_ms: args.paused ? null : 0, catch_up_total_ms: args.paused ? null : 300_000 };
        return status;
    }
    throw new Error(cmd);
} }));
const realEvent = { ...(await import("@tauri-apps/api/event")) };
mock.module("@tauri-apps/api/event", () => ({ ...realEvent, listen: async (name: string, cb: (e: any) => void) => { handlers[name] = cb; return () => {}; } }));
const { LiveMeetingTranscript } = await import("../../../src/meetings/LiveMeetingTranscript");
const nodes = (x: any): any[] => !x || typeof x !== "object" ? [] : Array.isArray(x) ? x.flatMap(nodes) : [x, ...nodes(x.props?.children)];
const by = (v: any, id: string) => nodes(v.handle.current).find(n => n.props?.["data-testid"] === id);
const text = (n: any): string => typeof n === "string" || typeof n === "number" ? String(n) : !n || typeof n !== "object" ? "" : Array.isArray(n) ? n.map(text).join("") : text(n.props?.children);
const base = { active: true, paused: true, position_ms: 300_000, catch_up_done_ms: null, catch_up_total_ms: null, pieces: [] };
beforeEach(() => { status = base; calls = []; failPause = false; });

test("nothing shows when no call is recording", async () => {
    status = { ...base, active: false };
    const v = renderHook(() => LiveMeetingTranscript()); await v.settle();
    expect(v.handle.current).toBeNull();
    v.unmount();
});

test("a paused call offers Transcribe now, which catches up and then follows the call", async () => {
    const v = renderHook(() => LiveMeetingTranscript({ variant: "pane" })); await v.settle();
    expect(text(by(v, "live-transcript-state"))).toBe("Paused");
    expect(text(by(v, "live-transcript-pause"))).toContain("Transcribe now");
    by(v, "live-transcript-pause").props.onClick(); await v.settle();
    expect(calls.at(-1)).toEqual({ cmd: "set_meeting_live_paused", args: { paused: false } });
    expect(text(by(v, "live-transcript-state"))).toBe("Catching up · 0:00 of 5:00");
    // Pieces arrive in any order (catch-up and live side by side) and show in time order.
    handlers["meeting-live-piece"]({ payload: { start_ms: 290_000, end_ms: 294_000, text: "Live now", catch_up: false } });
    handlers["meeting-live-piece"]({ payload: { start_ms: 12_000, end_ms: 15_000, text: "From the start", catch_up: true } });
    await v.settle();
    expect(text(by(v, "live-transcript-list"))).toBe("0:12From the start4:50Live now");
    handlers["meeting-live-status"]({ payload: { ...status, catch_up_done_ms: null, catch_up_total_ms: null, pieces: [] } });
    await v.settle();
    expect(text(by(v, "live-transcript-state"))).toBe("Live");
    // The lines stay: status updates don't carry them.
    expect(text(by(v, "live-transcript-list"))).toBe("0:12From the start4:50Live now");
    expect(text(by(v, "live-transcript-pause"))).toContain("Pause");
    v.unmount();
});

test("the bar above the meeting list stays one line until opened", async () => {
    status = { ...base, paused: false, pieces: [{ start_ms: 1_000, end_ms: 2_000, text: "Hello", catch_up: false }, { start_ms: 5_000, end_ms: 6_000, text: "Latest line", catch_up: false }] };
    const v = renderHook(() => LiveMeetingTranscript({ variant: "bar" })); await v.settle();
    expect(by(v, "live-transcript-list")).toBeUndefined();
    expect(text(by(v, "live-transcript-bar"))).toContain("Latest line");
    by(v, "live-transcript-toggle").props.onClick(); await v.settle();
    expect(text(by(v, "live-transcript-list"))).toBe("0:01Hello0:05Latest line");
    v.unmount();
});

test("with a meeting open, the bar's View live transcript button goes back to the full transcript", async () => {
    let opened = 0;
    const v = renderHook(() => LiveMeetingTranscript({ variant: "bar", onOpen: () => { opened++; } })); await v.settle();
    by(v, "live-transcript-toggle").props.onClick(); await v.settle();
    expect(opened).toBe(1);
    expect(by(v, "live-transcript-list")).toBeUndefined();
    v.unmount();
});

test("Copy puts the latest lines on the clipboard as plain text with times", async () => {
    const { liveTranscriptText } = await import("../../../src/meetings/LiveMeetingTranscript");
    let clip = "";
    const realClipboard = (globalThis.navigator as any)?.clipboard;
    Object.defineProperty(globalThis.navigator, "clipboard", { configurable: true, value: { writeText: async (t: string) => { clip = t; } } });
    status = { ...base, paused: false, position_ms: 65_000, pieces: [{ start_ms: 1_000, end_ms: 2_000, text: "Hello", catch_up: false }] };
    const v = renderHook(() => LiveMeetingTranscript({ variant: "pane" })); await v.settle();
    handlers["meeting-live-piece"]({ payload: { start_ms: 61_000, end_ms: 63_000, text: " Ship it Friday ", catch_up: false } });
    await v.settle();
    await by(v, "live-transcript-copy").props.onClick(); await v.settle();
    expect(clip).toBe("Meeting transcript so far (1:05 recorded; speakers aren't identified yet):\n\n[0:01] Hello\n[1:01] Ship it Friday");
    expect(text(by(v, "live-transcript-copy"))).toContain("Copied");
    expect(liveTranscriptText({ ...status, catch_up_total_ms: 1 })).toContain("still catching up");
    v.unmount();
    Object.defineProperty(globalThis.navigator, "clipboard", { configurable: true, value: realClipboard });
});

test("no Copy button before there's anything to copy", async () => {
    const v = renderHook(() => LiveMeetingTranscript({ variant: "pane" })); await v.settle();
    expect(by(v, "live-transcript-copy")).toBeUndefined();
    v.unmount();
});

test("a failed pause stays paused and says why", async () => {
    failPause = true;
    const v = renderHook(() => LiveMeetingTranscript({ variant: "pane" })); await v.settle();
    by(v, "live-transcript-pause").props.onClick(); await v.settle();
    expect(calls.filter(call => call.cmd === "set_meeting_live_paused").map(call => call.args)).toEqual([{ paused: false }]);
    expect(text(by(v, "live-transcript-state"))).toBe("Paused");
    expect(text(v.handle.current)).toContain("engine busy");
    expect(by(v, "live-transcript-pause").props.disabled).toBe(false);
    v.unmount();
});

test("a repeated line is kept once, and an earlier position replaces the lines", async () => {
    const v = renderHook(() => LiveMeetingTranscript({ variant: "pane" })); await v.settle();
    const piece = { start_ms: 12_000, end_ms: 15_000, text: "From the start", catch_up: true };
    handlers["meeting-live-piece"]({ payload: piece });
    handlers["meeting-live-piece"]({ payload: { ...piece, end_ms: 16_000 } });
    await v.settle();
    expect(text(by(v, "live-transcript-list"))).toBe("0:12From the start");
    handlers["meeting-live-status"]({ payload: { ...status, position_ms: 1_000, pieces: [] } });
    await v.settle();
    expect(by(v, "live-transcript-list")).toBeUndefined();
    expect(text(v.handle.current)).toContain("Not transcribing yet");
    v.unmount();
});
