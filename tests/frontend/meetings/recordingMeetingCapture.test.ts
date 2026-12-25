// Which call a recording belongs to, and the "Call ended — saving the
// recording in Ns" countdown when it disappears.
import { afterEach, expect, jest, test } from "bun:test";
import { renderHook } from "../hookHarness";
import { CALL_END_AUTO_STOP_MS, callIdentity, useRecordingMeeting } from "../../../src/meetings/useRecordingMeeting";
import type { MeetingInfo } from "../../../src/meetings/MeetingBanner";

const call = (overrides: Partial<MeetingInfo> = {}): MeetingInfo => ({ pid: 42, platform: "zoom", app_name: "zoom.us", title: "Standup", url: "", confidence: 95, should_record: true, is_using_mic: true, is_playing_audio: true, ...overrides });
afterEach(() => jest.useRealTimers());

test("a call is known by its link, the same room whichever Meet link it came in on", () => {
    const invite = call({ platform: "meet", app_name: "Google Chrome", url: "https://meet.google.com/abc-defg-hij?authuser=0" });
    const inCall = call({ platform: "meet", app_name: "Google Chrome", pid: 77, title: "(1) Meet - Standup", url: "https://meet.google.com/meet/ABC-DEFG-HIJ#chat" });
    expect(callIdentity(invite)).toEqual({ key: "meet:room:abc-defg-hij", byRoom: true });
    expect(callIdentity(inCall)).toEqual(callIdentity(invite));
    // Zoom on the web: the meeting page, whatever the query string says.
    const zoom = (url: string) => callIdentity(call({ app_name: "Arc", url }));
    expect(zoom("https://app.zoom.us/wc/96474901954/join?pwd=x")).toEqual(zoom("https://app.zoom.us/wc/96474901954/join/"));
    // A desktop app has no link: its process is the call, whatever the window says.
    expect(callIdentity(call())).toEqual({ key: "zoom:pid:42", byRoom: false });
    expect(callIdentity(call({ title: "Zoom Meeting" }))).toEqual(callIdentity(call()));
    expect(callIdentity(call({ pid: 43 }))).not.toEqual(callIdentity(call()));
});

test("a desktop app's call under a new process is another call, so the recorded one has ended", async () => {
    let active: MeetingInfo | null = call();
    const h = renderHook(() => useRecordingMeeting(active, true)); await h.settle();
    active = call({ title: "Renamed window" }); h.rerender(); await h.settle();
    expect(h.handle.current.callEnded).toBe(false);
    active = call({ pid: 99, title: "Next meeting" }); h.rerender(); await h.settle();
    expect(h.handle.current.callEnded).toBe(true);
    expect(h.handle.current.meeting?.pid).toBe(42);
});

test("the call-ended countdown shows whole seconds down to saving", async () => {
    jest.useFakeTimers();
    let active: MeetingInfo | null = call(); let stops = 0;
    const h = renderHook(() => useRecordingMeeting(active, true, { onAutoStop: () => { stops++; } })); await h.settle();
    active = null; h.rerender(); await h.settle();
    expect(h.handle.current.autoStopIn).toBe(Math.ceil(CALL_END_AUTO_STOP_MS / 1000));
    jest.advanceTimersByTime(CALL_END_AUTO_STOP_MS - 750); await h.settle();
    expect(h.handle.current.autoStopIn).toBe(1);
    expect(stops).toBe(0);
    jest.advanceTimersByTime(750); await h.settle();
    expect(stops).toBe(1);
});

test("after Keep recording, a different call appearing does not take over the recording", async () => {
    let active: MeetingInfo | null = call({ platform: "meet", app_name: "Google Chrome", url: "https://meet.google.com/abc-defg-hij" });
    const original = active;
    const h = renderHook(() => useRecordingMeeting(active, true)); await h.settle();
    active = null; h.rerender(); await h.settle();
    h.handle.current.keepRecording(); await h.settle();
    expect(h.handle.current).toMatchObject({ callEnded: true, needsDecision: false, autoStopIn: null });
    // A different call shows up while still recording the first: not adopted.
    active = call({ platform: "meet", app_name: "Google Chrome", url: "https://meet.google.com/xyz-abcd-efg" }); h.rerender(); await h.settle();
    expect(h.handle.current.meeting).toBe(original);
    expect(h.handle.current.needsDecision).toBe(false); // the user already chose to keep recording
});
