// The Meetings library rendered for real (happy-dom): list rows, the search
// hit line, the row menu from the keyboard, the filter popover, the list's
// nudges and queued recordings, and the open meeting's tabs, title and
// transcript passages.
import "../dom";
import { afterAll, afterEach, beforeEach, expect, mock, test } from "bun:test";
import { backend, installBackend } from "../backend";

await installBackend();
const realWebview = { ...(await import("@tauri-apps/api/webview")) };
mock.module("@tauri-apps/api/webview", () => ({ ...realWebview, getCurrentWebview: () => ({ onDragDropEvent: async () => () => {} }) }));
const { render, screen, waitFor, cleanup, fireEvent, act } = await import("@testing-library/react");
const { MeetingsPanel } = await import("../../../src/meetings/MeetingsPanel");
const { updateSyncDevices, resetSyncDevices } = await import("../../../src/settings/syncDevices");
const { setMyName } = await import("../../../src/meetings/myName");

const summary = (id: number, over: Record<string, unknown> = {}) => ({
    id, session_id: `s${id}`, title: `Meeting ${id}`, platform: "zoom", app_name: "zoom.us", url: "",
    created_at: "2026-09-30T12:00:00Z", duration_ms: 1_860_000, category: "General", speaker_count: 2,
    snippet_preview: "", action_item_count: 0, has_audio: false, ...over,
});
const turn = (speaker_id: string, speaker_name: string, start_ms: number, end_ms: number, text: string, channel = 1) =>
    ({ speaker_id, speaker_name, start_ms, end_ms, channel, text });
const detail = (id: number, over: Record<string, unknown> = {}) => ({
    ...summary(id), audio_path: null, transcript_raw: "", summary: [], action_items: [],
    turns: [turn("speaker_you", "You", 0, 1000, "Hello there.", 0), turn("sam", "Sam", 1200, 3000, "Morning.")],
    ...over,
});
const realMatchMedia = globalThis.matchMedia;
afterAll(() => { (globalThis as any).matchMedia = realMatchMedia; });
// happy-dom's own matchMedia reports no preference; run as Reduce Motion, like the other suites.
(globalThis as any).matchMedia = (query: string) => ({
    matches: query.includes("prefers-reduced-motion: reduce"), media: query,
    addEventListener() {}, removeEventListener() {}, addListener() {}, removeListener() {}, onchange: null, dispatchEvent: () => false,
});
/** Polls until `check` passes. waitFor never returns while a portalled menu is being removed under happy-dom. */
const until = async (check: () => void, ms = 2000) => {
    for (const end = Date.now() + ms; ; await act(async () => { await new Promise(r => setTimeout(r, 15)); })) {
        try { check(); return; } catch (e) { if (Date.now() > end) throw e; }
    }
};
const props = { activeMeeting: null, isRecording: false, isDualChannelRecording: false, onStartDualRecording: () => {}, onStopRecording: () => {} };

let list: any[] = [];
let details = new Map<number, any>();
beforeEach(() => {
    backend.reset();
    resetSyncDevices();
    try { localStorage.clear(); } catch { /* none */ }
    list = [summary(1), summary(2)];
    details = new Map();
    backend.handlers.set("list_meetings", () => list);
    backend.handlers.set("get_meeting_platform_counts", () => []);
    for (const cmd of ["get_meeting_tags", "list_meeting_bookmarks", "suggest_speaker_names", "get_meeting_video_sources", "list_vault_speakers"]) backend.handlers.set(cmd, () => []);
    backend.handlers.set("get_meeting_detail", ({ meetingId }) => details.get(meetingId) ?? detail(meetingId));
});
afterEach(() => cleanup());

// Role queries walk the whole accessibility tree, too slow to poll on this page.
const menuEl = () => document.querySelector<HTMLElement>('[role="menu"]');
const card = (id: number) => screen.getByTestId(`meetings-card-${id}`);
const renderPanel = async () => {
    const view = render(<MeetingsPanel {...props} />);
    await waitFor(() => expect(card(list[0].id)).toBeDefined());
    return view;
};
const rowMeta = (id: number) => [...card(id).querySelectorAll(".meeting-row-meta > span")].map(n => n.textContent);

