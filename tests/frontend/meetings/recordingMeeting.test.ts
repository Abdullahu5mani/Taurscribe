import { expect, test } from "bun:test";
import { renderHook } from "../hookHarness";
import { useRecordingMeeting } from "../../../src/meetings/useRecordingMeeting";
import type { MeetingInfo } from "../../../src/meetings/MeetingBanner";
const call = (overrides: Partial<MeetingInfo> = {}): MeetingInfo => ({ pid: 42, platform: "meet", app_name: "Google Chrome", title: "Design review", url: "https://meet.google.com/abc-defg-hij", confidence: 100, should_record: true, is_using_mic: true, is_playing_audio: true, ...overrides });

test("ending detection preserves the recorded call and asks whether to stop", async () => {
    const original = call(); let active: MeetingInfo | null = original;
    const h = renderHook(() => useRecordingMeeting(active, true)); await h.settle();
    active = null; h.rerender(); await h.settle();
    expect(h.handle.current.meeting).toBe(original);
    expect(h.handle.current.callEnded).toBe(true);
    expect(h.handle.current.needsDecision).toBe(true);
    h.handle.current.keepRecording(); await h.settle();
    expect(h.handle.current.needsDecision).toBe(false);
    expect(h.handle.current.callEnded).toBe(true);
    expect(h.handle.current.meeting).toBe(original);
});

test("another call in the same Chrome process cannot take over the recording", async () => {
    const original = call(); let active = original;
    const h = renderHook(() => useRecordingMeeting(active, true)); await h.settle();
    active = call({ title: "Other call", url: "https://meet.google.com/xyz-abcd-efg" }); h.rerender(); await h.settle();
    expect(h.handle.current.meeting).toBe(original);
    expect(h.handle.current.needsDecision).toBe(true);
});

test("rejoining survives a browser audio-process restart and can notify on a later end", async () => {
    let active: MeetingInfo | null = call();
    const h = renderHook(() => useRecordingMeeting(active, true)); await h.settle();
    active = null; h.rerender(); await h.settle(); h.handle.current.keepRecording(); await h.settle();
    active = call({ pid: 81, url: "https://meet.google.com/meet/abc-defg-hij?authuser=0" }); h.rerender(); await h.settle();
    expect(h.handle.current.callEnded).toBe(false);
    active = null; h.rerender(); await h.settle();
    expect(h.handle.current.needsDecision).toBe(true);
});

test("stopping clears the old recording identity before a new session", async () => {
    let active: MeetingInfo | null = call(), recording = true;
    const h = renderHook(() => useRecordingMeeting(active, recording)); await h.settle();
    active = null; recording = false; h.rerender(); await h.settle();
    expect(h.handle.current.meeting).toBeNull(); expect(h.handle.current.needsDecision).toBe(false);
    active = call({ title: "Next meeting" }); recording = true; h.rerender(); await h.settle();
    expect(h.handle.current.meeting?.title).toBe("Next meeting"); expect(h.handle.current.needsDecision).toBe(false);
});

test("a recording with no detected call remains controllable without an invented end", async () => {
    const h = renderHook(() => useRecordingMeeting(null, true)); await h.settle();
    expect(h.handle.current.meeting).toBeNull(); expect(h.handle.current.needsDecision).toBe(false);
});

const wait = (ms: number) => new Promise(resolve => setTimeout(resolve, ms));

test("a call that ends stops and saves the recording by itself after the grace period", async () => {
    let active: MeetingInfo | null = call(); let stops = 0;
    const h = renderHook(() => useRecordingMeeting(active, true, { onAutoStop: () => { stops += 1; }, graceMs: 60 }));
    await h.settle();
    expect(h.handle.current.autoStopIn).toBeNull();
    active = null; h.rerender(); await h.settle();
    expect(h.handle.current.autoStopIn).toBe(1);
    await wait(30); expect(stops).toBe(0);
    await wait(80); expect(stops).toBe(1);
    await wait(100); expect(stops).toBe(1);
});

test("keep recording cancels the automatic stop", async () => {
    let active: MeetingInfo | null = call(); let stops = 0;
    const h = renderHook(() => useRecordingMeeting(active, true, { onAutoStop: () => { stops += 1; }, graceMs: 60 }));
    await h.settle();
    active = null; h.rerender(); await h.settle();
    h.handle.current.keepRecording(); await h.settle();
    expect(h.handle.current.autoStopIn).toBeNull();
    await wait(120); expect(stops).toBe(0);
});

test("the call coming back within the grace period cancels the automatic stop", async () => {
    let active: MeetingInfo | null = call(); let stops = 0;
    const h = renderHook(() => useRecordingMeeting(active, true, { onAutoStop: () => { stops += 1; }, graceMs: 60 }));
    await h.settle();
    active = null; h.rerender(); await h.settle();
    active = call({ pid: 81 }); h.rerender(); await h.settle();
    await wait(120); expect(stops).toBe(0);
    expect(h.handle.current.callEnded).toBe(false);
});

test("the call's tab hidden for a moment (seen as a generic browser call) doesn't start the stop countdown", async () => {
    const original = call(); let active: MeetingInfo = original;
    const h = renderHook(() => useRecordingMeeting(active, true)); await h.settle();
    active = call({ platform: "browser", title: "Google Chrome", url: "" }); h.rerender(); await h.settle();
    expect(h.handle.current.callEnded).toBe(false);
    expect(h.handle.current.needsDecision).toBe(false);
    // A generic call in another process is still a different call.
    active = call({ pid: 7, platform: "browser", title: "Google Chrome", url: "" }); h.rerender(); await h.settle();
    expect(h.handle.current.needsDecision).toBe(true);
});
