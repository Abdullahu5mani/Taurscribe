// Library search (⌘K): type, speaker and date filters, keyboard navigation,
// Enter opens the top hit, and the result count and empty states.
import "../dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { backend, installBackend } from "../backend";

await installBackend();
const { render, fireEvent, screen, waitFor, cleanup } = await import("@testing-library/react");
const { LibrarySearch, passagePreview } = await import("../../../src/shared/LibrarySearch");

const hit = (id: number, kind: string, text: string, over: Record<string, unknown> = {}) =>
    ({ id, kind, title: `Item ${id}`, created_at: "2026-11-01T10:00:00+00:00", text, start_ms: 4000, end_ms: 6000, speaker: null, ...over });
const queries = () => backend.called("search_library").map(c => c.args.query);
const lastQuery = () => queries().at(-1);

let opened: string[] = [];
const renderSearch = (withFile = true) => render(<LibrarySearch onClose={() => opened.push("close")}
    onOpenMeeting={h => opened.push(`meeting:${h.id}@${h.startMs}`)} onOpenTranscript={id => opened.push(`transcript:${id}`)}
    onOpenFile={withFile ? id => opened.push(`file:${id}`) : undefined} />);

beforeEach(() => {
    backend.reset();
    opened = [];
    backend.handlers.set("search_library", ({ query }) => query.text ? [hit(1, "meeting", `about ${query.text}`), hit(2, "file", `${query.text} in a file`), hit(3, "dictation", query.text)] : []);
});
afterEach(() => cleanup());

test("type, speaker and dates reach the search; Clear filters resets them all but the words", async () => {
    renderSearch();
    await waitFor(() => expect(queries().length).toBe(1));
    expect(lastQuery()).toEqual({ text: "", kind: "all", from: null, to: null, speaker: null });
    expect(screen.queryByTestId("library-clear-filters")).toBeNull();
    fireEvent.change(screen.getByTestId("library-query"), { target: { value: "budget" } });
    fireEvent.click(screen.getByTestId("library-kind-meeting"));
    fireEvent.change(screen.getByTestId("library-speaker"), { target: { value: "Priya" } });
    // Dates: the "Any time" menu's "Custom range…" shows the two date fields.
    expect(screen.queryByTestId("library-from")).toBeNull();
    fireEvent.click(screen.getByTestId("library-date-btn"));
    fireEvent.click(await waitFor(() => screen.getByTestId("library-date-custom")));
    fireEvent.change(screen.getByTestId("library-from"), { target: { value: "2026-10-01" } });
    fireEvent.change(screen.getByTestId("library-to"), { target: { value: "2026-10-31" } });
    await waitFor(() => expect(lastQuery()).toEqual({ text: "budget", kind: "meeting", from: "2026-10-01", to: "2026-10-31", speaker: "Priya" }));
    expect(screen.getByTestId("library-kind-meeting").getAttribute("aria-checked")).toBe("true");
    expect(screen.getByTestId("library-kind-all").getAttribute("aria-checked")).toBe("false");
    // Each date bounds the other.
    expect(screen.getByTestId("library-from").getAttribute("max")).toBe("2026-10-31");
    expect(screen.getByTestId("library-to").getAttribute("min")).toBe("2026-10-01");
    fireEvent.click(screen.getByTestId("library-clear-filters"));
    await waitFor(() => expect(lastQuery()).toEqual({ text: "budget", kind: "all", from: null, to: null, speaker: null }));
    expect(screen.queryByTestId("library-clear-filters")).toBeNull();
    expect(screen.queryByTestId("library-from")).toBeNull();
    expect(screen.getByTestId("library-date-btn").textContent).toContain("Any time");
});

test("date presets set the same from filter, open-ended through today", async () => {
    renderSearch();
    await waitFor(() => expect(queries().length).toBe(1));
    fireEvent.click(screen.getByTestId("library-date-btn"));
    fireEvent.click(await waitFor(() => screen.getByTestId("library-date-week")));
    const { presetStart } = await import("../../../src/shared/LibrarySearch");
    await waitFor(() => expect(lastQuery()).toMatchObject({ from: presetStart("week"), to: null }));
    expect(screen.getByTestId("library-date-btn").textContent).toContain("Past 7 days");
    fireEvent.click(screen.getByTestId("library-date-btn"));
    fireEvent.click(await waitFor(() => screen.getByTestId("library-date-any")));
    await waitFor(() => expect(lastQuery()).toMatchObject({ from: null, to: null }));
});

test("Enter in the query opens the top hit; with no hits it does nothing", async () => {
    renderSearch();
    const box = screen.getByTestId("library-query");
    await waitFor(() => expect(screen.getByTestId("library-search-status").textContent).toBe("No matches"));
    fireEvent.keyDown(box, { key: "Enter" });
    expect(opened).toEqual([]);
    fireEvent.change(box, { target: { value: "budget" } });
    await waitFor(() => expect(screen.getByTestId("library-hit-0")).toBeDefined());
    fireEvent.keyDown(box, { key: "Enter" });
    expect(opened).toEqual(["meeting:1@4000"]);
});

test("Enter pressed before the results arrive opens the top hit for what was typed", async () => {
    // Opening the search lists the newest items.
    backend.handlers.set("search_library", ({ query }) => query.text === "budget" ? [hit(99, "dictation", "budget")] : query.text ? [] : [hit(1, "dictation", "newest thing")]);
    renderSearch();
    await waitFor(() => expect(!!document.getElementById("library-hit-0")).toBe(true));
    const query = screen.getByTestId("library-query");
    fireEvent.change(query, { target: { value: "budget" } });
    fireEvent.keyDown(query, { key: "Enter" });
    expect(opened).toEqual([]);
    await waitFor(() => expect(opened).toEqual(["transcript:99"]));
    // Typing on takes the Enter back.
    opened = [];
    fireEvent.change(query, { target: { value: "budge" } });
    fireEvent.keyDown(query, { key: "Enter" });
    fireEvent.change(query, { target: { value: "budget" } });
    await waitFor(() => expect(lastQuery().text).toBe("budget"));
    await new Promise(r => setTimeout(r, 250));
    expect(opened).toEqual([]);
});