test("a row reads platform, short duration, people and a No audio badge when the file is gone", async () => {
    list = [
        summary(1, { duration_ms: 1_860_000 }),
        summary(2, { duration_ms: 3_840_000, speaker_count: 1, audio_missing: true }),
        summary(3, { duration_ms: 40_000, platform: "meet" }),
        summary(4, { duration_ms: 7_200_000, platform: "in_person" }),
    ];
    await renderPanel();
    expect(rowMeta(1)).toEqual(["Zoom", expect.any(String), "31 min", "2 people"]);
    expect(rowMeta(2)).toEqual(["Zoom", expect.any(String), "1 h 4 min", "1 person", "No audio"]);
    expect(rowMeta(3)[0]).toBe("Google Meet");
    expect(rowMeta(3)[2]).toBe("40 s");
    // A whole number of hours has no "0 min"; an unknown id reads as words.
    expect(rowMeta(4)[0]).toBe("In person");
    expect(rowMeta(4)[2]).toBe("2 h");
    expect(card(1).querySelector(".meeting-card-audio-missing")).toBeNull();
});

test("a search hit shows when and who said it with the match marked, and opens the meeting there", async () => {
    await renderPanel();
    backend.handlers.set("list_meetings", ({ search }) => search
        ? [summary(2, { match_ms: 65_000, match_speaker: "Sam", match_text: "so the Budget is final now", has_audio: false })]
        : list);
    fireEvent.change(screen.getByTestId("meetings-search-input"), { target: { value: "budget" } });
    const hit = await waitFor(() => screen.getByTestId("meetings-card-match-2"));
    expect(hit.querySelector(".meeting-card-match-time")!.textContent).toBe("▶ 1:05");
    expect(hit.querySelector(".meeting-card-match-speaker")!.textContent).toBe("Sam");
    // The case of the transcript is kept inside the mark.
    expect([...hit.querySelectorAll("mark")].map(m => m.textContent)).toEqual(["Budget"]);
    expect(hit.querySelector(".meeting-card-match-text")!.textContent).toBe("so the Budget is final now");
    expect(hit.getAttribute("title")).toBe("Open the transcript here");
    fireEvent.click(hit);
    await waitFor(() => expect(screen.getByTestId("meetings-tab-transcript").getAttribute("aria-selected")).toBe("true"));
    expect((screen.getByTestId("meetings-detail-title-input") as HTMLInputElement).value).toBe("Meeting 2");
});

test("Shift+F10 and the context-menu key open a row's menu for that meeting without opening it", async () => {
    await renderPanel();
    await waitFor(() => expect((screen.getByTestId("meetings-detail-title-input") as HTMLInputElement).value).toBe("Meeting 1"));
    fireEvent.keyDown(card(2), { key: "F10", shiftKey: true });
    await until(() => expect(menuEl()).not.toBeNull());
    const menu = menuEl()!;
    // Row menu for a meeting that is not open: Open first, Rename…, Delete meeting….
    expect(screen.getByTestId("meetings-menu-open")).toBeDefined();
    expect(menu.textContent).toContain("Rename…");
    expect(menu.textContent).toContain("Delete meeting…");
    expect((screen.getByTestId("meetings-detail-title-input") as HTMLInputElement).value).toBe("Meeting 1");
    fireEvent.keyDown(document, { key: "Escape" });
    await until(() => expect(menuEl()).toBeNull());
    // The open meeting's own row leaves "Open" out.
    fireEvent.keyDown(card(1), { key: "ContextMenu" });
    await until(() => expect(menuEl()).not.toBeNull());
    expect(screen.queryByTestId("meetings-menu-open")).toBeNull();
    // A plain F10 is not a menu key.
    fireEvent.keyDown(document, { key: "Escape" });
    await until(() => expect(menuEl()).toBeNull());
    fireEvent.keyDown(card(2), { key: "F10" });
    await act(async () => { await new Promise(r => setTimeout(r, 10)); });
    expect(menuEl()).toBeNull();
});

test("Open in a row menu opens that meeting", async () => {
    await renderPanel();
    fireEvent.contextMenu(card(2), { clientX: 30, clientY: 40 });
    fireEvent.click(await waitFor(() => screen.getByTestId("meetings-menu-open")));
    await waitFor(() => expect((screen.getByTestId("meetings-detail-title-input") as HTMLInputElement).value).toBe("Meeting 2"));
    await until(() => expect(menuEl()).toBeNull());
});

test("the filter popover opens and closes from its button, and its choice reaches the search", async () => {
    await renderPanel();
    const button = screen.getByTestId("meetings-filter-btn");
    const popover = document.getElementById("meetings-filter-popover")!;
    expect(popover.hidden).toBe(true);
    fireEvent.click(button);
    await waitFor(() => expect(popover.hidden).toBe(false));
    expect(button.getAttribute("aria-expanded")).toBe("true");
    fireEvent.change(screen.getByTestId("meetings-platform-filter"), { target: { value: "Zoom" } });
    await waitFor(() => expect(backend.called("list_meetings").some(c => c.args.platform === "Zoom")).toBe(true));
    expect(button.className).toContain("is-active");
    fireEvent.click(button);
    // Reduce Motion (the test default): it closes at once.
    await waitFor(() => expect(popover.hidden).toBe(true));
});

