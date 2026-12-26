// The Files library (FileTranscriptionPanel) rendered for real: saved
// transcripts grouped by day, search across every saved transcript, the ⋯
// menu, Pause all / Resume, and which audio and video formats a drop accepts.
import "../dom";
import { afterEach, beforeEach, expect, mock, test } from "bun:test";
import { backend, installBackend } from "../backend";

await installBackend();
let dropHandler: ((event: { payload: { type: string; paths?: string[] } }) => void) | null = null;
const realWebview = { ...(await import("@tauri-apps/api/webview")) };
mock.module("@tauri-apps/api/webview", () => ({
    ...realWebview,
    getCurrentWebview: () => ({
        onDragDropEvent: async (fn: typeof dropHandler) => { dropHandler = fn; return () => { if (dropHandler === fn) dropHandler = null; }; },
    }),
}));
const realDialog = { ...(await import("@tauri-apps/plugin-dialog")) };
mock.module("@tauri-apps/plugin-dialog", () => ({ ...realDialog, open: async () => null, save: async () => null }));
const { render, fireEvent, screen, cleanup, waitFor, within, act } = await import("@testing-library/react");
const { FileTranscriptionPanel } = await import("../../../src/files/FileTranscriptionPanel");

const at = (daysAgo: number) => { const d = new Date(); d.setDate(d.getDate() - daysAgo); d.setHours(10, 0, 0, 0); return d.toISOString(); };
const saved = (id: number, daysAgo: number, extra: Record<string, unknown> = {}) => ({
    id, created_at: at(daysAgo), transcript: `Transcript ${id}`, engine: "granite", model_id: "granite-speech-5",
    audio_source: `file${id}.wav`, source_path: `/audio/file${id}.wav`, import_method: "drop",
    duration_ms: 60_000, processing_time_ms: 2000, grammar_llm_used: false, kind: "file", job_id: null, ...extra,
});
let history: ReturnType<typeof saved>[];
let paused: boolean;

beforeEach(() => {
    backend.reset();
    dropHandler = null;
    paused = false;
    history = [];
    backend.handlers.set("list_transcript_history", (args) => history.slice(args.offset, args.offset + args.limit));
    backend.handlers.set("get_transcript_history", (args) => history.find((r) => r.id === args.id));
    backend.handlers.set("get_file_transcription_paused", () => paused);
    backend.handlers.set("set_file_transcription_paused", (args) => { paused = args.paused; backend.emit("file-transcription-paused", paused); return null; });
    backend.handlers.set("transcribe_file", () => new Promise(() => {}));
    backend.handlers.set("search_library", () => []);
});
afterEach(() => cleanup());

const renderPanel = () => render(<FileTranscriptionPanel activeEngine="granite" currentGraniteModel="granite-speech-5" asrBackend="cpu" />);
const groups = (container: HTMLElement) => [...container.querySelectorAll("section.files-group")].map((g) => ({
    label: g.querySelector("h3")?.textContent,
    rows: [...g.querySelectorAll("[data-testid^=file-history-row-], [data-testid^=file-card-]")].map((r) => r.getAttribute("data-testid")),
}));

test("saved transcripts are grouped under Today, Yesterday, then the weekday or date", async () => {
    history = [saved(4, 0), saved(3, 0), saved(2, 1), saved(1, 30)];
    const { container } = renderPanel();
    await waitFor(() => expect(screen.getByTestId("file-history-row-1")).toBeDefined());
    const shown = groups(container);
    expect(shown.map((g) => g.label).slice(0, 2)).toEqual(["Today", "Yesterday"]);
    expect(shown[0].rows).toEqual(["file-history-row-4", "file-history-row-3"]);
    expect(shown[1].rows).toEqual(["file-history-row-2"]);
    expect(shown).toHaveLength(3);
    expect(shown[2].label).not.toMatch(/Today|Yesterday/);
    expect(shown[2].rows).toEqual(["file-history-row-1"]);
});

test("search looks through every saved transcript, not only the loaded page, and lists hits together", async () => {
    history = [saved(2, 0), saved(1, 3)];
    backend.handlers.set("search_library", () => [
        { id: 1, kind: "file", title: "file1", text: "the quarterly budget review", created_at: at(3) },
        { id: 99, kind: "meeting", title: "not a file", text: "budget", created_at: at(1) },
    ]);
    const { container } = renderPanel();
    await waitFor(() => expect(screen.getByTestId("file-history-row-2")).toBeDefined());
    fireEvent.change(screen.getByTestId("files-search"), { target: { value: "budget" } });
    await waitFor(() => expect(backend.called("search_library")).toHaveLength(1), { timeout: 1000 });
    expect(backend.called("search_library")[0].args.query).toMatchObject({ text: "budget", kind: "file" });
    await waitFor(() => expect(groups(container).map((g) => g.label)).toEqual(["Saved transcripts"]));
    expect(groups(container)[0].rows).toEqual(["file-history-row-1"]);
    expect(screen.getByTestId("file-history-row-1").textContent).toContain("budget");

    // Escape clears the search and brings the day groups back.
    fireEvent.keyDown(screen.getByTestId("files-search"), { key: "Escape" });
    await waitFor(() => expect(groups(container)[0].label).toBe("Today"));
});

