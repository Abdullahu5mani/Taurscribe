// Review transcript: closing with unsaved edits asks first, and the page
// behind the dialogs works again once the last one closes.
import "../dom";
import { afterAll, afterEach, beforeEach, expect, test } from "bun:test";
import { backend, installBackend } from "../backend";

await installBackend();
const { useState } = await import("react");
const { render, screen, fireEvent, waitFor, cleanup, act } = await import("@testing-library/react");
const { Presence } = await import("../../../src/shared/Presence");
const { LibrarySearch } = await import("../../../src/shared/LibrarySearch");
const { TranscriptReview } = await import("../../../src/dictation/TranscriptReview");

const record = { id: 7, created_at: "2026-12-20T10:00:00Z", transcript: "hello world", engine: "whisper", kind: "dictation",
    original_transcript: "hello world", cleaned_transcript: null, duration_ms: 1, grammar_llm_used: false };
const wait = (ms: number) => act(async () => { await new Promise(r => setTimeout(r, ms)); });
const realMatchMedia = globalThis.matchMedia;
afterAll(() => { (globalThis as any).matchMedia = realMatchMedia; });
const motion = (reduced: boolean) => { (globalThis as any).matchMedia = () => ({ matches: reduced, addEventListener() {}, removeEventListener() {} }); };

beforeEach(() => {
    backend.reset();
    motion(true);
    backend.handlers.set("get_transcript_history", () => record);
    backend.handlers.set("search_library", () => [{ kind: "dictation", id: 7, title: "dictation", text: "hello world", created_at: record.created_at, start_ms: null, speaker: null }]);
});
afterEach(() => { cleanup(); document.body.innerHTML = ""; });

async function openReview() {
    const closed: number[] = [];
    render(<TranscriptReview id={7} onClose={() => closed.push(7)} />);
    await waitFor(() => expect(screen.getByTestId("review-edit")).toBeDefined());
    return closed;
}
const type = (value: string) => fireEvent.change(screen.getByTestId("review-edit"), { target: { value } });
const asking = () => !!screen.queryByTestId("review-close-confirm");
const text = () => (screen.getByTestId("review-edit") as HTMLTextAreaElement).value;

test("without edits, Esc, the backdrop and × each close at once", async () => {
    const closed = await openReview();
    fireEvent.keyDown(document, { key: "Escape" });
    fireEvent.click(document.querySelector(".library-backdrop")!);
    fireEvent.click(screen.getByTestId("review-close"));
    expect(closed).toHaveLength(3);
});

test("with edits, Esc, the backdrop and × ask, and Keep editing keeps the text", async () => {
    const closed = await openReview();
    type("hello brave new world");
    for (const close of [
        () => fireEvent.keyDown(document, { key: "Escape" }),
        () => fireEvent.click(document.querySelector(".library-backdrop")!),
        () => fireEvent.click(screen.getByTestId("review-close")),
    ]) {
        close();
        expect(screen.getByTestId("review-close-confirm").textContent).toContain("Close without saving your edits?");
        fireEvent.click(screen.getByTestId("review-close-keep"));
        expect(asking()).toBe(false);
    }
    expect(closed).toHaveLength(0);
    expect(text()).toBe("hello brave new world");
    // Esc while it asks means keep editing too.
    fireEvent.keyDown(document, { key: "Escape" });
    fireEvent.keyDown(document, { key: "Escape" });
    expect(asking()).toBe(false);
    expect(closed).toHaveLength(0);
    fireEvent.keyDown(document, { key: "Escape" });
    fireEvent.click(screen.getByTestId("review-close-discard"));
    expect(closed).toHaveLength(1);
});

// The wiring App.tsx has: a search result closes the search and opens the review.
function Shell() {
    const [searching, setSearching] = useState(false);
    const [review, setReview] = useState<number | null>(null);
    return <>
        <button id="open" onClick={() => setSearching(true)}>open</button>
        <Presence show={searching}>{searching && <LibrarySearch onClose={() => setSearching(false)} onOpenTranscript={id => { setSearching(false); setReview(id); }} onOpenMeeting={() => {}} />}</Presence>
        <Presence show={review !== null}>{review !== null && <TranscriptReview key={review} id={review} onClose={() => setReview(null)} />}</Presence>
    </>;
}

