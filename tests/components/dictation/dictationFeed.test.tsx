// The dictation feed (TranscriptFeed): day headings, "Load older" paging,
// the right-click menu, and rows fading in and out.
import "../dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { backend, installBackend } from "../backend";

await installBackend();
const { render, fireEvent, screen, cleanup, waitFor, act } = await import("@testing-library/react");
const { TranscriptFeed, dictationDay } = await import("../../../src/dictation/TranscriptFeed");
const { EXIT_MS } = await import("../../../src/shared/usePresence");

type Row = { id: number; created_at: string; transcript: string; original_transcript?: string | null; archived?: boolean };
let rows: Row[];
const record = (r: Row) => ({
    engine: "granite", duration_ms: 1000, grammar_llm_used: false, processing_time_ms: 10,
    audio_source: "mic", kind: "dictation", ...r,
});
const at = (daysAgo: number, hour: number) => {
    const d = new Date();
    d.setDate(d.getDate() - daysAgo);
    d.setHours(hour, 0, 0, 0);
    return d.toISOString();
};
const wait = (ms: number) => new Promise((r) => setTimeout(r, ms));
const originalMatchMedia = globalThis.matchMedia;

beforeEach(() => {
    backend.reset();
    rows = [];
    backend.handlers.set("list_transcript_history", (args) =>
        rows.filter((r) => !!r.archived === !!args.archived).slice(args.offset, args.offset + args.limit).map(record));
    backend.handlers.set("set_transcript_archived", (args) => {
        rows = rows.map((r) => (r.id === args.id ? { ...r, archived: args.archived } : r));
        return null;
    });
    backend.handlers.set("delete_transcript_history", (args) => { rows = rows.filter((r) => r.id !== args.id); return null; });
});
afterEach(() => { cleanup(); globalThis.matchMedia = originalMatchMedia; });

test("dictationDay names today and yesterday, then dates, with the year only for other years", () => {
    const now = new Date(2026, 10, 20, 12);
    expect(dictationDay(new Date(2026, 10, 20, 0, 5).toISOString(), now)).toBe("Today");
    expect(dictationDay(new Date(2026, 10, 19, 23, 59).toISOString(), now)).toBe("Yesterday");
    const earlier = dictationDay(new Date(2026, 10, 3, 9).toISOString(), now);
    expect(earlier).not.toMatch(/Today|Yesterday|2026/);
    expect(earlier).toContain("3");
    expect(dictationDay(new Date(2025, 10, 3, 9).toISOString(), now)).toContain("2025");
    expect(dictationDay("not a date", now)).toBe("Earlier");
});

test("each day gets one heading above its first dictation", async () => {
    rows = [
        { id: 4, created_at: at(0, 15), transcript: "today late" },
        { id: 3, created_at: at(0, 9), transcript: "today early" },
        { id: 2, created_at: at(1, 9), transcript: "yesterday" },
        { id: 1, created_at: at(10, 9), transcript: "older" },
    ];
    const { container } = render(<TranscriptFeed refreshKey={0} />);
    await waitFor(() => expect(screen.getByTestId("transcript-card-1")).toBeDefined());
    const headings = [...container.querySelectorAll(".feed-day-heading")].map((h) => h.textContent);
    expect(headings).toEqual(["Today", "Yesterday", dictationDay(at(10, 9))]);
    // The heading sits in the wrapper of the first row of its day.
    expect(screen.getByTestId("transcript-card-4").parentElement!.querySelector(".feed-day-heading")?.textContent).toBe("Today");
    expect(screen.getByTestId("transcript-card-3").parentElement!.querySelector(".feed-day-heading")).toBeNull();
});

