// The Meetings view when something moved underneath it: a search hit that was
// already opened, a speaker who got a new id, a trim, a library that can't be read.
import "../dom";
import { afterEach, beforeEach, expect, mock, test } from "bun:test";
import { useState } from "react";
import { backend, installBackend } from "../backend";

await installBackend();
const realWebview = { ...(await import("@tauri-apps/api/webview")) };
mock.module("@tauri-apps/api/webview", () => ({ ...realWebview, getCurrentWebview: () => ({ onDragDropEvent: async () => () => {} }) }));
const { render, screen, waitFor, cleanup, fireEvent, act } = await import("@testing-library/react");
const { MeetingsPanel } = await import("../../../src/meetings/MeetingsPanel");
const { TranscriptFeed } = await import("../../../src/dictation/TranscriptFeed");
const { videoAt } = await import("../../../src/meetings/MeetingVideo");
type MeetingFocus = import("../../../src/shared/LibrarySearch").MeetingFocus;

const globals = globalThis as any;
const saved = { matchMedia: globals.matchMedia, Audio: globals.Audio, internals: globals.window.__TAURI_INTERNALS__ };
const played: { src: string; at: number }[] = [];
class FakeAudio {
    currentTime = 0; readyState = 1; duration = 100; paused = true; playbackRate = 1; volume = 1; onplay?: () => void;
    constructor(readonly src: string) {}
    load() {} pause() { this.paused = true; } addEventListener() {} removeEventListener() {}
    async play() { this.paused = false; played.push({ src: this.src, at: this.currentTime }); this.onplay?.(); }
}
const summary = (id: number) => ({ id, session_id: `s${id}`, title: `Meeting ${id}`, platform: "zoom", app_name: "zoom.us", url: "",
    created_at: "2026-09-30T12:00:00Z", duration_ms: durations.get(id) ?? 1_860_000, category: "General", speaker_count: 2, snippet_preview: "", action_item_count: 0, has_audio: true });
const turn = (speaker_id: string, speaker_name: string, start_ms: number, end_ms: number, text: string, channel = 1) => ({ speaker_id, speaker_name, start_ms, end_ms, channel, text });
let turns: ReturnType<typeof turn>[];
let durations: Map<number, number>;
let bookmarks: { id: string; at_ms: number; label: string }[];
const props = { activeMeeting: null, isRecording: false, isDualChannelRecording: false, onStartDualRecording: () => {}, onStopRecording: () => {} } as any;
const settle = (ms = 60) => act(async () => { await new Promise(r => setTimeout(r, ms)); });
const title = () => (screen.queryByTestId("meetings-detail-title-input") as HTMLInputElement | null)?.value;
const shows = (id: number) => waitFor(() => expect(title()).toBe(`Meeting ${id}`));

beforeEach(() => {
    backend.reset();
    globals.matchMedia = (q: string) => ({ matches: q.includes("reduce"), media: q, addEventListener() {}, removeEventListener() {} });
    globals.Audio = FakeAudio;
    globals.window.__TAURI_INTERNALS__ = { ...saved.internals, convertFileSrc: (p: string) => `asset://${p}` };
    played.length = 0;
    durations = new Map();
    bookmarks = [];
    turns = [turn("speaker_you", "You", 0, 1000, "Hello there.", 0), turn("sam", "Sam", 1200, 3000, "Morning.")];
    backend.handlers.set("list_meetings", () => [summary(1), summary(2), summary(3)]);
    for (const c of ["get_meeting_platform_counts", "get_meeting_tags", "suggest_speaker_names", "get_meeting_video_sources", "list_speaker_vault"]) backend.handlers.set(c, () => []);
    backend.handlers.set("list_meeting_bookmarks", () => bookmarks);
    backend.handlers.set("get_meeting_detail", ({ meetingId }) => ({ ...summary(meetingId), audio_path: `/a/${meetingId}.wav`, transcript_raw: "", summary: [], action_items: [], turns }));
});
afterEach(() => {
    cleanup();
    globals.matchMedia = saved.matchMedia;
    globals.Audio = saved.Audio;
    globals.window.__TAURI_INTERNALS__ = saved.internals;
});

