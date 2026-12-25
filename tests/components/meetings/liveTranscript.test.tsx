// The live transcript in a real DOM: where the list stays scrolled as lines
// arrive, and which lines it keeps.
import "../dom";
import { afterAll, afterEach, beforeAll, beforeEach, expect, test } from "bun:test";
import { backend, installBackend } from "../backend";

await installBackend();
const { render, fireEvent, screen, waitFor, cleanup, act } = await import("@testing-library/react");
const { LiveMeetingTranscript } = await import("../../../src/meetings/LiveMeetingTranscript");

// happy-dom has no layout: give each line 20 px and the list a 100 px window.
const LINE = 20, WINDOW = 100;
const proto = HTMLElement.prototype as any;
const saved = ["offsetTop", "offsetHeight", "scrollHeight", "clientHeight", "scrollTop"].map((k) => [k, Object.getOwnPropertyDescriptor(proto, k)] as const);
const scrollTops = new WeakMap<HTMLElement, number>();
beforeAll(() => {
    const isLine = (el: HTMLElement) => el.tagName === "LI" && el.parentElement?.tagName === "OL";
    Object.defineProperty(proto, "offsetTop", { configurable: true, get(this: HTMLElement) { return isLine(this) ? Array.from(this.parentElement!.children).indexOf(this) * LINE : 0; } });
    Object.defineProperty(proto, "offsetHeight", { configurable: true, get(this: HTMLElement) { return isLine(this) ? LINE : 0; } });
    Object.defineProperty(proto, "scrollHeight", { configurable: true, get(this: HTMLElement) { return this.tagName === "OL" ? this.children.length * LINE : 0; } });
    Object.defineProperty(proto, "clientHeight", { configurable: true, get(this: HTMLElement) { return this.tagName === "OL" ? WINDOW : 0; } });
    Object.defineProperty(proto, "scrollTop", { configurable: true,
        get(this: HTMLElement) { return scrollTops.get(this) ?? 0; },
        set(this: HTMLElement, v: number) { scrollTops.set(this, Math.max(0, Math.min(v, this.scrollHeight - this.clientHeight))); } });
});
afterAll(() => { for (const [k, d] of saved) { if (d) Object.defineProperty(proto, k, d); else delete proto[k]; } });

const piece = (sec: number, text: string, catch_up = false) => ({ start_ms: sec * 1000, end_ms: sec * 1000 + 900, text, catch_up });
const tenLines = Array.from({ length: 10 }, (_, i) => piece(100 + i * 10, `Line ${i}`));
let status: any;
beforeEach(() => {
    backend.reset();
    status = { active: true, paused: false, position_ms: 200_000, catch_up_done_ms: null, catch_up_total_ms: null, pieces: tenLines };
    backend.handlers.set("get_meeting_live_transcript", () => status);
});
afterEach(() => cleanup());

const list = () => screen.getByTestId("live-transcript-list") as HTMLOListElement;
const lines = () => Array.from(list().querySelectorAll("li span")).map((s) => s.textContent);
const addPiece = (p: ReturnType<typeof piece>) => act(async () => { backend.emit("meeting-live-piece", p); });

test("while at the newest line, the list follows each new one", async () => {
    render(<LiveMeetingTranscript variant="pane" />);
    await waitFor(() => expect(lines()).toHaveLength(10));
    expect(list().scrollTop).toBe(10 * LINE - WINDOW);
    await addPiece(piece(210, "Line 10"));
    expect(list().scrollTop).toBe(11 * LINE - WINDOW);
});

test("reading earlier lines, a catch-up line inserted above keeps the line being read in place", async () => {
    render(<LiveMeetingTranscript variant="pane" />);
    await waitFor(() => expect(lines()).toHaveLength(10));
    // Scroll up so "Line 3" is at the top of the window.
    list().scrollTop = 3 * LINE;
    fireEvent.scroll(list());
    await addPiece(piece(5, "Said before you resumed", true));
    expect(lines()[0]).toBe("Said before you resumed");
    // "Line 3" moved down a line; the list moved with it, so it's still at the top.
    expect(list().scrollTop).toBe(4 * LINE);
    // A new line at the end doesn't pull the reader down either.
    await addPiece(piece(210, "Line 10"));
    expect(list().scrollTop).toBe(4 * LINE);
});

test("the same line arriving twice is shown once", async () => {
    render(<LiveMeetingTranscript variant="pane" />);
    await waitFor(() => expect(lines()).toHaveLength(10));
    await addPiece(piece(150, "Line 5"));
    expect(lines()).toHaveLength(10);
    // Same time, different words: both stay, in time order.
    await addPiece(piece(150, "Overlapping remark", true));
    expect(lines().slice(5, 7)).toEqual(["Line 5", "Overlapping remark"]);
});

test("a new recording's status replaces the last meeting's lines", async () => {
    render(<LiveMeetingTranscript variant="pane" />);
    await waitFor(() => expect(lines()).toHaveLength(10));
    await act(async () => { backend.emit("meeting-live-status", { ...status, position_ms: 4_000, pieces: [] }); });
    expect(screen.queryByTestId("live-transcript-list")).toBeNull();
    expect(screen.getByText(/Listening… lines appear here/)).toBeTruthy();
});

test("a pause the backend refuses shows why and leaves the transcript as it was", async () => {
    backend.handlers.set("set_meeting_live_paused", () => { throw "No meeting is recording."; });
    render(<LiveMeetingTranscript variant="pane" />);
    await waitFor(() => expect(lines()).toHaveLength(10));
    fireEvent.click(screen.getByTestId("live-transcript-pause"));
    await waitFor(() => expect(screen.getByRole("alert").textContent).toBe("No meeting is recording."));
    expect(screen.getByTestId("live-transcript-state").textContent).toBe("Live");
    expect((screen.getByTestId("live-transcript-pause") as HTMLButtonElement).disabled).toBe(false);
});

// Dec 16 on the MacBook Air: the live transcript fell behind for half a call
// and nothing said why. The load watcher (meeting_load.rs) now says so.
test("the live transcript says when the load watcher has paused it, and why", async () => {
    render(<LiveMeetingTranscript variant="pane" />);
    await waitFor(() => expect(lines()).toHaveLength(10));
    expect(screen.queryByTestId("live-transcript-load")).toBeNull();

    await act(async () => { backend.emit("meeting-live-status", { ...status, pieces: [], load: "strained", load_reason: "behind" }); });
    expect(screen.getByTestId("live-transcript-load").textContent).toContain("background work is on hold");

    await act(async () => { backend.emit("meeting-live-status", { ...status, pieces: [], paused: true, auto_paused: true, load: "paused", load_reason: "hot" }); });
    expect(screen.getByTestId("live-transcript-state").textContent).toContain("Paused to ease the load");
    expect(screen.getByTestId("live-transcript-load").textContent).toContain("running hot");
    expect(screen.getByTestId("live-transcript-load").textContent).toContain("full transcript is made after the call");

    await act(async () => { backend.emit("meeting-live-status", { ...status, pieces: [], load: "normal", load_reason: null }); });
    expect(screen.queryByTestId("live-transcript-load")).toBeNull();
});

test("a pause you chose yourself gets no load note", async () => {
    status = { ...status, paused: true, auto_paused: false, load: "normal" };
    render(<LiveMeetingTranscript variant="pane" />);
    await waitFor(() => expect(screen.getByTestId("live-transcript-state").textContent).toBe("Paused"));
    expect(screen.queryByTestId("live-transcript-load")).toBeNull();
});
