// Bookmarks beyond add/seek/delete (meetingTools.test.tsx): the playhead is
// rounded, saved marks stay readable without a recording, failures are shown,
// and the scrubber draws a tick for each mark.
import "../dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { backend, installBackend } from "../backend";

await installBackend();
const { render, fireEvent, screen, waitFor, cleanup } = await import("@testing-library/react");
const { MeetingBookmarks } = await import("../../../src/meetings/MeetingBookmarks");
const { MeetingAudioDock } = await import("../../../src/meetings/MeetingAudioDock");

let marks: { id: string; at_ms: number; label: string }[] = [];
beforeEach(() => {
    backend.reset();
    marks = [];
    backend.handlers.set("list_meeting_bookmarks", () => [...marks]);
    backend.handlers.set("add_meeting_bookmark", ({ atMs, label }) => { marks.push({ id: `b${marks.length}`, at_ms: atMs, label }); return marks.at(-1); });
});
afterEach(() => cleanup());

test("the mark button shows the playhead and saves it rounded to a millisecond; an unlabelled mark reads Marked moment", async () => {
    render(<MeetingBookmarks meetingId={4} currentMs={125_400.6} canPlay onSeek={() => {}} />);
    const add = await waitFor(() => screen.getByTestId("bookmark-add"));
    expect(add.textContent).toBe("+ Mark 2:05");
    fireEvent.click(add);
    await waitFor(() => expect(screen.getByTestId("bookmark-seek-0")).toBeDefined());
    expect(backend.called("add_meeting_bookmark")[0].args).toEqual({ meetingId: 4, atMs: 125_401, label: "" });
    expect(screen.getByTestId("bookmark-seek-0").textContent).toBe("2:05Marked moment");
    expect(document.querySelector(".meeting-bookmarks-count")?.textContent).toBe("1");
});

test("without the recording, saved marks are listed but cannot be played or added to", async () => {
    marks = [{ id: "a", at_ms: 61_000, label: "Decision" }];
    const seeks: number[] = [];
    render(<MeetingBookmarks meetingId={4} currentMs={0} canPlay={false} onSeek={ms => seeks.push(ms)} />);
    const seek = await waitFor(() => screen.getByTestId("bookmark-seek-0") as HTMLButtonElement);
    expect(seek.disabled).toBe(true);
    expect(seek.title).toBe("Recording unavailable");
    expect((screen.getByTestId("bookmark-add") as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByTestId("bookmark-label") as HTMLInputElement).disabled).toBe(true);
});

test("a failed save is shown and keeps the typed label", async () => {
    backend.handlers.set("add_meeting_bookmark", () => { throw new Error("database is locked"); });
    render(<MeetingBookmarks meetingId={4} currentMs={1000} canPlay onSeek={() => {}} />);
    await waitFor(() => expect(screen.getByTestId("bookmark-add")).toBeDefined());
    fireEvent.change(screen.getByTestId("bookmark-label"), { target: { value: "Pricing" } });
    fireEvent.submit(screen.getByTestId("bookmark-add").closest("form")!);
    await waitFor(() => expect(screen.getByTestId("bookmark-error").textContent).toContain("database is locked"));
    expect((screen.getByTestId("bookmark-label") as HTMLInputElement).value).toBe("Pricing");
});

test("bookmarks that fail to load say so plainly, hide the add form, and Retry loads them", async () => {
    let fail = true;
    backend.handlers.set("list_meeting_bookmarks", () => { if (fail) throw new Error("no such table: meeting_bookmarks"); return [{ id: "a", at_ms: 61_000, label: "Decision" }]; });
    render(<MeetingBookmarks meetingId={4} currentMs={0} canPlay onSeek={() => {}} />);
    const error = await waitFor(() => screen.getByTestId("bookmark-error"));
    expect(error.textContent).toContain("Couldn’t load bookmarks. Your meeting and transcript are unaffected.");
    expect(error.getAttribute("title")).toContain("no such table: meeting_bookmarks");
    expect(screen.queryByTestId("bookmark-add")).toBeNull();
    expect(screen.queryByTestId("bookmark-label")).toBeNull();
    fail = false;
    fireEvent.click(screen.getByTestId("bookmark-retry"));
    await waitFor(() => expect(screen.getByTestId("bookmark-seek-0")).toBeDefined());
    expect(screen.queryByTestId("bookmark-error")).toBeNull();
    expect(screen.getByTestId("bookmark-add")).toBeDefined();
    expect(backend.called("list_meeting_bookmarks").length).toBe(2);
});

test("switching meetings loads that meeting's marks", async () => {
    const seen: number[][] = [];
    const view = render(<MeetingBookmarks meetingId={1} currentMs={0} canPlay onSeek={() => {}} onMarksChange={p => seen.push(p)} />);
    await waitFor(() => expect(seen.length).toBe(1));
    backend.handlers.set("list_meeting_bookmarks", ({ meetingId }) => meetingId === 2 ? [{ id: "z", at_ms: 5000, label: "" }] : []);
    view.rerender(<MeetingBookmarks meetingId={2} currentMs={0} canPlay onSeek={() => {}} onMarksChange={p => seen.push(p)} />);
    await waitFor(() => expect(seen.at(-1)).toEqual([5000]));
    expect(backend.called("list_meeting_bookmarks").map(c => c.args.meetingId)).toEqual([1, 2]);
});

const dock = (over: Partial<Parameters<typeof MeetingAudioDock>[0]> = {}) => <MeetingAudioDock playing={false} currentTime={0} duration={0}
    meetingDurationMs={200_000} bookmarkMarks={[]} volume={1} speed={1} onToggle={() => {}} onScrub={() => {}} onVolume={() => {}} onCycleSpeed={() => {}} {...over} />;
const ticks = () => [...document.querySelectorAll<HTMLElement>(".meeting-scrubber-mark")].map(t => t.style.left);

test("the scrubber has a tick at each bookmark, placed by the meeting's length until the file reports its own", () => {
    const view = render(dock({ bookmarkMarks: [50_000, 150_000] }));
    expect(ticks()).toEqual(["25%", "75%"]);
    view.rerender(dock({ bookmarkMarks: [50_000, 150_000], duration: 100 }));
    expect(ticks()).toEqual(["50%", "100%"]);
    view.rerender(dock({ bookmarkMarks: [] }));
    expect(ticks()).toEqual([]);
});