test("saved platform keys show their display names, once each, in the filter", async () => {
    backend.handlers.set("get_meeting_platform_counts", () => [{ platform: "zoom", count: 3 }, { platform: "meet", count: 2 }, { platform: "in_person", count: 1 }]);
    await renderPanel();
    await waitFor(() => expect(screen.getByTestId("meetings-platform-filter").querySelectorAll("option").length).toBe(4));
    const labels = [...screen.getByTestId("meetings-platform-filter").querySelectorAll("option")].map(o => o.textContent);
    expect(labels).toEqual(["All sources", "Zoom", "Google Meet", "In person"]);
});

test("meetings still named after their files get one nudge, which can be hidden", async () => {
    backend.handlers.set("get_meeting_action_model_status", () => ({ downloaded: true }));
    list = [summary(1, { title: "Recording 12.m4a" }), summary(2, { title: "80-2026-10-19-09-43-30" }), summary(3, { title: "Budget sync" })];
    await renderPanel();
    const nudge = await waitFor(() => screen.getByTestId("file-named-meetings"));
    expect(nudge.textContent).toContain("2 meetings are still named after their files.");
    fireEvent.click(screen.getByTestId("file-named-hide-btn"));
    await waitFor(() => expect(!!screen.queryByTestId("file-named-meetings")).toBe(false));
});

test("one file-named meeting is described in the singular; nothing shows without the naming model", async () => {
    list = [summary(1, { title: "voice memo 3" }), summary(2, { title: "Budget sync" })];
    backend.handlers.set("get_meeting_action_model_status", () => ({ downloaded: false }));
    const first = await renderPanel();
    await act(async () => { await new Promise(r => setTimeout(r, 10)); });
    expect(screen.queryByTestId("file-named-meetings")).toBeNull();
    first.unmount();
    backend.handlers.set("get_meeting_action_model_status", () => ({ downloaded: true }));
    await renderPanel();
    const nudge = await waitFor(() => screen.getByTestId("file-named-meetings"));
    expect(nudge.textContent).toContain("1 meeting is still named after its file.");
});

test("recordings waiting their turn show as Audio saved · waiting to transcribe until they start", async () => {
    backend.handlers.set("get_meeting_import_status", () => ({ running: false, title: "", platform: "", startedAt: 0, queued_recordings: [{ job_id: "j1", title: "Standup" }] }));
    await renderPanel();
    const queued = await waitFor(() => screen.getByTestId("meeting-recording-queued"));
    expect(queued.textContent).toContain("Standup");
    expect(queued.textContent).toContain("Audio saved · waiting to transcribe");
    act(() => backend.emit("meeting-processing-queued", { job_id: "j2", title: "" }));
    await waitFor(() => expect(screen.getAllByTestId("meeting-recording-queued").length).toBe(2));
    expect(screen.getAllByTestId("meeting-recording-queued")[1].textContent).toContain("Meeting recording");
    act(() => backend.emit("meeting-processing-started", { job_id: "j1", title: "Standup", platform: "zoom" }));
    await waitFor(() => expect(screen.getAllByTestId("meeting-recording-queued").length).toBe(1));
    expect(screen.getByTestId("meetings-processing-status").textContent).toContain("Standup");
});

test("a processing meeting's live transcript can be read until the full one is saved", async () => {
    const pieces = [{ start_ms: 0, end_ms: 2000, text: "Let's start with the budget.", catch_up: false }, { start_ms: 65_000, end_ms: 67_000, text: "Ship it Friday.", catch_up: false }];
    backend.handlers.set("get_meeting_live_draft", ({ jobId }) => jobId === "j1" ? pieces : []);
    backend.handlers.set("get_meeting_import_status", () => ({ running: true, title: "Standup", platform: "zoom", startedAt: Date.now(), job_id: "j1", queued_recordings: [{ job_id: "j2", title: "Retro" }] }));
    await renderPanel();
    const read = await waitFor(() => screen.getByTestId("meetings-processing-read-live-btn"));
    // The queued meeting had nothing transcribed live: no button there.
    expect(screen.getByTestId("meeting-recording-queued").querySelector('[data-testid="meetings-queued-read-live-btn"]')).toBeNull();
    fireEvent.click(read);
    const draft = await waitFor(() => screen.getByTestId("live-draft"));
    expect(draft.textContent).toContain("Standup");
    expect(draft.textContent).toContain("Let's start with the budget.");
    expect([...draft.querySelectorAll("time")].map(t => t.textContent)).toEqual(["0:00", "1:05"]);
    // Processing finishes: the saved meeting replaces the live transcript.
    act(() => backend.emit("meeting-processing-finished", { job_id: "j1", meeting_id: 2, error: null }));
    await waitFor(() => expect(!!screen.queryByTestId("live-draft")).toBe(false));
    await waitFor(() => expect(card(2).className).toContain("selected"));
});