test("a search with no hits says so", async () => {
    history = [saved(1, 0)];
    renderPanel();
    await waitFor(() => expect(screen.getByTestId("file-history-row-1")).toBeDefined());
    fireEvent.change(screen.getByTestId("files-search"), { target: { value: "zebra" } });
    await waitFor(() => expect(screen.getByText("No transcript mentions “zebra”.")).toBeDefined(), { timeout: 1000 });
});

test("the ⋯ menu copies, shows the file, and deletes only on a second click", async () => {
    history = [saved(1, 0)];
    renderPanel();
    await waitFor(() => expect(screen.getByTestId("file-history-more-1")).toBeDefined());
    fireEvent.click(screen.getByTestId("file-history-more-1"));
    const menu = await screen.findByRole("menu", { name: "Actions for file1.wav" });
    const items = within(menu).getAllByRole("menuitem").map((i) => i.textContent);
    expect(items).toEqual(expect.arrayContaining(["Copy transcript", "Export…", "Rename…", "Copy file path", "Delete transcript"]));
    expect(items.some((i) => /^Transcribe again with /.test(i ?? ""))).toBe(true);
    expect(items.some((i) => /^Show in (Finder|Explorer)$/.test(i ?? ""))).toBe(true);

    fireEvent.click(within(menu).getByRole("menuitem", { name: "Copy file path" }));
    await waitFor(() => expect(backend.called("copy_text_to_clipboard").map((c) => c.args)).toEqual([{ text: "/audio/file1.wav" }]));
    await waitFor(() => expect(screen.getByText("File path copied.")).toBeDefined());

    fireEvent.click(screen.getByTestId("file-history-more-1"));
    const again = await screen.findByRole("menu", { name: "Actions for file1.wav" });
    fireEvent.click(within(again).getByRole("menuitem", { name: /Show in/ }));
    await waitFor(() => expect(backend.called("reveal_file_source").map((c) => c.args)).toEqual([{ path: "/audio/file1.wav" }]));

    fireEvent.click(screen.getByTestId("file-history-more-1"));
    const del = await screen.findByTestId("file-history-delete-1");
    fireEvent.click(del);
    expect(del.textContent).toBe("Click again to delete");
    expect(backend.called("delete_transcript_history")).toHaveLength(0);
    fireEvent.click(del);
    await waitFor(() => expect(backend.called("delete_transcript_history").map((c) => c.args)).toEqual([{ id: 1 }]));
});

test("Pause all holds the queue and turns into Resume", async () => {
    history = [saved(1, 0)];
    renderPanel();
    await waitFor(() => expect(dropHandler).not.toBeNull());
    await act(async () => { dropHandler!({ payload: { type: "drop", paths: ["/audio/a.wav", "/audio/b.wav"] } }); });
    const pause = await screen.findByTestId("file-queue-pause-all");
    expect(pause.textContent).toBe("Pause all");
    fireEvent.click(pause);
    await waitFor(() => expect(screen.getByTestId("file-queue-pause-all").textContent).toBe("Resume"));
    expect(backend.called("set_file_transcription_paused").map((c) => c.args)).toEqual([{ paused: true }]);
    expect(screen.getByTestId("file-queue-pause-all").getAttribute("aria-pressed")).toBe("true");
    fireEvent.click(screen.getByTestId("file-queue-pause-all"));
    await waitFor(() => expect(screen.getByTestId("file-queue-pause-all").textContent).toBe("Pause all"));
    expect(backend.called("set_file_transcription_paused").at(-1)!.args).toEqual({ paused: false });
});

const dropped = async (path: string) => {
    renderPanel();
    await waitFor(() => expect(dropHandler).not.toBeNull());
    await act(async () => { dropHandler!({ payload: { type: "drop", paths: [path] } }); });
    await act(() => new Promise((r) => setTimeout(r, 20)));
    return backend.called("transcribe_file").map((c) => c.args.path);
};

for (const ext of ["aac", "mov", "m4a", "MP4", "opus", "webm", "mkv"]) {
    test(`a dropped .${ext} file is transcribed`, async () => {
        expect(await dropped(`/audio/clip.${ext}`)).toEqual([`/audio/clip.${ext}`]);
    });
}

test("a dropped text file is not transcribed", async () => {
    expect(await dropped("/audio/notes.txt")).toEqual([]);
});

const pause = (ms: number) => act(() => new Promise((r) => setTimeout(r, ms)));
const searchHistory = () => backend.handlers.set("search_library", (args) => history
    .filter((r) => r.transcript.toLowerCase().includes(args.query.text.toLowerCase()))
    .map((r) => ({ id: r.id, kind: "file", title: r.audio_source, text: r.transcript, created_at: r.created_at, speaker: null, start_ms: null, end_ms: null })));