test("Load older fetches 50 more each time and disappears once fewer come back", async () => {
    rows = Array.from({ length: 120 }, (_, i) => ({ id: 1000 - i, created_at: at(0, 12), transcript: `clip ${i}` }));
    const { container } = render(<TranscriptFeed refreshKey={0} />);
    await waitFor(() => expect(screen.getByTestId("feed-load-older")).toBeDefined());
    expect(container.querySelectorAll("[role=article]")).toHaveLength(50);
    expect(backend.called("list_transcript_history")[0].args).toEqual({ limit: 50, offset: 0, kind: "dictation", archived: false });

    fireEvent.click(screen.getByTestId("feed-load-older"));
    await waitFor(() => expect(container.querySelectorAll("[role=article]")).toHaveLength(100));
    expect(backend.called("list_transcript_history").at(-1)!.args.limit).toBe(100);
    expect(screen.getByTestId("feed-load-older")).toBeDefined();

    fireEvent.click(screen.getByTestId("feed-load-older"));
    await waitFor(() => expect(container.querySelectorAll("[role=article]")).toHaveLength(120));
    expect(screen.queryByTestId("feed-load-older")).toBeNull();
});

test("fewer than a page: no Load older button", async () => {
    rows = [{ id: 1, created_at: at(0, 9), transcript: "only one" }];
    render(<TranscriptFeed refreshKey={0} />);
    await waitFor(() => expect(screen.getByTestId("transcript-card-1")).toBeDefined());
    expect(screen.queryByTestId("feed-load-older")).toBeNull();
});

test("right-click opens the row's menu; Copy and Copy original go through the app's clipboard command", async () => {
    rows = [
        { id: 2, created_at: at(0, 10), transcript: "Cleaned text.", original_transcript: "um cleaned text" },
        { id: 1, created_at: at(0, 9), transcript: "Same text", original_transcript: "Same text" },
    ];
    render(<TranscriptFeed refreshKey={0} />);
    await waitFor(() => expect(screen.getByTestId("transcript-card-2")).toBeDefined());

    fireEvent.contextMenu(screen.getByTestId("transcript-card-2"), { clientX: 40, clientY: 50 });
    const menu = await screen.findByRole("menu", { name: "Dictation actions" });
    const items = [...menu.querySelectorAll("[role=menuitem]")].map((i) => i.textContent);
    expect(items).toEqual(["Copy", "Copy original (before cleanup)", "Review and edit…", "Archive", "Delete"]);
    fireEvent.click(screen.getByRole("menuitem", { name: "Copy original (before cleanup)" }));
    await waitFor(() => expect(backend.called("copy_text_to_clipboard")).toHaveLength(1));
    expect(backend.called("copy_text_to_clipboard")[0].args).toEqual({ text: "um cleaned text" });

    // An unchanged original offers no second copy.
    fireEvent.contextMenu(screen.getByTestId("transcript-card-1"), { clientX: 40, clientY: 90 });
    await waitFor(() => expect(screen.queryByRole("menuitem", { name: "Copy original (before cleanup)" })).toBeNull());
    fireEvent.click(screen.getByRole("menuitem", { name: "Copy" }));
    await waitFor(() => expect(backend.called("copy_text_to_clipboard")).toHaveLength(2));
    expect(backend.called("copy_text_to_clipboard")[1].args).toEqual({ text: "Same text" });
});