/** Holds the opened search hit, as App does. */
function Panel({ focus }: { focus: MeetingFocus }) {
    const [request, setRequest] = useState<MeetingFocus | null>(focus);
    const [shown, setShown] = useState(true);
    return <>
        <button data-testid="toggle-window" onClick={() => setShown(v => !v)} />
        {shown && <MeetingsPanel {...props} focusRequest={request} onFocusHandled={() => setRequest(null)} />}
    </>;
}

test("a search hit plays its moment once: other meetings, and coming back to it, stay quiet", async () => {
    render(<Panel focus={{ id: 2, startMs: 45_000, request: 1 }} />);
    await shows(2);
    await settle();
    expect(played).toEqual([{ src: "asset:///a/2.wav", at: 45 }]);
    played.length = 0;
    for (const id of [1, 2, 3]) {
        fireEvent.click(screen.getByTestId(`meetings-card-${id}`));
        await shows(id);
        await settle();
        expect(played).toEqual([]);
        expect(screen.getByTestId("meetings-tab-transcript").getAttribute("aria-selected")).toBe("false");
    }
    // The panel is taken down a minute after the window is hidden, and built again.
    fireEvent.click(screen.getByTestId("toggle-window"));
    fireEvent.click(screen.getByTestId("toggle-window"));
    await waitFor(() => expect(!!title()).toBe(true));
    await settle();
    expect(played).toEqual([]);
});

const nameFirstSpeaker = async (name: string) => {
    turns = [turn("speaker_remote_1", "Speaker 1", 0, 5000, "I will send the notes."), turn("speaker_remote_2", "Speaker 2", 6000, 11000, "And I will check them.")];
    // As the backend does with the speaker model installed: a named voice gets its vault id.
    backend.handlers.set("rename_speaker", ({ speakerId, newName }) => {
        turns = turns.map(t => t.speaker_id === speakerId ? { ...t, speaker_id: "person_new", speaker_name: newName } : t);
        return null;
    });
    render(<MeetingsPanel {...props} />);
    await shows(1);
    fireEvent.click(screen.getByTestId("meetings-tab-speakers"));
    fireEvent.click(await waitFor(() => screen.getByTestId("meetings-name-speakers-btn")));
    fireEvent.change(await waitFor(() => screen.getByTestId("speaker-naming-name")), { target: { value: name } });
    fireEvent.click(screen.getByTestId("speaker-naming-save"));
    await waitFor(() => expect(screen.getByTestId("speaker-naming-dialog").textContent).toContain("2 of 2"));
};

test("\"Same person as\" someone just named joins them, whatever id they have now", async () => {
    backend.handlers.set("merge_meeting_speakers", ({ fromSpeakerId, intoSpeakerId }) => {
        const into = turns.find(t => t.speaker_id === intoSpeakerId);
        if (!into) throw "That speaker is no longer in this meeting";
        turns = turns.map(t => t.speaker_id === fromSpeakerId ? { ...t, speaker_id: into.speaker_id, speaker_name: into.speaker_name } : t);
        return null;
    });
    await nameFirstSpeaker("Alice");
    fireEvent.click(screen.getByTestId("speaker-naming-same-as").querySelector("button")!);
    await waitFor(() => expect(turns.map(t => t.speaker_name)).toEqual(["Alice", "Alice"]));
    await waitFor(() => expect(!!screen.queryByTestId("speaker-naming-dialog")).toBe(false));
});

test("a merge that fails keeps the naming dialog on that speaker and says why", async () => {
    backend.handlers.set("merge_meeting_speakers", () => { throw "database is locked"; });
    await nameFirstSpeaker("Alice");
    fireEvent.click(screen.getByTestId("speaker-naming-same-as").querySelector("button")!);
    await waitFor(() => expect(screen.getByTestId("speaker-naming-dialog").textContent).toContain("database is locked"));
    expect(screen.getByTestId("speaker-naming-dialog").textContent).toContain("2 of 2");
});

