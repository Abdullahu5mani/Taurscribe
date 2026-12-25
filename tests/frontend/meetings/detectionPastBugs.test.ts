import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";
import type { MeetingInfo } from "../../../src/meetings/MeetingBanner";

let scanned: MeetingInfo[] = [];
const listeners = new Map<string, (event: { payload: MeetingInfo }) => void>();
const core = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({ ...core, invoke: async (cmd: string) => {
  if (cmd === "scan_active_meetings") return scanned;
  if (cmd === "get_meeting_detection_status") return { active_meetings: scanned };
  throw new Error(`unexpected ${cmd}`);
} }));
const events = { ...(await import("@tauri-apps/api/event")) };
mock.module("@tauri-apps/api/event", () => ({ ...events, listen: async (name: string, fn: (event: { payload: MeetingInfo }) => void) => {
  listeners.set(name, fn);
  return () => listeners.delete(name);
} }));
const { useActiveMeeting } = await import("../../../src/meetings/useActiveMeeting");
const { useRecordingMeeting } = await import("../../../src/meetings/useRecordingMeeting");

const emit = (name: string, payload: MeetingInfo) => listeners.get(name)!({ payload });
const call = (o: Partial<MeetingInfo>): MeetingInfo => ({
  pid: 1, app_name: "App", title: "Call", url: "", platform: "zoom", confidence: 90,
  should_record: true, is_using_mic: true, is_playing_audio: true, ...o,
});

beforeEach(() => { scanned = []; listeners.clear(); });

// The recording of call A, as App.tsx wires it (useActiveMeeting → useRecordingMeeting).
function recordingOf(a: MeetingInfo) {
  scanned = [a];
  return renderHook(() => {
    const active = useActiveMeeting(true);
    return { active, rec: useRecordingMeeting(active, true) };
  });
}

test("another call being detected does not stop the recording of a call that is still live", async () => {
  const signal = call({ pid: 1, app_name: "Signal", platform: "Signal", confidence: 70, should_record: false });
  const h = recordingOf(signal);
  await h.settle();
  expect(h.handle.current.active?.pid).toBe(1);
  // ChatGPT dictation in Chrome: a live generic browser call. Signal is still live.
  emit("meeting-detected", call({ pid: 2, app_name: "Google Chrome", platform: "browser", url: "https://chatgpt.com/", should_record: false }));
  await h.settle();
  expect(h.handle.current.rec.needsDecision).toBe(false);
});

test("a second call ending does not clear the recorded call that is still live", async () => {
  const zoom = call({ pid: 1, app_name: "zoom.us", platform: "zoom" });
  const h = recordingOf(zoom);
  await h.settle();
  const meet = call({ pid: 2, app_name: "Google Chrome", platform: "meet", url: "https://meet.google.com/abc-defg-hij" });
  emit("meeting-detected", meet);
  await h.settle();
  emit("meeting-ended", meet);
  await h.settle();
  expect(h.handle.current.active?.pid).toBe(1);
  expect(h.handle.current.rec.callEnded).toBe(false);
});

test("a call detected during a recording shows once the recording stops", async () => {
  const zoom = call({ pid: 1, app_name: "zoom.us", platform: "zoom" });
  scanned = [zoom];
  let recording = true;
  const h = renderHook(() => useActiveMeeting(recording));
  await h.settle();
  const meet = call({ pid: 2, app_name: "Google Chrome", platform: "meet", url: "https://meet.google.com/abc-defg-hij" });
  emit("meeting-detected", meet);
  await h.settle();
  expect(h.handle.current?.pid).toBe(1);
  // Zoom ended meanwhile; the detector now lists only the Meet call.
  scanned = [meet];
  recording = false;
  h.rerender();
  await h.settle();
  expect(h.handle.current?.pid).toBe(2);
});