/** 30 one-minute files, newest first: the list loads the first 25. */
const thirty = () => Array.from({ length: 30 }, (_, i) => saved(30 - i, i));
const findZebra = async () => {
    history = thirty();
    history[29] = saved(1, 29, { transcript: "the zebra crossing report" });
    searchHistory();
    renderPanel();
    await waitFor(() => expect(screen.getByTestId("file-history-row-30")).toBeDefined());
    fireEvent.change(screen.getByTestId("files-search"), { target: { value: "zebra" } });
    await waitFor(() => expect(screen.getByTestId("file-history-row-1")).toBeDefined(), { timeout: 2000 });
    await pause(50);
};
const detail = () => screen.getByTestId("files-detail").textContent ?? "";

test("a search whose top result is older than the loaded page shows its transcript", async () => {
    await findZebra();
    expect(backend.called("get_transcript_history")).toHaveLength(1);
    expect(detail()).toContain("the zebra crossing report");
    expect(screen.queryByTestId("file-history-loading-1")).toBeNull();
});

test("a search result that didn't open is tried again when it is picked", async () => {
    let fail = true;
    backend.handlers.set("get_transcript_history", (args) => {
        if (fail) throw "database is locked";
        return history.find((r) => r.id === args.id);
    });
    await findZebra();
    expect(detail()).toContain("Could not open this transcript: database is locked");
    fail = false;
    fireEvent.click(screen.getByTestId("file-history-row-1"));
    await pause(50);
    expect(detail()).toContain("the zebra crossing report");
    expect(detail()).not.toContain("database is locked");
});

test("a file that finishes during a search stays in the list", async () => {
    let finish!: (value: unknown) => void;
    backend.handlers.set("transcribe_file", () => new Promise((resolve) => { finish = resolve; }));
    backend.handlers.set("save_transcript_history", (args) => {
        history = [saved(7, 0, { transcript: args.transcript, job_id: args.jobId, audio_source: args.audioSource, source_path: args.sourcePath })];
        return null;
    });
    searchHistory();
    renderPanel();
    await waitFor(() => expect(dropHandler).not.toBeNull());
    await act(async () => { dropHandler!({ payload: { type: "drop", paths: ["/audio/budget.wav"] } }); });
    await pause(20);
    fireEvent.change(screen.getByTestId("files-search"), { target: { value: "budget" } });
    await pause(300);
    const list = () => document.querySelector("aside.files-list")!.textContent ?? "";
    expect(list()).toContain("budget");
    await act(async () => { finish({ transcript: "the budget is approved", audio_duration_ms: 1000, processing_time_ms: 100 }); });
    await pause(400);
    expect(screen.queryByTestId("file-history-row-7") !== null).toBe(true);
    expect(list()).not.toContain("No transcript mentions");
});

test("the header is just the title: no transcript count or audio total", async () => {
    history = thirty();
    const { container } = renderPanel();
    await waitFor(() => expect(screen.getByTestId("file-history-row-30")).toBeDefined());
    expect(container.querySelector(".files-header-title")!.textContent).toBe("Files");
});

test("while the first page loads, one skeleton stands in for the rows and no empty message shows", async () => {
    let answer!: (rows: unknown[]) => void;
    backend.handlers.set("list_transcript_history", () => new Promise((resolve) => { answer = resolve; }));
    const { container } = renderPanel();
    await waitFor(() => expect(screen.getByTestId("file-history-loading")).toBeDefined());
    expect(container.querySelector(".files-empty")).toBeNull();
    expect(detail()).not.toContain("Select a file");
    await act(async () => { answer([saved(1, 0)]); });
    await waitFor(() => expect(screen.getByTestId("file-history-row-1")).toBeDefined());
    expect(screen.queryByTestId("file-history-loading")).toBeNull();
});

test("a search with no hits yet shows the skeleton, not its empty message", async () => {
    let answer!: (hits: unknown[]) => void;
    backend.handlers.set("search_library", () => new Promise((resolve) => { answer = resolve; }));
    backend.handlers.set("transcribe_file", () => new Promise(() => {}));
    history = [];
    renderPanel();
    await waitFor(() => expect(dropHandler).not.toBeNull());
    await act(async () => { dropHandler!({ payload: { type: "drop", paths: ["/audio/budget.wav"] } }); });
    fireEvent.change(screen.getByTestId("files-search"), { target: { value: "zebra" } });
    await pause(300);
    expect(screen.queryByTestId("file-search-empty")).toBeNull();
    expect(screen.getByTestId("file-search-loading")).toBeDefined();
    await act(async () => { answer([]); });
    await waitFor(() => expect(screen.getByTestId("file-search-empty")).toBeDefined());
    expect(screen.queryByTestId("file-search-loading")).toBeNull();
});

test("a broken file with cancelled in its name shows as failed, with the reason", async () => {
    const path = "/audio/cancelled flights.mp3";
    backend.handlers.set("transcribe_file", () => Promise.reject(`Audio read failed before the end of ${path}: Input/output error (os error 5)`));
    renderPanel();
    await waitFor(() => expect(dropHandler).not.toBeNull());
    await act(async () => { dropHandler!({ payload: { type: "drop", paths: [path] } }); });
    await pause(50);
    expect(document.querySelector("[data-testid^=file-card-]")!.getAttribute("aria-label")).toContain("status error");
    expect(document.body.textContent).toContain("Input/output error");
});