test("rows show which computer made them only while syncing is on", async () => {
    list = [summary(1, { origin_device: "dev-laptop" }), summary(2, { origin_device: null })];
    await renderPanel();
    expect(screen.queryAllByTestId("device-chip")).toHaveLength(0);
    act(() => updateSyncDevices({ folder: "/sync", device_id: "dev-desk", devices: [{ id: "dev-laptop", name: "Work laptop", platform: "macos" }, { id: "dev-desk", name: "Desk PC", platform: "windows" }] }));
    await waitFor(() => expect(card(1).querySelector('[data-testid="device-chip"]')?.textContent).toBe("Work laptop"));
    expect(card(2).querySelector('[data-testid="device-chip"]')?.textContent).toBe("Desk PC");
    expect(card(2).querySelector('[data-testid="device-chip"]')?.className).toContain("device-chip--here");
});

test("Escape puts the saved title back instead of saving what was typed; Enter saves", async () => {
    backend.handlers.set("update_meeting_title", ({ title }) => title);
    await renderPanel();
    const input = await waitFor(() => screen.getByTestId("meetings-detail-title-input") as HTMLInputElement);
    await waitFor(() => expect(input.value).toBe("Meeting 1"));
    input.focus();
    fireEvent.change(input, { target: { value: "Typo title" } });
    fireEvent.keyDown(input, { key: "Escape" });
    fireEvent.blur(input);
    await waitFor(() => expect(input.value).toBe("Meeting 1"));
    await act(async () => { await new Promise(r => setTimeout(r, 10)); });
    expect(backend.called("update_meeting_title")).toHaveLength(0);
    fireEvent.change(input, { target: { value: "Q4 budget" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(backend.called("update_meeting_title").map(c => c.args.title)).toEqual(["Q4 budget"]));
});

test("the detail tabs switch with arrows, Home and End, and the Speakers tab counts people but not Background", async () => {
    details.set(1, detail(1, { turns: [
        turn("speaker_you", "You", 0, 1000, "Hello.", 0), turn("sam", "Sam", 1200, 3000, "Morning."),
        turn("background", "Background", 3500, 4000, "(TV)"),
    ] }));
    await renderPanel();
    const tab = (v: string) => screen.getByTestId(`meetings-tab-${v}`);
    await waitFor(() => expect(tab("summary").getAttribute("aria-selected")).toBe("true"));
    expect(tab("speakers").textContent).toBe("Speakers · 2");
    const list = screen.getByTestId("meetings-detail-tablist");
    fireEvent.keyDown(list, { key: "ArrowRight" });
    await waitFor(() => expect(tab("transcript").getAttribute("aria-selected")).toBe("true"));
    expect(document.activeElement).toBe(tab("transcript"));
    expect(screen.getByTestId("meetings-panel-transcript").hidden).toBe(false);
    expect(screen.getByTestId("meetings-panel-summary").hidden).toBe(true);
    fireEvent.keyDown(list, { key: "End" });
    await waitFor(() => expect(tab("speakers").getAttribute("aria-selected")).toBe("true"));
    fireEvent.keyDown(list, { key: "ArrowRight" });
    await waitFor(() => expect(tab("summary").getAttribute("aria-selected")).toBe("true"));
    fireEvent.keyDown(list, { key: "ArrowLeft" });
    await waitFor(() => expect(tab("speakers").getAttribute("aria-selected")).toBe("true"));
    fireEvent.keyDown(list, { key: "Home" });
    await waitFor(() => expect(tab("summary").getAttribute("aria-selected")).toBe("true"));
    // Only the selected tab is in the tab order.
    expect([tab("summary"), tab("transcript"), tab("speakers")].map(t => t.tabIndex)).toEqual([0, -1, -1]);
});

test("the tab underline slides to the selected tab's measured position", async () => {
    // happy-dom does no layout: give each tab a place in the row.
    const proto = (globalThis as any).HTMLElement.prototype;
    const left = Object.getOwnPropertyDescriptor(proto, "offsetLeft"), width = Object.getOwnPropertyDescriptor(proto, "offsetWidth"), height = Object.getOwnPropertyDescriptor(proto, "offsetHeight");
    // The bar sits under the tab itself, wherever the row wraps.
    Object.defineProperty(proto, "offsetHeight", { configurable: true, get() { return this.id in at ? 40 : 0; } });
    const at: Record<string, [number, number]> = { "meetings-tab-summary": [0, 70], "meetings-tab-transcript": [80, 90], "meetings-tab-speakers": [180, 100] };
    Object.defineProperty(proto, "offsetLeft", { configurable: true, get() { return at[this.id]?.[0] ?? 0; } });
    Object.defineProperty(proto, "offsetWidth", { configurable: true, get() { return at[this.id]?.[1] ?? 0; } });
    try {
        await renderPanel();
        const bar = () => document.querySelector(".meeting-tab-indicator") as HTMLElement;
        // A fixed 100px bar, scaled to the tab's width, so only transform animates.
        await waitFor(() => expect(bar().style.transform).toBe("translate(0px, 39px) scaleX(0.7)"));
        expect(bar().style.width).toBe("");
        expect(screen.getByTestId("meetings-detail-tablist").className).toContain("meeting-detail-tabs--sliding");
        fireEvent.click(screen.getByTestId("meetings-tab-speakers"));
        await waitFor(() => expect(bar().style.transform).toBe("translate(180px, 39px) scaleX(1)"));
        expect(bar().style.opacity).toBe("1");
    } finally {
        if (left) Object.defineProperty(proto, "offsetLeft", left); else delete proto.offsetLeft;
        if (width) Object.defineProperty(proto, "offsetWidth", width); else delete proto.offsetWidth;
        if (height) Object.defineProperty(proto, "offsetHeight", height); else delete proto.offsetHeight;
    }
});

const openTranscript = async () => {
    await renderPanel();
    await waitFor(() => expect(screen.getByTestId("meetings-tab-transcript")).toBeDefined());
    fireEvent.click(screen.getByTestId("meetings-tab-transcript"));
    await waitFor(() => expect(screen.getByTestId("meetings-tab-transcript").getAttribute("aria-selected")).toBe("true"));
};

test("a pause of 1.4 s or more between passages is marked; a shorter one is not; searching hides the marks", async () => {
    details.set(1, detail(1, { turns: [
        turn("speaker_you", "You", 0, 1000, "First line.", 0),
        turn("sam", "Sam", 2399, 3000, "After a short pause."),
        turn("speaker_you", "You", 4400, 5000, "After a long pause.", 0),
    ] }));
    await openTranscript();
    await waitFor(() => expect(screen.getByTestId("meetings-turn-2")).toBeDefined());
    expect(screen.queryByTestId("transcript-silence-1")).toBeNull();
    const mark = screen.getByTestId("transcript-silence-2");
    expect(mark.getAttribute("aria-label")).toBe("Silence");
    // No playback is in the pause, so there is no countdown.
    expect(mark.textContent).not.toContain("Next line in");
    fireEvent.change(screen.getByTestId("meetings-transcript-search"), { target: { value: "pause" } });
    await waitFor(() => expect(!!screen.queryByTestId("transcript-silence-2")).toBe(false));
});

test("background passages are hidden by default, counted, and the choice is remembered", async () => {
    details.set(1, detail(1, { turns: [
        turn("speaker_you", "You", 0, 1000, "Hello.", 0),
        turn("background", "Background", 1100, 1500, "Television."),
        turn("sam", "Sam", 1600, 2500, "Morning."),
        turn("background", "Background", 2600, 3000, "Doorbell."),
    ] }));
    await openTranscript();
    const toggle = await waitFor(() => screen.getByTestId("meetings-toggle-background"));
    expect(toggle.textContent).toBe("2 background passages hidden · Show");
    expect(toggle.getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByTestId("meetings-panel-transcript").textContent).not.toContain("Television");
    fireEvent.click(toggle);
    await waitFor(() => expect(screen.getByTestId("meetings-panel-transcript").textContent).toContain("Television"));
    expect(screen.getByTestId("meetings-toggle-background").textContent).toBe("Hide background");
    expect(localStorage.getItem("meeting_hide_background")).toBe("0");
    cleanup();
    await openTranscript();
    await waitFor(() => expect(screen.getByTestId("meetings-toggle-background").textContent).toBe("Hide background"));
});

test("without background passages there is no toggle", async () => {
    await openTranscript();
    await waitFor(() => expect(screen.getByTestId("meetings-turn-0")).toBeDefined());
    expect(screen.queryByTestId("meetings-toggle-background")).toBeNull();
});

test("copying one passage includes the speaker unless Settings turns that off", async () => {
    await openTranscript();
    fireEvent.click(await waitFor(() => screen.getByTestId("meetings-turn-copy-1")));
    await waitFor(() => expect(backend.called("copy_text_to_clipboard")).toHaveLength(1));
    expect(backend.called("copy_text_to_clipboard")[0].args.text).toBe('Sam : "Morning."');
    await waitFor(() => expect(screen.getByTestId("meetings-turn-copy-1").getAttribute("aria-label")).toBe("Copied passage"));
    backend.settings.meeting_copy_speaker_label = false;
    fireEvent.click(screen.getByTestId("meetings-turn-copy-0"));
    await waitFor(() => expect(backend.called("copy_text_to_clipboard")).toHaveLength(2));
    expect(backend.called("copy_text_to_clipboard")[1].args.text).toBe("Hello there.");
});

test("a refused clipboard is reported instead of showing Copied", async () => {
    backend.handlers.set("copy_text_to_clipboard", () => { throw new Error("clipboard busy"); });
    await openTranscript();
    fireEvent.click(await waitFor(() => screen.getByTestId("meetings-turn-copy-1")));
    await waitFor(() => expect(document.body.textContent).toContain("Couldn't copy this passage"));
    expect(screen.getByTestId("meetings-turn-copy-1").getAttribute("aria-label")).toBe("Copy passage spoken by Sam");
});

test("Your name replaces You on passages", async () => {
    await setMyName("Abdullah");
    try {
        await openTranscript();
        await waitFor(() => expect(screen.getByTestId("meetings-turn-speaker-0").textContent).toBe("Abdullah"));
        expect(screen.getByTestId("meetings-turn-speaker-1").textContent).toBe("Sam");
    } finally { await setMyName(""); }
});

test("during playback in a pause, the mark counts down to the next line; the menu key opens a passage's menu", async () => {
    const { TranscriptPassage } = await import("../../../src/meetings/TranscriptPassage");
    const menus: [number, number | null][] = [];
    const noop = () => {};
    const actions = {
        play: noop, showSpeakers: noop, copy: noop, startAssign: noop, setAssignPerson: noop, setAssignName: noop, setAssignAll: noop,
        submitAssign: noop, cancelAssign: noop, toggleExcerpt: noop, registerPassage: noop, registerSilence: noop, openClipMenu: noop,
        openMenu: (i: number, _x: number, _y: number, ms: number | null) => menus.push([i, ms]),
    };
    const block = { ...turn("sam", "Sam", 9000, 10_000, "Back again."), intervals: [] } as any;
    const passage = (countdown: number | null) => <TranscriptPassage block={block} index={3} words={[{ text: "Back", start_ms: 9000, end_ms: 9400 }, { text: "again.", start_ms: 9400, end_ms: 10_000 }] as any}
        labels={undefined} activeWord={null} spoken={false} tone={1} silenceBefore silenceCountdown={countdown} canPlay copied={false}
        excerptMode={false} excerptSelected={false} speakerBusy={false} assign={null} actions={actions} />;
    const view = render(passage(4));
    const mark = screen.getByTestId("transcript-silence-3");
    expect(mark.textContent).toBe("Next line in 4s");
    expect(mark.className).toContain("transcript-silence--active");
    expect(mark.getAttribute("aria-label")).toBe("Silence, next line in 4 seconds");
    view.rerender(passage(null));
    expect(screen.getByTestId("transcript-silence-3").textContent).toBe("");
    fireEvent.keyDown(screen.getByTestId("meetings-word-3-1"), { key: "F10", shiftKey: true });
    fireEvent.keyDown(screen.getByTestId("meetings-turn-3"), { key: "ContextMenu" });
    fireEvent.contextMenu(screen.getByTestId("meetings-word-3-0"));
    expect(menus).toEqual([[3, 9400], [3, null], [3, 9000]]);
});

test("while a call records, a Recording now row heads the list and opens its live transcript", async () => {
    backend.handlers.set("get_meeting_live_transcript", () => ({ active: true, paused: false, position_ms: 12_000, catch_up_done_ms: null, catch_up_total_ms: null,
        pieces: [{ start_ms: 1_000, end_ms: 2_000, text: "Can everyone hear me?", catch_up: false }] }));
    const call = { pid: 1, app_name: "zoom.us", title: "Design review", url: "", platform: "zoom", confidence: 90, should_record: true, is_using_mic: true, is_playing_audio: true };
    render(<MeetingsPanel {...props} activeMeeting={call} isRecording isDualChannelRecording />);
    await waitFor(() => expect(card(1)).toBeDefined());
    const row = screen.getByTestId("meetings-live-row");
    expect(row.textContent).toContain("Design review");
    expect(row.textContent).toContain("Recording now");
    // Nothing else open: the live transcript is the one showing.
    expect(row.className).toContain("selected");
    await waitFor(() => expect(screen.getByTestId("live-transcript").textContent).toContain("Can everyone hear me?"));
    // Open a past meeting; the row and the bar's button both lead back.
    fireEvent.click(card(1));
    await waitFor(() => expect(screen.getByTestId("meetings-live-row").className).not.toContain("selected"));
    await waitFor(() => expect(screen.getByTestId("live-transcript-toggle").textContent).toBe("View live transcript"));
    fireEvent.click(screen.getByTestId("live-transcript-toggle"));
    await waitFor(() => expect(screen.getByTestId("live-transcript")).toBeDefined());
    fireEvent.click(card(1));
    await waitFor(() => expect(!!screen.queryByTestId("live-transcript")).toBe(false));
    fireEvent.click(screen.getByTestId("meetings-live-row"));
    await waitFor(() => expect(screen.getByTestId("meetings-live-row").className).toContain("selected"));
    expect(screen.getByTestId("live-transcript")).toBeDefined();
});

test("a small window opens the live transcript as its own pane, with a way back", async () => {
    backend.handlers.set("get_meeting_live_transcript", () => ({ active: true, paused: false, position_ms: 12_000, catch_up_done_ms: null, catch_up_total_ms: null,
        pieces: [{ start_ms: 1_000, end_ms: 2_000, text: "Can everyone hear me?", catch_up: false }] }));
    const call = { pid: 1, app_name: "zoom.us", title: "Design review", url: "", platform: "zoom", confidence: 90, should_record: true, is_using_mic: true, is_playing_audio: true };
    const { container } = render(<MeetingsPanel {...props} activeMeeting={call} isRecording isDualChannelRecording />);
    await waitFor(() => expect(card(1)).toBeDefined());
    const layout = () => container.querySelector(".meeting-catalog-layout")!;
    // A call that starts recording opens on its live transcript: in a small
    // window that pane replaces the list (the layout marks it as open).
    await waitFor(() => expect(layout().className).toContain("has-selected-meeting"));
    fireEvent.click(screen.getByTestId("meetings-live-back-btn"));
    await waitFor(() => expect(layout().className).not.toContain("has-selected-meeting"));
    // Back on the list, the Recording now row opens it again.
    fireEvent.click(screen.getByTestId("meetings-live-row"));
    await waitFor(() => expect(layout().className).toContain("has-selected-meeting"));
    // So does the live bar's button.
    fireEvent.click(screen.getByTestId("meetings-live-back-btn"));
    await waitFor(() => expect(screen.getByTestId("live-transcript-toggle").textContent).toBe("View live transcript"));
    fireEvent.click(screen.getByTestId("live-transcript-toggle"));
    await waitFor(() => expect(layout().className).toContain("has-selected-meeting"));
});

test("no Recording now row without a call being recorded", async () => {
    await renderPanel();
    expect(screen.queryByTestId("meetings-live-row")).toBeNull();
});

test("Archive in a row menu moves the meeting to the Archived view, where Unarchive brings it back", async () => {
    let archived = new Set<number>();
    const all = [summary(1), summary(2)];
    backend.handlers.set("list_meetings", ({ archived: wantArchived }) =>
        all.filter(m => archived.has(m.id) === !!wantArchived).map(m => ({ ...m, archived: archived.has(m.id) })));
    backend.handlers.set("set_meeting_archived", ({ meetingId, archived: on }) => {
        archived = new Set(archived); if (on) archived.add(meetingId); else archived.delete(meetingId);
        return null;
    });
    render(<MeetingsPanel {...props} />);
    await waitFor(() => expect(card(2)).toBeDefined());
    expect(backend.called("list_meetings")[0].args.archived).toBe(false);

    fireEvent.contextMenu(card(2), { clientX: 30, clientY: 40 });
    fireEvent.click(await waitFor(() => screen.getByTestId("meetings-menu-archive")));
    await waitFor(() => expect(backend.called("set_meeting_archived")[0]?.args).toEqual({ meetingId: 2, archived: true }));
    await until(() => expect(screen.queryByTestId("meetings-card-2")).toBeNull());
    expect(card(1)).toBeDefined();

    fireEvent.click(screen.getByTestId("meetings-filter-btn"));
    fireEvent.change(screen.getByTestId("meetings-archive-view"), { target: { value: "archived" } });
    await until(() => expect(card(2)).toBeDefined());
    expect(screen.queryByTestId("meetings-card-1")).toBeNull();
    expect(screen.getByTestId("meetings-archive-banner")).toBeDefined();
    expect(screen.getByTestId("meetings-filter-btn").className).toContain("is-active");

    fireEvent.contextMenu(card(2), { clientX: 30, clientY: 40 });
    const item = await waitFor(() => screen.getByTestId("meetings-menu-archive"));
    expect(item.textContent).toBe("Unarchive");
    fireEvent.click(item);
    await waitFor(() => expect(backend.called("set_meeting_archived")[1]?.args).toEqual({ meetingId: 2, archived: false }));
    await until(() => expect(screen.queryByTestId("meetings-card-2")).toBeNull());

    fireEvent.click(screen.getByTestId("meetings-archive-back"));
    await until(() => expect(card(2)).toBeDefined());
    expect(card(1)).toBeDefined();
});

test("copying your own passage names you the way the screen does", async () => {
    await setMyName("Abdullah");
    try {
        await openTranscript();
        const copy = await waitFor(() => screen.getByTestId("meetings-turn-copy-0"));
        await waitFor(() => expect(screen.getByTestId("meetings-turn-speaker-0").textContent).toBe("Abdullah"));
        expect(copy.getAttribute("aria-label")).toBe("Copy passage spoken by Abdullah");
        fireEvent.click(copy);
        await waitFor(() => expect(backend.called("copy_text_to_clipboard")).toHaveLength(1));
        fireEvent.contextMenu(screen.getByTestId("meetings-turn-0"), { clientX: 10, clientY: 10 });
        fireEvent.click(await waitFor(() => screen.getByTestId("passage-menu-copy")));
        await waitFor(() => expect(backend.called("copy_text_to_clipboard")).toHaveLength(2));
        expect(backend.called("copy_text_to_clipboard").map(c => c.args.text)).toEqual(['Abdullah : "Hello there."', 'Abdullah : "Hello there."']);
    } finally { await setMyName(""); }
});

test("a copied passage keeps its own quotes and line breaks as they read", async () => {
    details.set(1, detail(1, { turns: [turn("sam", "Sam", 1200, 3000, 'She said "ship it" \\ today.')] }));
    await openTranscript();
    fireEvent.click(await waitFor(() => screen.getByTestId("meetings-turn-copy-0")));
    await waitFor(() => expect(backend.called("copy_text_to_clipboard")).toHaveLength(1));
    expect(backend.called("copy_text_to_clipboard")[0].args.text).toBe('Sam : "She said "ship it" \\ today."');
});

test("speaker pickers, merge undo and search hits use your name where the transcript does", async () => {
    details.set(1, detail(1, { merges: [{ id: 3, from_speaker_name: "Speaker 2", into_speaker_name: "You" }] }));
    await setMyName("Abdullah");
    const options = (testId: string) => [...screen.getByTestId(testId).querySelectorAll("option")].map(o => o.textContent);
    try {
        await openTranscript();
        fireEvent.click(await waitFor(() => screen.getByTestId("meetings-turn-assign-1")));
        await waitFor(() => expect(options("meetings-assign-person-1")).toContain("Abdullah"));
        fireEvent.click(screen.getByTestId("meetings-tab-speakers"));
        await waitFor(() => expect(options("meetings-merge-select-sam")).toContain("Abdullah"));
        expect(screen.getByTestId("meetings-undo-merge-btn").textContent).toBe("Undo merge: Speaker 2 → Abdullah");
        backend.handlers.set("list_meetings", ({ search }) => search ? [summary(2, { match_ms: 0, match_speaker: "You", match_text: "Hello there." })] : list);
        fireEvent.change(screen.getByTestId("meetings-search-input"), { target: { value: "hello" } });
        const hit = await waitFor(() => screen.getByTestId("meetings-card-match-2"));
        expect(hit.querySelector(".meeting-card-match-speaker")!.textContent).toBe("Abdullah");
    } finally { await setMyName(""); }
});

test("finding in a transcript by your name keeps your passages, as \"you\" still does", async () => {
    await setMyName("Abdullah");
    const find = async (value: string) => {
        fireEvent.change(screen.getByTestId("meetings-transcript-search"), { target: { value } });
        await waitFor(() => expect(screen.queryByTestId("meetings-turn-1") === null).toBe(true));
        return screen.queryByTestId("meetings-turn-0") !== null;
    };
    try {
        await openTranscript();
        await waitFor(() => screen.getByTestId("meetings-turn-1"));
        expect(await find("abdul")).toBe(true);
        expect(await find("you")).toBe(true);
    } finally { await setMyName(""); }
});

test("before the list is first read a row-shaped skeleton shows, never the empty message", async () => {
    let answer: (rows: any[]) => void = () => {};
    backend.handlers.set("list_meetings", () => new Promise(resolve => { answer = resolve; }));
    render(<MeetingsPanel {...props} />);
    await act(async () => { await new Promise(r => setTimeout(r, 20)); });
    expect(screen.getByTestId("meetings-list-skeleton").querySelectorAll(".meeting-skeleton-row").length).toBeGreaterThan(0);
    expect(document.body.textContent).not.toContain("No meetings yet");
    expect(document.body.textContent).not.toContain("Select a meeting");
    expect(document.body.textContent).not.toContain("0 meetings");
    await act(async () => { answer([]); await new Promise(r => setTimeout(r, 20)); });
    expect(screen.queryByTestId("meetings-list-skeleton")).toBeNull();
    expect(document.body.textContent).toContain("No meetings yet");
});
