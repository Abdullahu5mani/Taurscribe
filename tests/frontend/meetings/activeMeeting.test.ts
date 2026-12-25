import { beforeEach, expect, jest, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";
import type { MeetingInfo } from "../../../src/meetings/MeetingHeaderPill";

let scanned: MeetingInfo[] = [];
let polled: MeetingInfo[] = [];
const listeners = new Map<string, (event: { payload: MeetingInfo }) => void>();
const core = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({ ...core, invoke: async (cmd: string) => {
  if (cmd === "scan_active_meetings") return scanned;
  if (cmd === "get_meeting_detection_status") return { active_meetings: polled };
  throw new Error(`unexpected ${cmd}`);
} }));
const events = { ...(await import("@tauri-apps/api/event")) };
mock.module("@tauri-apps/api/event", () => ({ ...events, listen: async (name: string, fn: (event: { payload: MeetingInfo }) => void) => {
  listeners.set(name, fn);
  return () => listeners.delete(name);
} }));
const { useActiveMeeting } = await import("../../../src/meetings/useActiveMeeting");

const call = (pid: number, confidence: number, extra: Partial<MeetingInfo> = {}) =>
  ({ pid, confidence, should_record: false, platform: "zoom", title: `Call ${pid}`, url: "", ...extra }) as unknown as MeetingInfo;
const emit = (name: string, payload: MeetingInfo) => listeners.get(name)!({ payload });

beforeEach(() => { scanned = []; polled = []; listeners.clear(); });

test("the first scan picks a call the detector is sure of", async () => {
  scanned = [call(1, 40), call(2, 75)];
  const { handle, settle } = renderHook(() => useActiveMeeting());
  await settle();
  expect(handle.current?.pid).toBe(2);
});

test("a weak detection is ignored, and the ended event clears the call", async () => {
  const { handle, settle } = renderHook(() => useActiveMeeting());
  await settle();
  emit("meeting-detected", call(3, 50));
  await settle();
  expect(handle.current).toBeNull();
  emit("meeting-detected", call(3, 90));
  await settle();
  expect(handle.current?.pid).toBe(3);
  emit("meeting-changed", call(3, 90, { title: "Renamed" }));
  await settle();
  expect(handle.current?.title).toBe("Renamed");
  emit("meeting-ended", call(4, 90));
  await settle();
  expect(handle.current?.pid).toBe(3);
  emit("meeting-ended", call(3, 90));
  await settle();
  expect(handle.current).toBeNull();
});

test("a call the user chose to record is not replaced by an unconfirmed one", async () => {
  const { handle, settle } = renderHook(() => useActiveMeeting());
  await settle();
  emit("meeting-detected", call(5, 90, { should_record: true }));
  emit("meeting-detected", call(6, 90));
  await settle();
  expect(handle.current?.pid).toBe(5);
});

test("the safety-net poll catches a missed end", async () => {
  jest.useFakeTimers();
  try {
    scanned = [call(7, 80)];
    const { handle, settle } = renderHook(() => useActiveMeeting());
    await settle();
    expect(handle.current?.pid).toBe(7);
    jest.advanceTimersByTime(10_000);
    await settle();
    expect(handle.current).toBeNull();
  } finally {
    jest.useRealTimers();
  }
});

test("another call in the same browser replaces the shown one, even with the same title", async () => {
  const meet = (code: string) => call(7, 90, { platform: "meet", title: "Standup", url: `https://meet.google.com/${code}` });
  const first = meet("aaa-bbbb-ccc"), second = meet("ddd-eeee-fff");
  const { handle, settle } = renderHook(() => useActiveMeeting(true));
  await settle();
  emit("meeting-detected", first);
  // A second tab changes while the first call goes on: the first stays.
  polled = [first, second];
  emit("meeting-changed", second);
  await settle(); await settle();
  expect(handle.current?.url).toBe(first.url);
  // The browser has only the second call left.
  polled = [second];
  emit("meeting-changed", second);
  await settle(); await settle();
  expect(handle.current?.url).toBe(second.url);
  emit("meeting-ended", second);
  await settle();
  expect(handle.current).toBeNull();
});
