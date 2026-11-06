import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "./hookHarness";

let status: any;
let calls: { cmd: string; args: any }[] = [];
const handlers: Record<string, (e: any) => void> = {};
const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({ ...realCore, invoke: async (cmd: string, args: any) => {
    calls.push({ cmd, args });
    if (cmd === "get_meeting_live_transcript") return status;
    if (cmd === "set_meeting_live_paused") {
        status = { ...status, paused: args.paused, catch_up_done_ms: args.paused ? null : 0, catch_up_total_ms: args.paused ? null : 300_000 };
        return status;
    }
    throw new Error(cmd);
} }));
const realEvent = { ...(await import("@tauri-apps/api/event")) };
mock.module("@tauri-apps/api/event", () => ({ ...realEvent, listen: async (name: string, cb: (e: any) => void) => { handlers[name] = cb; return () => {}; } }));
const { LiveMeetingTranscript } = await import("../../src/components/LiveMeetingTranscript");
const nodes = (x: any): any[] => !x || typeof x !== "object" ? [] : Array.isArray(x) ? x.flatMap(nodes) : [x, ...nodes(x.props?.children)];
const by = (v: any, id: string) => nodes(v.handle.current).find(n => n.props?.["data-testid"] === id);
const text = (n: any): string => typeof n === "string" || typeof n === "number" ? String(n) : !n || typeof n !== "object" ? "" : Array.isArray(n) ? n.map(text).join("") : text(n.props?.children);
const base = { active: true, paused: true, position_ms: 300_000, catch_up_done_ms: null, catch_up_total_ms: null, pieces: [] };
beforeEach(() => { status = base; calls = []; });

test("nothing shows when no call is recording", async () => {
    status = { ...base, active: false };
    const v = renderHook(() => LiveMeetingTranscript()); await v.settle();
    expect(v.handle.current).toBeNull();
    v.unmount();
});

test("a paused call offers Transcribe now, which catches up and then follows the call", async () => {
    const v = renderHook(() => LiveMeetingTranscript()); await v.settle();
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