test("Delete from the menu fades the row out, then removes it", async () => {
    rows = [
        { id: 2, created_at: at(0, 10), transcript: "keep" },
        { id: 1, created_at: at(0, 9), transcript: "remove me" },
    ];
    render(<TranscriptFeed refreshKey={0} />);
    await waitFor(() => expect(screen.getByTestId("transcript-card-1")).toBeDefined());
    fireEvent.contextMenu(screen.getByTestId("transcript-card-1"), { clientX: 10, clientY: 10 });
    fireEvent.click(await screen.findByRole("menuitem", { name: "Delete" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Click again to delete" }));
    await waitFor(() => expect(backend.called("delete_transcript_history")).toHaveLength(1));
    expect(backend.called("delete_transcript_history")[0].args).toEqual({ id: 1 });
    // Still on screen, marked as leaving.
    await waitFor(() => expect(screen.getByTestId("transcript-card-1").parentElement!.className).toContain("is-removing"));
    expect(screen.getByTestId("transcript-card-2").parentElement!.className).not.toContain("is-removing");
    await act(() => wait(EXIT_MS + 40));
    expect(screen.queryByTestId("transcript-card-1")).toBeNull();
    expect(screen.getByTestId("transcript-card-2")).toBeDefined();
});

test("with reduced motion a deleted row goes at once", async () => {
    globalThis.matchMedia = ((q: string) => ({ matches: q.includes("reduce"), media: q, addEventListener() {}, removeEventListener() {} })) as any;
    rows = [{ id: 1, created_at: at(0, 9), transcript: "remove me" }];
    render(<TranscriptFeed refreshKey={0} />);
    await waitFor(() => expect(screen.getByTestId("transcript-card-1")).toBeDefined());
    fireEvent.click(screen.getByTestId("transcript-delete-1"));
    fireEvent.click(screen.getByTestId("transcript-delete-1"));
    // A boolean: printing an element in a failed retry takes bun forever.
    await waitFor(() => expect(!!screen.queryByTestId("transcript-card-1")).toBe(false));
});

test("one click on Delete asks; only a second click on the same row deletes", async () => {
    rows = [
        { id: 2, created_at: at(0, 10), transcript: "keep" },
        { id: 1, created_at: at(0, 9), transcript: "important words" },
    ];
    render(<TranscriptFeed refreshKey={0} />);
    await waitFor(() => expect(screen.getByTestId("transcript-card-1")).toBeDefined());
    fireEvent.click(screen.getByTestId("transcript-delete-1"));
    expect(screen.getByTestId("transcript-delete-1").textContent).toBe("Delete?");
    // Another row's Delete asks about that row instead.
    fireEvent.click(screen.getByTestId("transcript-delete-2"));
    expect(screen.getByTestId("transcript-delete-1").textContent).toBe("");
    expect(screen.getByTestId("transcript-delete-2").textContent).toBe("Delete?");
    // Closing the menu forgets the first click.
    fireEvent.contextMenu(screen.getByTestId("transcript-card-1"), { clientX: 10, clientY: 10 });
    fireEvent.click(await screen.findByRole("menuitem", { name: "Delete" }));
    fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });
    await waitFor(() => expect(!!document.querySelector("[role=menu]")).toBe(false));
    expect(screen.getByTestId("transcript-delete-1").textContent).toBe("");
    expect(backend.called("delete_transcript_history")).toHaveLength(0);
});

test("the first load appears without animation; a new dictation fades in alone", async () => {
    rows = [{ id: 1, created_at: at(0, 9), transcript: "first" }];
    const view = render(<TranscriptFeed refreshKey={0} />);
    await waitFor(() => expect(screen.getByTestId("transcript-card-1")).toBeDefined());
    expect(screen.getByTestId("transcript-card-1").className).not.toContain("feed-item--entering");

    rows = [{ id: 2, created_at: at(0, 10), transcript: "second" }, ...rows];
    view.rerender(<TranscriptFeed refreshKey={1} />);
    await waitFor(() => expect(screen.getByTestId("transcript-card-2")).toBeDefined());
    expect(screen.getByTestId("transcript-card-2").className).toContain("feed-item--entering");
    expect(screen.getByTestId("transcript-card-2").className).toContain("feed-item--latest");
    expect(screen.getByTestId("transcript-card-1").className).not.toContain("feed-item--entering");
});

test("Archive moves a dictation out of the feed into the Archived view, and Unarchive brings it back", async () => {
    rows = [
        { id: 2, created_at: at(0, 10), transcript: "keep" },
        { id: 1, created_at: at(0, 9), transcript: "put away" },
    ];
    render(<TranscriptFeed refreshKey={0} />);
    await waitFor(() => expect(screen.getByTestId("transcript-card-1")).toBeDefined());
    fireEvent.click(screen.getByTestId("transcript-archive-1"));
    await waitFor(() => expect(backend.called("set_transcript_archived")).toHaveLength(1));
    expect(backend.called("set_transcript_archived")[0].args).toEqual({ id: 1, archived: true });
    await act(() => wait(EXIT_MS + 40));
    expect(screen.queryByTestId("transcript-card-1")).toBeNull();

    // The Archived view asks for archived rows only.
    fireEvent.click(screen.getByTestId("feed-archive-view"));
    await waitFor(() => expect(screen.getByTestId("transcript-card-1")).toBeDefined());
    expect(backend.called("list_transcript_history").at(-1)!.args.archived).toBe(true);
    expect(screen.queryByTestId("transcript-card-2")).toBeNull();
    expect(screen.getByText("Archived dictations")).toBeDefined();

    fireEvent.contextMenu(screen.getByTestId("transcript-card-1"), { clientX: 10, clientY: 10 });
    fireEvent.click(await screen.findByRole("menuitem", { name: "Unarchive" }));
    await waitFor(() => expect(backend.called("set_transcript_archived")).toHaveLength(2));
    expect(backend.called("set_transcript_archived")[1].args).toEqual({ id: 1, archived: false });
    await act(() => wait(EXIT_MS + 40));
    expect(screen.getByText("Nothing archived")).toBeDefined();

    fireEvent.click(screen.getByTestId("feed-archive-view"));
    await waitFor(() => expect(screen.getByTestId("transcript-card-1")).toBeDefined());
    expect(screen.getByTestId("transcript-card-2")).toBeDefined();
});

test("a failed dictation offers nothing to copy", async () => {
    rows = [{ id: 1, created_at: at(0, 9), transcript: "" }];
    render(<TranscriptFeed refreshKey={0} />);
    await waitFor(() => expect(screen.getByTestId("transcript-card-1")).toBeDefined());
    expect(screen.queryByTestId("transcript-copy-1") === null).toBe(true);
    fireEvent.contextMenu(screen.getByTestId("transcript-card-1"), { clientX: 40, clientY: 50 });
    const menu = await screen.findByRole("menu", { name: "Dictation actions" });
    expect([...menu.querySelectorAll("[role=menuitem]")].map((i) => i.textContent))
        .toEqual(["Review and edit…", "Archive", "Delete"]);
});

test.each([
    ["delete", "delete_transcript_history", "Could not delete"],
    ["archive", "set_transcript_archived", "Could not archive"],
])("a refused %s is reported and the dictation stays", async (action, command, message) => {
    rows = [{ id: 1, created_at: at(0, 9), transcript: "call the bank" }];
    const allowed = backend.handlers.get(command)!;
    let refuse = true;
    backend.handlers.set(command, (args) => { if (refuse) throw "database is locked"; return allowed(args); });
    render(<TranscriptFeed refreshKey={0} />);
    await waitFor(() => expect(screen.getByTestId("transcript-card-1")).toBeDefined());
    const press = async () => {
        fireEvent.click(screen.getByTestId(`transcript-${action}-1`));
        if (action === "delete") fireEvent.click(screen.getByTestId("transcript-delete-1"));
        await act(() => wait(30));
    };
    await press();
    expect(screen.getByRole("alert").textContent).toContain(message);
    expect(screen.getByRole("alert").textContent).toContain("database is locked");
    expect(screen.queryByTestId("transcript-card-1") !== null).toBe(true);
    // Trying again clears the message.
    refuse = false;
    await press();
    expect(screen.queryByRole("alert") === null).toBe(true);
});

test("while the first load is pending a skeleton shows, never the empty state", async () => {
    let release!: () => void;
    const gate = new Promise<void>((r) => { release = r; });
    backend.handlers.set("list_transcript_history", async () => { await gate; return []; });
    render(<TranscriptFeed refreshKey={0} />);
    await act(() => wait(20));
    expect(screen.getByTestId("feed-skeleton")).toBeDefined();
    expect(screen.queryByTestId("feed-empty-state")).toBeNull();
    release();
    await waitFor(() => expect(screen.getByTestId("feed-empty-state")).toBeDefined());
    expect(screen.queryByTestId("feed-skeleton")).toBeNull();
});

test("clicking anywhere on a row opens its review; the row's buttons do their own thing", async () => {
    rows = [{ id: 1, created_at: at(0, 9), transcript: "call the bank" }];
    backend.handlers.set("get_transcript_history", () => record(rows[0]));
    render(<TranscriptFeed refreshKey={0} />);
    await waitFor(() => expect(screen.getByTestId("transcript-card-1")).toBeDefined());
    fireEvent.click(screen.getByTestId("transcript-delete-1"));
    expect(screen.queryByTestId("transcript-review-dialog")).toBeNull();
    fireEvent.click(screen.getByText("call the bank"));
    expect(await screen.findByTestId("transcript-review-dialog")).toBeDefined();
});