test("after a trim, bookmarks show and play their new times", async () => {
    bookmarks = [{ id: "a", at_ms: 600_000, label: "Budget" }];
    backend.handlers.set("trim_meeting", ({ startMs }) => {
        bookmarks = bookmarks.map(m => ({ ...m, at_ms: m.at_ms - startMs }));
        durations.set(1, 1_560_000);
        return { duration_ms: 1_560_000, removed_ms: 300_000, removed_turns: 0, original_kept: null };
    });
    render(<MeetingsPanel {...props} />);
    await shows(1);
    await waitFor(() => expect(!!document.querySelector(".bookmark-chip")).toBe(true));
    fireEvent.change(screen.getByTestId("meeting-trim-start"), { target: { value: "5:00" } });
    fireEvent.click(screen.getByTestId("meeting-trim-btn"));
    fireEvent.click(screen.getByTestId("meeting-trim-btn"));
    await waitFor(() => expect(document.querySelector(".bookmark-chip")?.textContent).toContain("5:00"));
    fireEvent.click(document.querySelector(".bookmark-chip button, button.bookmark-chip")!);
    await waitFor(() => expect(played.at(-1)?.at).toBe(300));
});

test("a video whose start was trimmed off is found by its place in the file", () => {
    const source = (offset_ms: number, path = "/a.mp4") => ({ path, name: "a", duration_ms: 20_000, offset_ms }) as any;
    const sources = [source(-3_000), source(17_000, "/b.mp4")];
    expect(videoAt(sources, 0)?.path).toBe("/a.mp4");
    expect(videoAt(sources, 16_999)?.path).toBe("/a.mp4");
    expect(videoAt(sources, 17_000)?.path).toBe("/b.mp4");
    // Trimmed away completely.
    expect(videoAt([source(-20_000)], 0)).toBeUndefined();
});

const unreadable = () => { throw "unable to open database file"; };

test("a library that can't be read says so and can be tried again", async () => {
    backend.handlers.set("list_meetings", unreadable);
    render(<MeetingsPanel {...props} />);
    const error = await waitFor(() => screen.getByTestId("meetings-load-error"));
    expect(error.textContent).toContain("unable to open database file");
    expect(document.body.textContent).not.toContain("No meetings yet");
    backend.handlers.set("list_meetings", () => [summary(1)]);
    fireEvent.click(screen.getByTestId("meetings-load-retry"));
    await shows(1);
    expect(!!screen.queryByTestId("meetings-load-error")).toBe(false);
});

test("dictation history that can't be read says so and can be tried again", async () => {
    backend.handlers.set("list_transcript_history", unreadable);
    render(<TranscriptFeed {...({} as any)} />);
    const error = await waitFor(() => screen.getByTestId("feed-load-error"));
    expect(error.textContent).toContain("unable to open database file");
    expect(!!screen.queryByTestId("feed-empty-state")).toBe(false);
    backend.handlers.set("list_transcript_history", () => []);
    fireEvent.click(screen.getByTestId("feed-load-retry"));
    await waitFor(() => expect(!!screen.queryByTestId("feed-empty-state")).toBe(true));
    expect(!!screen.queryByTestId("feed-load-error")).toBe(false);
});