test("arrow keys walk from the query through the hits and back up", async () => {
    renderSearch();
    const box = screen.getByTestId("library-query");
    fireEvent.change(box, { target: { value: "budget" } });
    await waitFor(() => expect(screen.getByTestId("library-hit-2")).toBeDefined());
    box.focus();
    fireEvent.keyDown(box, { key: "ArrowDown" });
    expect(document.activeElement?.id).toBe("library-hit-0");
    fireEvent.keyDown(document.activeElement!, { key: "ArrowDown" });
    fireEvent.keyDown(document.activeElement!, { key: "ArrowDown" });
    expect(document.activeElement?.id).toBe("library-hit-2");
    // Past the last hit focus stays put.
    fireEvent.keyDown(document.activeElement!, { key: "ArrowDown" });
    expect(document.activeElement?.id).toBe("library-hit-2");
    fireEvent.keyDown(document.activeElement!, { key: "ArrowUp" });
    fireEvent.keyDown(document.activeElement!, { key: "ArrowUp" });
    fireEvent.keyDown(document.activeElement!, { key: "ArrowUp" });
    expect(document.activeElement).toBe(box);
    // Enter on a focused hit is a button click: a file opens in Files.
    fireEvent.click(screen.getByTestId("library-hit-1"));
    expect(opened).toEqual(["file:2"]);
});

test("without a Files handler a file hit opens the transcript review", async () => {
    renderSearch(false);
    fireEvent.change(screen.getByTestId("library-query"), { target: { value: "budget" } });
    await waitFor(() => expect(screen.getByTestId("library-hit-1")).toBeDefined());
    fireEvent.click(screen.getByTestId("library-hit-1"));
    expect(opened).toEqual(["transcript:2"]);
});

test("hits mark every match, the count is singular or plural, and filters change the empty message", async () => {
    backend.handlers.set("search_library", ({ query }) => query.kind === "file" ? [] : query.text ? [hit(1, "dictation", "Budget, budget and more BUDGET")] : []);
    renderSearch();
    fireEvent.change(screen.getByTestId("library-query"), { target: { value: "budget" } });
    await waitFor(() => expect(screen.getByTestId("library-search-status").textContent).toBe("1 passage"));
    expect([...screen.getByTestId("library-hit-0").querySelectorAll("mark")].map(m => m.textContent)).toEqual(["Budget", "budget", "BUDGET"]);
    fireEvent.click(screen.getByTestId("library-kind-file"));
    await waitFor(() => expect(screen.getByTestId("library-search-status").textContent).toBe("No matches"));
    expect(document.body.textContent).toContain("Nothing matches “budget”");
    expect(document.body.textContent).toContain("Try clearing the filters");
});

test("a full page of 100 hits says to refine; a failed search shows its error", async () => {
    backend.handlers.set("search_library", ({ query }) => {
        if (query.text === "bad") throw new Error("malformed query");
        return Array.from({ length: 100 }, (_, i) => hit(i, "dictation", "word"));
    });
    renderSearch();
    fireEvent.change(screen.getByTestId("library-query"), { target: { value: "word" } });
    await waitFor(() => expect(screen.getByTestId("library-search-status").textContent).toBe("100+ passages · Refine your search to see more"));
    fireEvent.change(screen.getByTestId("library-query"), { target: { value: "bad" } });
    await waitFor(() => expect(screen.getByTestId("library-search-error").textContent).toContain("malformed query"));
    expect(screen.queryByTestId("library-hit-0")).toBeNull();
});

test("Escape and the backdrop close the search", async () => {
    const view = renderSearch();
    fireEvent.keyDown(document, { key: "Escape" });
    expect(opened).toEqual(["close"]);
    fireEvent.mouseDown(view.container.ownerDocument.querySelector(".library-backdrop")!);
    expect(opened).toEqual(["close", "close"]);
});

test("a passage preview starts on a word near the match and marks cuts with an ellipsis", () => {
    const text = `${"lorem ipsum ".repeat(20)}the budget line ${"dolor sit ".repeat(60)}`;
    const preview = passagePreview(text, "BUDGET");
    expect(preview.startsWith("…")).toBe(true);
    expect(preview.endsWith("…")).toBe(true);
    expect(preview).toContain("the budget line");
    // Starts at a whole word, not mid-word.
    expect(preview.slice(1).split(" ")[0]).toMatch(/^(lorem|ipsum)$/);
    expect(passagePreview("short budget text", "budget")).toBe("short budget text");
});

test("while the first results load, a skeleton shows instead of the empty message", async () => {
    let answer!: (hits: unknown[]) => void;
    backend.handlers.set("search_library", () => new Promise((resolve) => { answer = resolve; }));
    const { container } = renderSearch();
    await waitFor(() => expect(backend.called("search_library").length).toBe(1));
    expect(container.ownerDocument.querySelector(".library-body .library-skeleton")).not.toBeNull();
    expect(container.ownerDocument.querySelector(".library-empty")).toBeNull();
    answer([]);
    await waitFor(() => expect(screen.getByTestId("library-search-status").textContent).toBe("No matches"));
    expect(container.ownerDocument.querySelector(".library-body .library-skeleton")).toBeNull();
});
