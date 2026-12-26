// The call banner as the user sees it: the discard window's countdown, the
// Discord/Slack "kept once someone else talks" line, and how long a dismissal
// lasts once the call disappears.
import "../dom";
import { afterEach, beforeEach, expect, jest, test } from "bun:test";
import { backend, installBackend } from "../backend";

await installBackend();
const { render, fireEvent, screen, cleanup, act } = await import("@testing-library/react");
const { MeetingBanner, CALL_RESTART_GRACE_MS } = await import("../../../src/meetings/MeetingBanner");
const { WAITING_TEXT } = await import("../../../src/meetings/useMeetingWaiting");
const { EXIT_MS } = await import("../../../src/shared/usePresence");
const { MEETING_KEYS } = await import("../../../src/settings/types");
type MeetingInfo = import("../../../src/meetings/MeetingBanner").MeetingInfo;

const zoomApp: MeetingInfo = { pid: 70, app_name: "zoom.us", title: "Weekly sync", url: "", platform: "zoom", confidence: 95, should_record: true, is_using_mic: true, is_playing_audio: true };
const meetTab: MeetingInfo = { pid: 500, app_name: "Google Chrome", title: "Meet - Planning", url: "https://meet.google.com/abc-defg-hij", platform: "meet", confidence: 95, should_record: true, is_using_mic: true, is_playing_audio: true };
const discord: MeetingInfo = { pid: 90, app_name: "Discord", title: "", url: "", platform: "discord", confidence: 90, should_record: true, is_using_mic: true, is_playing_audio: true };

let autoRecord = true;
let starts: number[] = [];
beforeEach(() => {
    backend.reset();
    autoRecord = true;
    starts = [];
    backend.settings[MEETING_KEYS.autoRecordDelay] = 3;
    backend.handlers.set("get_auto_record_meetings", () => autoRecord);
    backend.handlers.set("get_meeting_waiting", () => false);
    jest.useFakeTimers();
});
afterEach(() => { cleanup(); jest.useRealTimers(); });

/** Lets the settings reads and event subscriptions resolve. */
const flush = () => act(async () => { for (let i = 0; i < 20; i++) await Promise.resolve(); });
const advance = (ms: number) => act(async () => { jest.advanceTimersByTime(ms); for (let i = 0; i < 20; i++) await Promise.resolve(); });
const banner = () => document.getElementById("meeting-banner");
const subline = () => banner()?.querySelector(".meeting-banner-sub")?.textContent ?? "";

function mount(props: { meeting: MeetingInfo | null; isRecording?: boolean; isDictating?: boolean; isProcessing?: boolean; suppressBanner?: boolean; start?: Promise<void>; onDiscard?: () => void }) {
    let current = { isRecording: false, isDictating: false, isProcessing: false, suppressBanner: false, ...props };
    const el = () => (
        <MeetingBanner meeting={current.meeting} isRecording={current.isRecording} isDictating={current.isDictating} isProcessing={current.isProcessing} suppressBanner={current.suppressBanner}
            onStartDualRecording={() => { starts.push(backend.calls.length); return props.start; }} onDiscardRecording={props.onDiscard} />
    );
    const view = render(el());
    return {
        update: async (next: Partial<typeof current>) => { current = { ...current, ...next }; view.rerender(el()); await flush(); },
    };
}

test("the discard window counts down on the banner, then the banner slides away", async () => {
    const view = mount({ meeting: zoomApp });
    await flush();
    expect(starts).toHaveLength(1);
    expect(subline()).toBe("Starting to record this call…");
    await view.update({ isRecording: true });
    expect(subline()).toBe("Recording this call • press ✕ within 3s to discard it");
    expect(screen.queryByTestId("meeting-banner-record-btn")).toBeNull();
    expect(screen.getByTestId("meeting-banner-dismiss-btn").getAttribute("aria-label")).toBe("Discard the call recording");
    await advance(1000);
    expect(subline()).toBe("Recording this call • press ✕ within 2s to discard it");
    await advance(2000);
    // The window closed: the banner leaves with an exit animation, then is gone.
    expect(banner()?.className).toContain("is-leaving");
    await advance(EXIT_MS);
    expect(banner()).toBeNull();
});

test("a call that starts during a dictation is recorded once the dictation ends", async () => {
    const view = mount({ meeting: null, isRecording: true, isDictating: true });
    await flush();
    await view.update({ meeting: meetTab });
    await advance(5000);
    expect(starts).toHaveLength(0); // one recording at a time
    await view.update({ isRecording: false, isDictating: false });
    await advance(1000);
    expect(starts).toHaveLength(1);
    // That recording stopped by hand: a dictation afterwards doesn't bring it back.
    await view.update({ isRecording: true });
    await advance(5000);
    await view.update({ isRecording: false });
    await view.update({ isRecording: true, isDictating: true });
    await view.update({ isRecording: false, isDictating: false });
    await advance(5000);
    expect(starts).toHaveLength(1);
});