test("a voice suggestion goes once that speaker has a name", async () => {
    turns = [turn("speaker_2", "Speaker 2", 0, 1000, "Morning."), turn("speaker_3", "Speaker 3", 1200, 3000, "Hi.")];
    // The backend still offers a renamed speaker: it looks only at who is in the voice vault.
    backend.handlers.set("suggest_speaker_names", () => turns.map(t => (
        { speaker_id: t.speaker_id, speaker_name: t.speaker_name, person_id: "v_dana", person_name: "Dana", similarity: 0.62, clip_path: null })));
    backend.handlers.set("rename_speaker", ({ speakerId, newName }) => {
        turns = turns.map(t => t.speaker_id === speakerId ? { ...t, speaker_name: newName } : t);
        return null;
    });
    render(<MeetingsPanel {...props} />);
    await shows(1);
    fireEvent.click(screen.getByTestId("meetings-tab-speakers"));
    await waitFor(() => expect(!!screen.queryByTestId("speaker-suggestion-speaker_2")).toBe(true));
    fireEvent.click(document.querySelector<HTMLButtonElement>('button[title="Rename speaker"]')!);
    const input = document.querySelector<HTMLInputElement>(".meeting-speaker-card input[type=text]")!;
    fireEvent.change(input, { target: { value: "Bob" } });
    fireEvent.click(document.querySelector<HTMLInputElement>(".meeting-speaker-oneoff input")!);
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(backend.called("rename_speaker")).toHaveLength(1));
    await settle();
    expect(!!screen.queryByTestId("speaker-suggestion-speaker_2")).toBe(false);
    expect(!!screen.queryByTestId("speaker-suggestion-speaker_3")).toBe(true);
    expect(backend.called("suggest_speaker_names")).toHaveLength(2);
});

test("deleting the last meeting of the filtered source shows every source again", async () => {
    let meetings = [summary(1), { ...summary(2), platform: "meet" }];
    backend.handlers.set("list_meetings", ({ platform }) => meetings.filter(m => !platform || m.platform === platform));
    backend.handlers.set("get_meeting_platform_counts", () => meetings.map(m => ({ platform: m.platform, count: 1 })));
    backend.handlers.set("delete_meeting", ({ meetingId }) => { meetings = meetings.filter(m => m.id !== meetingId); return null; });
    render(<MeetingsPanel {...props} />);
    await shows(1);
    fireEvent.change(screen.getByTestId("meetings-platform-filter"), { target: { value: "meet" } });
    await shows(2);
    fireEvent.click(screen.getByTestId("meetings-more-btn"));
    fireEvent.click(await waitFor(() => screen.getByTestId("meetings-panel-button-17")));
    fireEvent.click(await waitFor(() => screen.getByTestId("meetings-delete-confirm-btn")));
    await waitFor(() => expect(!!screen.queryByTestId("meetings-card-1")).toBe(true));
    expect((screen.getByTestId("meetings-platform-filter") as HTMLSelectElement).value).toBe("All");
    expect(backend.called("list_meetings").at(-1)!.args.platform).toBeNull();
});

test("a search hit doesn't play again after reading an import's draft", async () => {
    render(<Panel focus={{ id: 2, startMs: 45_000, request: 1 }} />);
    await shows(2);
    await settle();
    expect(played).toEqual([{ src: "asset:///a/2.wav", at: 45 }]);
    played.length = 0;
    act(() => {
        backend.emit("meeting-processing-started", { job_id: "j1", title: "Import", platform: "Imported recording" });
        backend.emit("meeting-processing-preview", { title: "Import", model_id: "m", paragraphs: [{ start_ms: 0, end_ms: 1000, text: "Early words" }], completed_ms: 1000, total_ms: 3000 });
    });
    fireEvent.click(await waitFor(() => screen.getByTestId("meetings-processing-read-transcript-btn")));
    await waitFor(() => expect(!!screen.queryByTestId("meeting-import-preview")).toBe(true));
    fireEvent.click(screen.getByTestId("meetings-draft-back-btn"));
    await shows(2);
    await settle();
    expect(played).toEqual([]);
});

test("a meeting that can't be opened says so, and can be tried again", async () => {
    const readDetail = backend.handlers.get("get_meeting_detail")!;
    backend.handlers.set("get_meeting_detail", unreadable);
    render(<MeetingsPanel {...props} />);
    await waitFor(() => expect(document.body.textContent).toContain("Couldn't open this meeting"));
    expect(document.body.textContent).toContain("unable to open database file");
    expect(document.body.textContent).not.toContain("Select a meeting to view transcript");
    expect(!!screen.queryByTestId("meetings-detail-back-btn")).toBe(true);
    backend.handlers.set("get_meeting_detail", readDetail);
    fireEvent.click(screen.getByTestId("meetings-detail-retry"));
    await shows(1);
    expect(document.body.textContent).not.toContain("Couldn't open this meeting");
});