for (const reduced of [false, true]) {
    test(`the window works again after search, a dictation, then close (reduced motion ${reduced})`, async () => {
        motion(reduced);
        document.body.innerHTML = '<div id="root"></div>';
        const root = document.getElementById("root") as HTMLElement;
        root.inert = false;
        render(<Shell />, { container: root });
        fireEvent.click(root.querySelector("#open")!);
        await waitFor(() => expect(document.getElementById("library-hit-0")).toBeTruthy());
        expect(root.inert).toBe(true);
        fireEvent.click(document.getElementById("library-hit-0")!);
        await waitFor(() => expect(screen.getByTestId("review-edit")).toBeDefined());
        await wait(200);
        expect(!!document.getElementById("library-search-dialog")).toBe(false);
        // The review is still open, so the page behind it stays out of reach.
        expect(root.inert).toBe(true);
        fireEvent.click(screen.getByTestId("review-close"));
        await wait(200);
        expect(document.querySelectorAll("[role=dialog]").length).toBe(0);
        expect(root.inert).toBe(false);
    });
}

// A saved edit with both earlier versions, and its recording still on disk.
const edited = { ...record, transcript: "hello edited world", original_transcript: "um hello world",
    cleaned_transcript: "Hello, world.", review_audio_path: "/tmp/clip.wav" };
const replacing = [
    ["review-original", "revise_transcript_history", "um hello world"],
    ["review-cleaned", "revise_transcript_history", "Hello, world."],
    ["review-retranscribe", "retranscribe_transcript_history", { transcript: "hello word", engine: "whisper", model_id: "m" }],
] as const;

async function openEdited(onChanged?: () => void) {
    (globalThis as any).__TAURI_INTERNALS__ = { convertFileSrc: (p: string) => `asset://${p}` };
    backend.handlers.set("get_transcript_history", () => edited);
    const view = render(<TranscriptReview id={7} onClose={() => {}} onChanged={onChanged} />);
    await waitFor(() => expect(screen.getByTestId("review-edit")).toBeDefined());
    return view;
}

for (const [button, command, result] of replacing) {
    test(`${button} asks before it replaces unsaved edits`, async () => {
        backend.handlers.set(command, () => result);
        await openEdited();
        type("words I just typed");
        fireEvent.click(screen.getByTestId(button));
        await wait(20);
        expect(backend.called(command)).toHaveLength(0);
        expect(asking()).toBe(true);
        expect(document.activeElement?.id).toBe("review-close-keep");
        fireEvent.click(screen.getByTestId("review-close-keep"));
        expect(text()).toBe("words I just typed");
        fireEvent.click(screen.getByTestId(button));
        fireEvent.click(screen.getByTestId("review-close-discard"));
        await wait(20);
        expect(backend.called(command)).toHaveLength(1);
        expect(text()).toBe(typeof result === "string" ? result : result.transcript);
    });

    test(`${button} runs at once when nothing is unsaved`, async () => {
        backend.handlers.set(command, () => result);
        await openEdited();
        fireEvent.click(screen.getByTestId(button));
        await wait(20);
        expect(backend.called(command)).toHaveLength(1);
        expect(asking()).toBe(false);
    });

    test(`${button} still refreshes the list when the window is closed before it finishes`, async () => {
        let finish!: (value: unknown) => void;
        backend.handlers.set(command, () => new Promise(resolve => { finish = resolve; }));
        let changed = 0;
        const view = await openEdited(() => { changed += 1; });
        fireEvent.click(screen.getByTestId(button));
        await wait(10);
        view.unmount();
        await act(async () => { finish(result); });
        await wait(20);
        expect(changed).toBe(1);
    });
}

test("there is nothing to copy while the text is empty", async () => {
    await openReview();
    const copy = () => screen.getByTestId("review-copy") as HTMLButtonElement;
    expect(copy().disabled).toBe(false);
    type("  ");
    expect(copy().disabled).toBe(true);
});
