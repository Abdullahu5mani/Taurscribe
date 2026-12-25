import "../dom";
import { afterEach, beforeEach, expect, jest, test } from "bun:test";
import { backend, installBackend } from "../backend";

await installBackend();
const { render, fireEvent, screen, waitFor, cleanup, act } = await import("@testing-library/react");
const { LibrarySearch } = await import("../../../src/shared/LibrarySearch");
const { MeetingHeaderPill } = await import("../../../src/meetings/MeetingHeaderPill");
const { SessionNoticeCard } = await import("../../../src/shared/SessionNoticeCard");

beforeEach(() => backend.reset());
afterEach(() => { cleanup(); jest.useRealTimers(); });

const hit = (id: number, kind: string, text: string) => ({ id, kind, title: `Item ${id}`, created_at: "2026-11-01T10:00:00+00:00", text, start_ms: 4000, speaker: null });

test("library search waits for typing to pause, then searches once with the latest text", async () => {
    jest.useFakeTimers();
    backend.handlers.set("search_library", ({ query }) => [hit(1, "dictation", `about ${query.text}`)]);
    render(<LibrarySearch onClose={() => {}} onOpenMeeting={() => {}} onOpenTranscript={() => {}} />);
    const box = document.getElementById("library-query") as HTMLInputElement;
    fireEvent.change(box, { target: { value: "bud" } });
    act(() => { jest.advanceTimersByTime(100); });
    fireEvent.change(box, { target: { value: "budget" } });
    await act(async () => { jest.advanceTimersByTime(200); });
    const searches = backend.called("search_library").map((c) => c.args.query.text);
    expect(searches).toEqual(["budget"]);
});

test("a slow earlier search cannot replace the results of a newer one", async () => {
    let releaseOld!: (v: unknown) => void;
    backend.handlers.set("search_library", ({ query }) =>
        query.text === "old" ? new Promise((resolve) => { releaseOld = resolve; }) : [hit(2, "dictation", "new result")]);
    render(<LibrarySearch onClose={() => {}} onOpenMeeting={() => {}} onOpenTranscript={() => {}} />);
    const box = document.getElementById("library-query") as HTMLInputElement;
    fireEvent.change(box, { target: { value: "old" } });
    await waitFor(() => expect(backend.called("search_library").some((c) => c.args.query.text === "old")).toBe(true));
    fireEvent.change(box, { target: { value: "new" } });
    await waitFor(() => expect(document.body.textContent).toContain("Item 2"));
    releaseOld([hit(9, "dictation", "stale result")]);
    await new Promise((r) => setTimeout(r, 20));
    expect(document.body.textContent).not.toContain("Item 9");
});

test("opening a meeting hit seeks to its passage; a dictation opens its transcript", async () => {
    backend.handlers.set("search_library", () => [hit(5, "meeting", "the budget"), hit(6, "dictation", "budget note")]);
    const meetings: any[] = []; const transcripts: number[] = [];
    render(<LibrarySearch onClose={() => {}} onOpenMeeting={(h) => meetings.push(h)} onOpenTranscript={(id) => transcripts.push(id)} />);
    await waitFor(() => expect(document.getElementById("library-hit-1")).not.toBeNull());
    fireEvent.click(document.getElementById("library-hit-0")!);
    fireEvent.click(document.getElementById("library-hit-1")!);
    expect(meetings.map((m) => [m.id, m.startMs])).toEqual([[5, 4000]]);
    expect(transcripts).toEqual([6]);
});

const call = { pid: 7, app_name: "zoom.us", title: "Standup", url: "", platform: "zoom", confidence: 95, should_record: true, is_using_mic: true, is_playing_audio: true };

test("the meeting pill starts a call recording when clicked, and does nothing while recording", () => {
    let starts = 0;
    const { rerender } = render(<MeetingHeaderPill meeting={call} isRecording={false} isDualChannelRecording={false} onStartDualRecording={() => starts++} />);
    fireEvent.click(screen.getByTestId("meeting-header-pill-btn"));
    rerender(<MeetingHeaderPill meeting={call} isRecording isDualChannelRecording onStartDualRecording={() => starts++} />);
    fireEvent.click(screen.getByTestId("meeting-header-pill-btn"));
    expect(starts).toBe(1);
    expect(screen.getByTestId("meeting-header-pill-btn").getAttribute("aria-label")).toContain("Recording");
});

test("no meeting, no pill", () => {
    render(<MeetingHeaderPill meeting={null} isRecording={false} isDualChannelRecording={false} onStartDualRecording={() => {}} />);
    expect(screen.queryByTestId("meeting-header-pill-btn")).toBeNull();
});

test("a session notice shows its text and runs its actions", () => {
    let retried = 0;
    render(<SessionNoticeCard notice={{ level: "warning", code: "unknown", title: "Mic busy", message: "Another app is using it.", actions: [{ id: "retry", label: "Try again", onClick: () => retried++ }] } as any} />);
    expect(screen.getByTestId("session-notice-card-warning").textContent).toContain("Mic busy");
    fireEvent.click(screen.getByTestId("session-notice-action-retry"));
    expect(retried).toBe(1);
});