test("ticking a task in My tasks leaves the open meeting's checkboxes working", async () => {
    // Stored action items, kept and checked the way the backend does it.
    let items = [{ id: "a", task: "Send the report", assignee: "You", status: "todo" }, { id: "b", task: "Book the room", assignee: "You", status: "todo" }];
    backend.handlers.set("get_meeting_detail", ({ meetingId }) => ({ ...summary(meetingId), audio_path: null, transcript_raw: "", summary: [], action_items: structuredClone(items), turns }));
    backend.handlers.set("list_my_action_items", () => items.map(item => ({ meeting_id: 1, meeting_title: "Meeting 1", meeting_created_at: "2026-09-30T12:00:00Z", item: { ...item } })));
    backend.handlers.set("set_action_item_status", ({ itemId, status }) => { items = items.map(i => i.id === itemId ? { ...i, status } : i); return null; });
    backend.handlers.set("save_meeting_action_items", ({ expectedActionItems, actionItems }) => {
        if (JSON.stringify(expectedActionItems) !== JSON.stringify(items)) throw "Action items changed while you were reviewing. Reload this meeting before saving.";
        items = actionItems;
        return null;
    });
    render(<MeetingsPanel {...props} />);
    await shows(1);
    fireEvent.click(screen.getByTestId("meetings-my-tasks-btn"));
    await waitFor(() => expect(!!screen.queryByTestId("my-task-check-1-a")).toBe(true));
    // Open the meeting again from the list; My tasks stays open beside it.
    fireEvent.click(screen.getByTestId("meetings-card-1"));
    await waitFor(() => expect(!!screen.queryByTestId("meetings-action-b")).toBe(true));
    fireEvent.click(screen.getByTestId("my-task-check-1-a"));
    await settle();
    expect((screen.getByTestId("meetings-action-a") as HTMLInputElement).checked).toBe(true);
    fireEvent.click(screen.getByTestId("meetings-action-b"));
    await settle();
    expect(document.querySelector("#meetings-panel-p-3")?.textContent ?? "").toBe("");
    expect(items.map(i => i.status)).toEqual(["done", "done"]);
});

test("My tasks that can't be read says so, not that nothing is assigned", async () => {
    backend.handlers.set("list_my_action_items", unreadable);
    render(<MeetingsPanel {...props} />);
    await shows(1);
    fireEvent.click(screen.getByTestId("meetings-my-tasks-btn"));
    const card = await waitFor(() => screen.getByTestId("my-tasks"));
    await waitFor(() => expect(card.textContent).toContain("unable to open database file"));
    expect(card.textContent).not.toContain("Nothing is assigned to you yet");
});

test("L skips forward before the recording has been played", async () => {
    render(<MeetingsPanel {...props} />);
    await shows(1);
    await settle();
    fireEvent.keyDown(window, { key: "l" });
    await waitFor(() => expect((screen.getByTestId("meetings-audio-scrubber") as HTMLInputElement).value).toBe("10"));
    expect(played).toEqual([]);
});

test("a meeting renamed by Suggest names shows the new title on its open page", async () => {
    let name = "80-2026-10-19-09-43-30";
    backend.handlers.set("list_meetings", () => [{ ...summary(1), title: name }]);
    backend.handlers.set("get_meeting_detail", () => ({ ...summary(1), title: name, audio_path: null, transcript_raw: "", summary: [], action_items: [], turns }));
    backend.handlers.set("get_meeting_action_model_status", () => ({ downloaded: true }));
    backend.handlers.set("suggest_meeting_title", () => "Launch planning");
    backend.handlers.set("update_meeting_title", ({ title }) => { name = title; return title; });
    render(<MeetingsPanel {...props} />);
    await waitFor(() => expect(title()).toBe("80-2026-10-19-09-43-30"));
    fireEvent.click(await waitFor(() => screen.getByTestId("file-named-suggest-btn")));
    fireEvent.click(await waitFor(() => screen.getByTestId("bulk-name-use-1")));
    await waitFor(() => expect(title()).toBe("Launch planning"));
});