const nextRoom: MeetingInfo = { ...meetTab, title: "Meet - Retro", url: "https://meet.google.com/xyz-abcd-efg" };

test("joining the next call before the last one's recording stopped still records it", async () => {
    const view = mount({ meeting: meetTab });
    await flush();
    expect(starts).toHaveLength(1);
    await view.update({ isRecording: true });
    await advance(5000);
    // The next call takes over; the recording ends by itself 2 s later.
    await view.update({ meeting: nextRoom });
    await advance(2000);
    expect(starts).toHaveLength(1);
    await view.update({ isRecording: false });
    await advance(1000);
    expect(starts).toHaveLength(2);
    // Once only: stopping that one by hand doesn't start it again.
    await view.update({ isRecording: true });
    await view.update({ isRecording: false });
    await advance(5000);
    expect(starts).toHaveLength(2);
});

test("a recording kept going into the next call covers it: stopping doesn't start another", async () => {
    const view = mount({ meeting: meetTab });
    await flush();
    await view.update({ isRecording: true });
    await advance(5000);
    await view.update({ meeting: nextRoom });
    await advance(60_000); // "Keep recording"
    await view.update({ isRecording: false });
    await advance(5000);
    expect(starts).toHaveLength(1);
});

test("a banner hidden by settings or the meetings view still shows while a recording can be discarded", async () => {
    const view = mount({ meeting: zoomApp, suppressBanner: true });
    await flush();
    await view.update({ isRecording: true });
    expect(subline()).toContain("press ✕ within 3s");
    await advance(3000);
    await advance(EXIT_MS);
    expect(banner()).toBeNull();
    // Without auto-record there's nothing to discard, so it stays hidden.
    cleanup();
    autoRecord = false;
    mount({ meeting: meetTab, suppressBanner: true });
    await flush();
    await advance(5000);
    expect(banner()).toBeNull();
    expect(starts).toHaveLength(1);
});

test("a Discord call asks the recording to wait for others first, and says so while nobody has talked", async () => {
    const view = mount({ meeting: discord });
    await flush();
    expect(starts).toHaveLength(1);
    const request = backend.calls.findIndex((c) => c.cmd === "request_meeting_wait_for_others");
    expect(request).toBeGreaterThanOrEqual(0);
    expect(starts[0]).toBeGreaterThan(request); // asked before the recording started
    backend.handlers.set("get_meeting_waiting", () => true);
    await view.update({ isRecording: true });
    expect(subline()).toBe(WAITING_TEXT);
    expect(screen.getByText("Discord Call")).toBeTruthy(); // no window title, so the title names the platform
    expect(screen.queryByText("Discord")).toBeNull();
    // Someone talks: the backend says so and the usual discard line returns.
    await act(async () => { backend.emit("meeting-waiting", false); });
    expect(subline()).toMatch(/press ✕ within \ds to discard it/);
});

test("other platforms start recording without waiting for others", async () => {
    mount({ meeting: zoomApp });
    await flush();
    expect(starts).toHaveLength(1);
    expect(backend.called("request_meeting_wait_for_others")).toHaveLength(0);
});

test("while the previous recording finishes, the banner says so and nothing starts", async () => {
    const view = mount({ meeting: zoomApp, isProcessing: true });
    await flush();
    await advance(5000);
    expect(subline()).toBe("Finishing the previous recording…");
    expect((screen.getByTestId("meeting-banner-record-btn") as HTMLButtonElement).disabled).toBe(true);
    expect(starts).toHaveLength(0);
    await view.update({ isProcessing: false });
    expect(starts).toHaveLength(1);
});

test("a dismissed browser call stays dismissed for 30 s after it disappears, then a return is a new visit", async () => {
    autoRecord = false;
    const view = mount({ meeting: meetTab });
    await flush();
    fireEvent.click(screen.getByTestId("meeting-banner-dismiss-btn"));
    await advance(EXIT_MS);
    expect(banner()).toBeNull();
    // The tab's audio restarts: the call vanishes, then the same room is back.
    await view.update({ meeting: null });
    await advance(CALL_RESTART_GRACE_MS - 1000);
    await view.update({ meeting: { ...meetTab, pid: 501, url: "https://meet.google.com/meet/abc-defg-hij?authuser=0" } });
    expect(banner()).toBeNull();
    // Gone for longer than the grace period: coming back offers it again.
    await view.update({ meeting: null });
    await advance(CALL_RESTART_GRACE_MS + 10);
    await view.update({ meeting: meetTab });
    expect(banner()).not.toBeNull();
    expect(subline()).toBe("Call detected");
});

test("a desktop app's call is known by its process, so a dismissal ends with that call", async () => {
    autoRecord = false;
    const view = mount({ meeting: zoomApp });
    await flush();
    fireEvent.click(screen.getByTestId("meeting-banner-dismiss-btn"));
    await advance(EXIT_MS);
    // A title change is the same call: still dismissed.
    await view.update({ meeting: { ...zoomApp, title: "Zoom Meeting - Renamed" } });
    expect(banner()).toBeNull();
    // The call ends and the next call starts at once: shown again.
    await view.update({ meeting: null });
    await view.update({ meeting: zoomApp });
    expect(banner()).not.toBeNull();
});

const chatTab: MeetingInfo = { pid: 600, app_name: "Google Chrome", title: "ChatGPT - Microphone recording", url: "https://chatgpt.com/c/123", platform: "browser", confidence: 95, should_record: true, is_using_mic: true, is_playing_audio: false };

test("an unrecognised website's call can be ignored from the banner, which also discards its auto-recording", async () => {
    backend.handlers.set("set_ignored_meeting_sites", ({ sites }: { sites: string[] }) => sites);
    let discards = 0;
    const el = (isRecording: boolean) => (
        <MeetingBanner meeting={chatTab} isRecording={isRecording} onStartDualRecording={() => { starts.push(1); }} onDiscardRecording={() => { discards++; }} />
    );
    const view = render(el(false));
    await flush();
    view.rerender(el(true));
    await flush();
    const ignore = screen.getByTestId("meeting-banner-ignore-site-btn");
    expect(ignore.textContent).toBe("Ignore chatgpt.com");
    fireEvent.click(ignore);
    await flush();
    expect(discards).toBe(1);
    expect(backend.called("set_ignored_meeting_sites").at(-1)?.args).toEqual({ sites: ["chatgpt.com"] });
    expect(backend.settings[MEETING_KEYS.ignoredSites]).toEqual(["chatgpt.com"]);
});

test("a recognised call service such as Meet is never offered to be ignored", async () => {
    mount({ meeting: meetTab });
    await flush();
    expect(screen.queryByTestId("meeting-banner-ignore-site-btn")).toBeNull();
    cleanup();
    mount({ meeting: zoomApp });
    await flush();
    expect(screen.queryByTestId("meeting-banner-ignore-site-btn")).toBeNull();
});

/** A start the test finishes by hand, as the app's does once the engine answers. */
const slowStart = () => {
    let finish!: () => void;
    const promise = new Promise<void>(resolve => { finish = resolve; });
    return { promise, finish: () => act(async () => { finish(); for (let i = 0; i < 20; i++) await Promise.resolve(); }) };
};
const dismiss = () => act(async () => { fireEvent.click(screen.getByTestId("meeting-banner-dismiss-btn")); });

test("a start that failed offers to record again, and ✕ then discards nothing later", async () => {
    let discards = 0;
    const view = mount({ meeting: zoomApp, start: Promise.resolve(), onDiscard: () => { discards++; } });
    await flush();
    expect(starts).toHaveLength(1);
    expect(subline()).not.toContain("Starting to record");
    expect(screen.getByTestId("meeting-banner-record-btn")).toBeDefined();
    await dismiss();
    // Recording by hand (or dictating) later in the same call.
    await view.update({ isRecording: true });
    expect(discards).toBe(0);
});

test("✕ during a start that then fails discards nothing later", async () => {
    let discards = 0;
    const start = slowStart();
    const view = mount({ meeting: zoomApp, start: start.promise, onDiscard: () => { discards++; } });
    await flush();
    expect(subline()).toBe("Starting to record this call…");
    await dismiss();
    await start.finish();
    await view.update({ isRecording: true });
    expect(discards).toBe(0);
});

test("✕ during a start that then records discards that recording once", async () => {
    let discards = 0;
    const start = slowStart();
    const view = mount({ meeting: zoomApp, start: start.promise, onDiscard: () => { discards++; } });
    await flush();
    await dismiss();
    await view.update({ isRecording: true });
    await start.finish();
    expect(discards).toBe(1);
});

test("a start that records keeps its discard window", async () => {
    let discards = 0;
    const start = slowStart();
    const view = mount({ meeting: zoomApp, start: start.promise, onDiscard: () => { discards++; } });
    await flush();
    await view.update({ isRecording: true });
    await start.finish();
    expect(subline()).toBe("Recording this call • press ✕ within 3s to discard it");
    await dismiss();
    expect(discards).toBe(1);
});
