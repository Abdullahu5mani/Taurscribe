import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";

const listeners = new Map<string, (event: any) => void>();
const calls: { cmd: string; args: any }[] = [];
let detail: any;
let pendingDetail: Promise<any> | null = null;
let invokeOverride: ((cmd: string, args: any) => Promise<any> | undefined) | null = null;
let deferListeners = false;
const registrations: (() => void)[] = [];
const subscriptions = new Map<string, Set<(event: any) => void>>();
const playPlans: Promise<void>[] = [];

const summary = (id: number) => ({
    id, session_id: `call_${id}`, title: `Meeting ${id}`, platform: "meet",
    app_name: "Chrome", url: "", created_at: "2026-09-30T12:00:00Z",
    duration_ms: id === 1 ? 120000 : 60000, category: "General",
    speaker_count: 1, snippet_preview: "", action_item_count: 0, has_audio: true,
});
const makeDetail = (id: number, text = "Original transcript") => ({
    ...summary(id), audio_path: `/meeting${id}.webm`, transcript_raw: text,
    summary: [text], action_items: [],
    turns: [{ speaker_id: "you", speaker_name: "You", start_ms: 0, end_ms: 1000, channel: 0, text }],
});
const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({
    ...realCore,
    convertFileSrc: (path: string) => path,
    invoke: async (cmd: string, args: any) => {
        if (cmd === "copy_text_to_clipboard") return navigator.clipboard.writeText(args.text);
        calls.push({ cmd, args });
        const override = invokeOverride?.(cmd, args);
        if (override) return override;
        if (cmd === "get_meeting_import_status") return null;
        if (cmd === "list_meetings") return [summary(1), summary(2)];
        if (cmd === "get_meeting_platform_counts") return [];
        if (cmd === "get_meeting_detail") {
            return args.meetingId === 1 ? pendingDetail ?? detail : makeDetail(args.meetingId);
        }
        throw new Error(cmd);
    },
}));
const realEvent = { ...(await import("@tauri-apps/api/event")) };
mock.module("@tauri-apps/api/event", () => ({
    ...realEvent,
    listen: async (name: string, callback: (event: any) => void) => {
        listeners.set(name, callback);
        const active = subscriptions.get(name) ?? new Set();
        active.add(callback);
        subscriptions.set(name, active);
        const unlisten = () => {
            active.delete(callback);
            if (listeners.get(name) === callback) {
                const remaining = [...active];
                if (remaining.length) listeners.set(name, remaining[remaining.length - 1]);
                else listeners.delete(name);
            }
        };
        if (deferListeners) await new Promise<void>(resolve => registrations.push(resolve));
        return unlisten;
    },
}));
let savePath: string | null = null;
const saveRequests: any[] = [];
let confirmAnswer = false;
const confirmRequests: { message: string; options: any }[] = [];
const realDialog = { ...(await import("@tauri-apps/plugin-dialog")) };
mock.module("@tauri-apps/plugin-dialog", () => ({
    ...realDialog,
    save: async (options: any) => { saveRequests.push(options); return savePath; },
    ask: async (message: string, options: any) => { confirmRequests.push({ message, options }); return confirmAnswer; },
}));
(globalThis as any).window = { innerWidth: 1000 };

const audios: FakeAudio[] = [];
class FakeAudio {
    currentTime = 0;
    readyState = 0;
    onloadedmetadata!: () => void;
    duration = 120;
    paused = true;
    playbackRate = 1;
    ontimeupdate!: () => void;
    onended!: () => void;
    onerror!: () => void;
    constructor(public src: string) { if(src==="/continued.webm")this.duration=180; audios.push(this); }
    pause() { this.paused = true; }
    async play() { if(this.readyState===0){this.readyState=1;this.onloadedmetadata?.();} this.paused = false; await (playPlans.shift() ?? Promise.resolve()); }
}
(globalThis as any).Audio = FakeAudio;
const { MeetingsPanel: Panel } = await import("../../../src/meetings/MeetingsPanel");
// The hook harness only runs hooks in the function it calls. These children own
// hooks now, so expand them while that runtime is still active.
function materialize(node: any): any {
  if (node == null || typeof node !== "object") return node;
  if (Array.isArray(node)) return node.map(materialize);
  const type = node.type?.type ?? node.type;
  if (typeof type === "function" && (type.name === "MeetingLibrary" || type.name === "MeetingDetail" || type.name === "MeetingActionsMenu" || type.name === "MeetingDetailSummaryTab" || type.name === "MeetingDetailTranscriptTab" || type.name === "MeetingDetailSpeakersTab" || type.name === "ExcerptToolbar" || type.name === "PassageMenuItems"))
    return materialize(type(node.props));
  const children = node.props?.children;
  if (children == null) return node;
  const next = materialize(children);
  return next === children ? node : { ...node, props: { ...node.props, children: next } };
}
const MeetingsPanel = (props: any) => materialize(Panel(props));
const { MeetingAudioDock } = await import("../../../src/meetings/MeetingAudioDock");
const { MeetingToolsTab } = await import("../../../src/meetings/MeetingToolsTab");
const { TranscriptPassage } = await import("../../../src/meetings/TranscriptPassage");
const { DeleteMeetingDialog } = await import("../../../src/meetings/DeleteMeetingDialog");
const { MeetingMenu, Item: MenuItem } = await import("../../../src/meetings/MeetingMenu");
// Stateless parts of the panel, rendered in place so their controls can be found.
const INLINE = new Set<unknown>([MeetingAudioDock, MeetingToolsTab, TranscriptPassage, MeetingMenu, MenuItem]);
// Calls a stateless component, or the one inside React.memo.
const expand = (node: any) => (node.type.type ?? node.type)(node.props);
const { MeetingLiveMeters } = await import("../../../src/meetings/MeetingsPanelParts");
const { levelToPercent } = await import("../../../src/shared/audioLevel");
const { announceMeetingModel } = await import("../../../src/meetings/meetingModel");
const props = {
    activeMeeting: null, isRecording: false, isDualChannelRecording: false,
    onStartDualRecording: () => {}, onStopRecording: () => {},
};
const nodes = (root: any): any[] => {
    if (root == null || typeof root !== "object") return [];
    if (Array.isArray(root)) return root.flatMap(nodes);
    if (INLINE.has(root.type)) return [root, ...nodes(expand(root))];
    return [root, ...nodes(root.props?.children)];
};
const byTest = (root: any, id: string) => nodes(root).find(node => node.props?.["data-testid"] === id);
const textOf = (root: any): string => {
    if (root == null || typeof root === "boolean") return "";
    if (typeof root !== "object") return String(root);
    if (Array.isArray(root)) return root.map(textOf).join(" ");
    if (INLINE.has(root.type)) return textOf(expand(root));
    return textOf(root.props?.children);
};
const select = (root: any, id: number) => {
    const card = nodes(root).find(node => node.key === String(id) && String(node.props?.className).includes("meeting-list-card"));
    expect(card).toBeDefined();
    card.props.onClick();
};
const finished = () => listeners.get("meeting-processing-finished")!({ payload: { meeting_id: 1, error: null } });
const render = () => renderHook(() => MeetingsPanel(props));

beforeEach(() => {
    calls.length = 0;
    listeners.clear();
    audios.length = 0;
    pendingDetail = null;
    detail = makeDetail(1);
    invokeOverride = null;
    deferListeners = false;
    registrations.length = 0;
    subscriptions.clear();
    playPlans.length = 0;
    confirmAnswer = false;
    confirmRequests.length = 0;
});

test("completion refreshes the selected meeting without opening a review popup", async () => {
    const { handle, settle } = render();
    await settle();
    expect(textOf(handle.current)).toContain("Original transcript");
    detail = makeDetail(1, "Continued transcript plus new speech");
    finished();
    listeners.get("meeting-processing-complete")!({ payload: { meeting_id: 1, imported: true } });
    await settle();
    const review = nodes(handle.current).find(node => typeof node.props?.onViewInCatalog === "function");
    expect(review.props.meetingId).toBeNull();
    await settle();
    expect(textOf(handle.current)).toContain("Continued transcript plus new speech");
});

test("a finished live recording opens in the list without a details popup", async () => {
    const { handle, settle } = render();
    await settle();
    expect(byTest(handle.current, "meetings-detail-title-input").props.value).toBe("Meeting 1");
    finished();
    listeners.get("meeting-processing-complete")!({ payload: { meeting_id: 2 } });
    await settle(); await settle();
    const review = nodes(handle.current).find(node => typeof node.props?.onViewInCatalog === "function");
    expect(review.props.meetingId).toBeNull();
    expect(byTest(handle.current, "meetings-detail-title-input").props.value).toBe("Meeting 2");
});

test("the completion event alone refreshes existing detail", async () => {
    const { handle, settle } = render();
    await settle();
    detail = makeDetail(1, "Newly completed transcript");
    listeners.get("meeting-processing-complete")!({ payload: { meeting_id: 1 } });
    await settle();
    expect(textOf(handle.current)).toContain("Newly completed transcript");
});

test("switching recordings resets the playback position and duration", async () => {
    const { handle, settle } = render();
    await settle();
    byTest(handle.current, "meetings-audio-play-btn").props.onClick();
    await settle();
    audios[0].currentTime = 32;
    audios[0].ontimeupdate();
    await settle();
    select(handle.current, 2);
    await settle();
    const scrubber = byTest(handle.current, "meetings-audio-scrubber");
    byTest(handle.current, "meetings-audio-play-btn").props.onClick();
    await settle();
    expect(audios[1].src).toBe("/meeting2.webm");
    expect(audios[1].currentTime).toBe(0);
    expect(scrubber.props.value).toBe(0);
    expect(scrubber.props.max).toBe(60);
});

test("refreshing the same recording retains its playback position", async () => {
    const { handle, settle } = render();
    await settle();
    byTest(handle.current, "meetings-audio-play-btn").props.onClick();
    await settle();
    audios[0].currentTime = 32;
    audios[0].ontimeupdate();
    await settle();
    finished();
    await settle();
    expect(audios).toHaveLength(1);
    expect(audios[0].paused).toBe(false);
    expect(audios[0].currentTime).toBe(32);
    byTest(handle.current, "meetings-audio-play-btn").props.onClick();
    await settle();
    expect(audios[0].paused).toBe(true);
    expect(audios[0].currentTime).toBe(32);
});

test("a continued audio file resets the player even with the same meeting ID", async () => {
    const { handle, settle } = render();
    await settle();
    byTest(handle.current, "meetings-audio-play-btn").props.onClick();
    await settle();
    audios[0].currentTime = 32;
    audios[0].ontimeupdate();
    await settle();
    detail = { ...makeDetail(1), audio_path: "/continued.webm", duration_ms: 180000 };
    finished();
    await settle();
    byTest(handle.current, "meetings-audio-play-btn").props.onClick();
    await settle();
    expect(audios[1].src).toBe("/continued.webm");
    expect(audios[1].currentTime).toBe(0);
    expect(byTest(handle.current, "meetings-audio-scrubber").props.max).toBe(180);
});

test("switching away and back loads the changed transcript", async () => {
    const { handle, settle } = render();
    await settle();
    detail = makeDetail(1, "New confirmed transcript");
    select(handle.current, 2);
    await settle();
    select(handle.current, 1);
    await settle();
    expect(textOf(handle.current)).toContain("New confirmed transcript");
    expect(calls.filter(call => call.cmd === "get_meeting_detail")).toHaveLength(3);
});

test("a late detail response cannot overwrite a newer selection", async () => {
    let resolveOld!: (value: any) => void;
    pendingDetail = new Promise(resolve => { resolveOld = resolve; });
    const { handle, settle } = render();
    await settle();
    select(handle.current, 2);
    await settle();
    resolveOld(makeDetail(1, "Stale first meeting"));
    await settle();
    expect(textOf(handle.current)).not.toContain("Stale first meeting");
    expect(byTest(handle.current, "meetings-detail-title-input").props.value).toBe("Meeting 2");
});

test("processing errors preserve the saved transcript", async () => {
    const { handle, settle } = render();
    await settle();
    listeners.get("meeting-processing-finished")!({ payload: { meeting_id: null, error: "Transcription failed; recording retained" } });
    await settle();
    expect(textOf(handle.current)).toContain("Transcription failed; recording retained");
    expect(textOf(handle.current)).toContain("Original transcript");
});

test("a meeting saved with missing audio is not described as unsaved", async () => {
    const { handle, settle } = render();
    await settle();
    listeners.get("meeting-processing-finished")!({ payload: {
        meeting_id: 7,
        error: "Meeting saved with incomplete audio: 960 frames could not be written.",
    } });
    await settle();
    const text = textOf(handle.current);
    expect(text).toContain("960 frames could not be written");
    expect(text).not.toContain("Meeting processing failed");
});

test("a later successful save clears an earlier processing failure", async () => {
    const { handle, settle } = render();
    await settle();
    listeners.get("meeting-processing-finished")!({ payload: { meeting_id: null, error: "Transcription failed; recording retained" } });
    await settle();
    listeners.get("meeting-processing-finished")!({ payload: { meeting_id: 8, error: null } });
    await settle();
    const text = textOf(handle.current);
    expect(text).not.toContain("Transcription failed");
    expect(text).not.toContain("Meeting processing failed");
});

test("late callbacks from an old audio player cannot affect its replacement", async () => {
    const { handle, settle } = render();
    await settle();
    byTest(handle.current, "meetings-audio-play-btn").props.onClick();
    await settle();
    select(handle.current, 2);
    await settle();
    byTest(handle.current, "meetings-audio-play-btn").props.onClick();
    await settle();
    audios[0].currentTime = 99;
    audios[0].ontimeupdate();
    audios[0].onerror();
    await settle();
    expect(byTest(handle.current, "meetings-audio-scrubber").props.value).toBe(0);
    expect(byTest(handle.current, "meetings-audio-play-btn").props.title).toBe("Pause Audio");
});

test("late listener registrations are removed after unmount", async () => {
    deferListeners = true;
    const view = render();
    await view.settle();
    view.unmount();
    registrations.forEach(resolve => resolve());
    await view.settle();
    expect([...subscriptions.values()].every(active => active.size === 0)).toBe(true);
    expect(listeners.size).toBe(0);
});

test("strict effect replay leaves exactly one subscription per event", async () => {
    const view = renderHook(() => MeetingsPanel(props), { strictEffects: true });
    await view.settle();
    expect([...subscriptions.values()].every(active => active.size === 1)).toBe(true);
    expect(subscriptions.has("meeting-processing-queued")).toBe(true);
    detail = makeDetail(1, "After strict effect replay");
    listeners.get("meeting-processing-complete")!({ payload: { meeting_id: 1 } });
    await view.settle();
    expect(textOf(view.handle.current)).toContain("After strict effect replay");
    view.unmount();
    await view.settle();
    expect([...subscriptions.values()].every(active => active.size === 0)).toBe(true);
});

test("unmount pauses the recording and isolated speaker preview", async () => {
    detail.turns = [{ ...detail.turns[0], channel: 1, speaker_id: "guest", speaker_name: "Guest", snippet_path: "/guest.wav" }];
    const view = render();
    await view.settle();
    byTest(view.handle.current, "meetings-audio-play-btn").props.onClick();
    byTest(view.handle.current, "meetings-play-snippet-btn-0").props.onClick();
    await view.settle();
    expect(audios).toHaveLength(2);
    view.unmount();
    expect(audios.every(audio => audio.paused)).toBe(true);
});

test("a rejected old play promise cannot stop a newer recording", async () => {
    let rejectOld!: (error: Error) => void;
    playPlans.push(new Promise((_resolve, reject) => { rejectOld = reject; }));
    const view = render();
    await view.settle();
    byTest(view.handle.current, "meetings-audio-play-btn").props.onClick();
    await view.settle();
    select(view.handle.current, 2);
    await view.settle();
    byTest(view.handle.current, "meetings-audio-play-btn").props.onClick();
    await view.settle();
    rejectOld(new Error("Playback superseded"));
    await view.settle();
    expect(byTest(view.handle.current, "meetings-audio-play-btn").props.title).toBe("Pause Audio");
    expect(byTest(view.handle.current, "meeting-audio-missing")).toBeUndefined();
});

test("playback failure leaves the transcript visible and reports missing audio", async () => {
    const view = render();
    await view.settle();
    playPlans.push(Promise.reject(new Error("Audio file unavailable")));
    byTest(view.handle.current, "meetings-audio-play-btn").props.onClick();
    await view.settle();
    expect(byTest(view.handle.current, "meeting-audio-missing")).toBeDefined();
    expect(textOf(view.handle.current)).toContain("Original transcript");
    expect(byTest(view.handle.current, "meetings-audio-play-btn")).toBeUndefined();
});

test("failed refresh retains saved detail and the next completion can recover", async () => {
    const view = render();
    await view.settle();
    pendingDetail = Promise.reject(new Error("Database busy"));
    finished();
    await view.settle();
    expect(textOf(view.handle.current)).toContain("Original transcript");
    pendingDetail = null;
    detail = makeDetail(1, "Recovered transcript");
    finished();
    await view.settle();
    expect(textOf(view.handle.current)).toContain("Recovered transcript");
});

test("newer same-ID detail refresh wins when responses arrive out of order", async () => {
    const view = render();
    await view.settle();
    let resolveOld!: (value: any) => void;
    pendingDetail = new Promise(resolve => { resolveOld = resolve; });
    finished();
    await view.settle();
    pendingDetail = null;
    detail = makeDetail(1, "Newest continuation");
    finished();
    await view.settle();
    resolveOld(makeDetail(1, "Outdated continuation"));
    await view.settle();
    expect(textOf(view.handle.current)).toContain("Newest continuation");
    expect(textOf(view.handle.current)).not.toContain("Outdated continuation");
});

test("an older search response cannot replace a newer filtered catalog", async () => {
    const view = render();
    await view.settle();
    let resolveOld!: (value: any) => void;
    const old = new Promise(resolve => { resolveOld = resolve; });
    invokeOverride = (cmd, args) => cmd === "list_meetings"
        ? args.search === "old" ? old : Promise.resolve([summary(2)]) : undefined;
    byTest(view.handle.current, "meetings-search-input").props.onChange({ target: { value: "old" } });
    await view.settle();
    byTest(view.handle.current, "meetings-search-input").props.onChange({ target: { value: "new" } });
    await view.settle();
    resolveOld([summary(1)]);
    await view.settle();
    expect(byTest(view.handle.current, "meetings-detail-title-input").props.value).toBe("Meeting 2");
    const cards = nodes(view.handle.current).filter(node => String(node.props?.className).includes("meeting-list-card"));
    expect(cards.map(card => card.key)).toEqual(["2"]);
});

test("after going back to the list, searching shows results instead of opening the first one", async () => {
    const view = render();
    await view.settle();
    expect(byTest(view.handle.current, "meetings-detail-title-input")).toBeDefined();
    byTest(view.handle.current, "meetings-detail-back-btn").props.onClick();
    await view.settle();
    invokeOverride = (cmd) => cmd === "list_meetings" ? Promise.resolve([summary(1), summary(2)]) : undefined;
    byTest(view.handle.current, "meetings-search-input").props.onChange({ target: { value: "white label" } });
    await view.settle();
    expect(byTest(view.handle.current, "meetings-detail-title-input")).toBeUndefined();
    const cards = nodes(view.handle.current).filter(node => String(node.props?.className).includes("meeting-list-card"));
    expect(cards.map(card => card.key)).toEqual(["1", "2"]);
    // Opening one from the results works as before.
    cards[1].props.onClick();
    await view.settle();
    expect(byTest(view.handle.current, "meetings-detail-title-input").props.value).toBe("Meeting 2");
});

test("a search hit opens its meeting on the transcript and plays from where the words were said", async () => {
    const view = render();
    await view.settle();
    byTest(view.handle.current, "meetings-detail-back-btn").props.onClick();
    await view.settle();
    invokeOverride = (cmd) => cmd === "list_meetings"
        ? Promise.resolve([summary(1), { ...summary(2), match_ms: 1_238_000, match_text: "white labeling those", match_speaker: "Speaker 4" }])
        : undefined;
    byTest(view.handle.current, "meetings-search-input").props.onChange({ target: { value: "white label" } });
    await view.settle();
    byTest(view.handle.current, "meetings-card-match-2").props.onClick({ stopPropagation() {} });
    await view.settle();
    expect(byTest(view.handle.current, "meetings-detail-title-input").props.value).toBe("Meeting 2");
    expect(byTest(view.handle.current, "meetings-tab-transcript").props["aria-selected"]).toBe(true);
    const audio = audios[audios.length - 1];
    expect(audio).toBeDefined();
    audio.onloadedmetadata?.();
    expect(audio.currentTime).toBe(1238);
});

test("a search hit in the meeting that's already open still jumps there", async () => {
    const view = render();
    await view.settle();
    invokeOverride = (cmd) => cmd === "list_meetings"
        ? Promise.resolve([{ ...summary(1), match_ms: 42_000, match_text: "my name", match_speaker: "You" }, summary(2)])
        : undefined;
    byTest(view.handle.current, "meetings-search-input").props.onChange({ target: { value: "my name" } });
    await view.settle();
    // Meeting 1 is open already (opened first), then its hit is clicked.
    expect(byTest(view.handle.current, "meetings-detail-title-input").props.value).toBe("Meeting 1");
    const before = audios.length;
    byTest(view.handle.current, "meetings-card-match-1").props.onClick({ stopPropagation() {} });
    await view.settle();
    expect(byTest(view.handle.current, "meetings-tab-transcript").props["aria-selected"]).toBe(true);
    const audio = audios[audios.length - 1];
    expect(audios.length).toBeGreaterThanOrEqual(before);
    audio.onloadedmetadata?.();
    expect(audio.currentTime).toBe(42);
    // A second click on the same hit jumps again.
    audio.currentTime = 0;
    byTest(view.handle.current, "meetings-card-match-1").props.onClick({ stopPropagation() {} });
    await view.settle();
    audios[audios.length - 1].onloadedmetadata?.();
    expect(audios[audios.length - 1].currentTime).toBe(42);
    view.unmount();
});

test("no-speech completion explains that nothing was saved", async () => {
    const view = render();
    await view.settle();
    listeners.get("meeting-processing-started")!({ payload: { title: "Silent call", platform: "meet" } });
    await view.settle();
    expect(byTest(view.handle.current, "meetings-processing-status")).toBeDefined();
    listeners.get("meeting-processing-finished")!({ payload: { meeting_id: null, error: null } });
    await view.settle();
    expect(byTest(view.handle.current, "meetings-processing-status")).toBeUndefined();
    expect(textOf(view.handle.current)).toContain("Nothing was saved: no speech");
});

test("Record in person opens the in-person section, which replaces the button", async () => {
    let opened = 0;
    const withButton = renderHook(() => MeetingsPanel({ ...props, onRecordInPerson: () => { opened += 1; } }));
    await withButton.settle();
    byTest(withButton.handle.current, "meetings-record-in-person-btn").props.onClick();
    expect(opened).toBe(1);
    const section = { type: "div", props: { "data-testid": "in-person-section" }, key: null };
    const withSection = renderHook(() => MeetingsPanel({ ...props, onRecordInPerson: () => {}, inPerson: section as any }));
    await withSection.settle();
    expect(byTest(withSection.handle.current, "in-person-section")).toBeDefined();
    expect(byTest(withSection.handle.current, "meetings-record-in-person-btn")).toBeUndefined();
});

// ── Toolbar: delete needs confirming, copy / export report failures ──────────
const { exportFileName, speakerInitials } = await import("../../../src/meetings/MeetingsPanel");
let clipboardFails = false;
const copied: string[] = [];
Object.defineProperty(globalThis.navigator, "clipboard", {
    configurable: true,
    value: { writeText: async (t: string) => { if (clipboardFails) throw new Error("Document is not focused"); copied.push(t); } },
});

// The dialog has its own effects, so it is found by type and driven through its props.
const deleteDialog = (root: any) => nodes(root).find(n => n.type === DeleteMeetingDialog);

test("Delete opens a dialog naming the meeting; only its Delete button deletes", async () => {
    const { handle, settle } = render();
    await settle();
    expect(deleteDialog(handle.current)).toBeUndefined();
    byTest(handle.current, "meetings-delete-btn").props.onClick();
    await settle();
    expect(calls.filter(c => c.cmd === "delete_meeting")).toHaveLength(0);
    expect(deleteDialog(handle.current).props).toMatchObject({ title: "Meeting 1", busy: false, error: "" });
    deleteDialog(handle.current).props.onCancel();
    await settle();
    expect(deleteDialog(handle.current)).toBeUndefined();
    expect(calls.filter(c => c.cmd === "delete_meeting")).toHaveLength(0);

    invokeOverride = (cmd) => cmd === "delete_meeting" ? Promise.resolve(null) : undefined;
    byTest(handle.current, "meetings-delete-btn").props.onClick();
    await settle();
    deleteDialog(handle.current).props.onConfirm();
    await settle();
    expect(calls.filter(c => c.cmd === "delete_meeting").map(c => c.args)).toEqual([{ meetingId: 1 }]);
    expect(deleteDialog(handle.current)).toBeUndefined();
});

test("the menu's Delete meeting… opens the dialog directly", async () => {
    const { handle, settle } = render();
    await settle();
    byTest(handle.current, "meetings-panel-button-17").props.onClick();
    await settle();
    expect(deleteDialog(handle.current)).toBeDefined();
    expect(calls.filter(c => c.cmd === "delete_meeting")).toHaveLength(0);
});

test("a delete dialog does not carry over to another meeting", async () => {
    const { handle, settle } = render();
    await settle();
    byTest(handle.current, "meetings-delete-btn").props.onClick();
    await settle();
    select(handle.current, 2);
    await settle();
    select(handle.current, 1);
    await settle();
    expect(deleteDialog(handle.current)).toBeUndefined();
});

test("a failed delete is shown in the dialog and the meeting stays", async () => {
    invokeOverride = (cmd) => cmd === "delete_meeting" ? Promise.reject("database is locked") : undefined;
    const { handle, settle } = render();
    await settle();
    byTest(handle.current, "meetings-delete-btn").props.onClick();
    await settle();
    deleteDialog(handle.current).props.onConfirm();
    await settle();
    expect(deleteDialog(handle.current).props.error).toBe("database is locked");
    expect(textOf(handle.current)).toContain("Original transcript");
});

test("Copy Transcript copies speaker-labelled turns; a refused clipboard says so instead of 'Copied'", async () => {
    copied.length = 0;
    clipboardFails = false;
    const { handle, settle } = render();
    await settle();
    await byTest(handle.current, "meetings-copy-transcript-btn").props.onClick();
    await settle();
    expect(copied).toEqual(["[0:00] You:\nOriginal transcript"]);
    expect(textOf(byTest(handle.current, "meetings-copy-transcript-btn"))).toContain("Copied");

    clipboardFails = true;
    const second = render();
    await second.settle();
    await byTest(second.handle.current, "meetings-copy-transcript-btn").props.onClick();
    await second.settle();
    expect(textOf(byTest(second.handle.current, "meetings-copy-transcript-btn"))).toContain("Copy transcript");
    expect(textOf(byTest(second.handle.current, "meetings-toolbar-error"))).toContain("Couldn't copy the transcript");
    clipboardFails = false;
});

test("Export saves the Markdown notes where the user chooses; Cancel writes nothing; a failure is shown", async () => {
    saveRequests.length = 0;
    invokeOverride = (cmd) => cmd === "save_meeting_notes" ? Promise.resolve(null) : undefined;
    const { handle, settle } = render();
    await settle();

    savePath = null; // the user cancels the dialog
    await byTest(handle.current, "meetings-export-markdown-btn").props.onClick();
    await settle();
    expect(saveRequests[0]).toEqual({ defaultPath: "Meeting_1_transcript.md", filters: [{ name: "Markdown", extensions: ["md"] }] });
    expect(calls.filter(c => c.cmd === "save_meeting_notes")).toHaveLength(0);

    savePath = "/Users/me/Documents/Meeting_1_transcript.md";
    await byTest(handle.current, "meetings-export-markdown-btn").props.onClick();
    await settle();
    expect(calls.find(c => c.cmd === "save_meeting_notes")!.args).toEqual({ meetingId: 1, format: "markdown", path: savePath });
    expect(textOf(byTest(handle.current, "meetings-export-markdown-btn"))).toContain("Exported");

    invokeOverride = (cmd) => cmd === "save_meeting_notes" ? Promise.reject("Couldn't write /Volumes/USB/x.md: Read-only file system") : undefined;
    await byTest(handle.current, "meetings-export-markdown-btn").props.onClick();
    await settle();
    expect(textOf(byTest(handle.current, "meetings-toolbar-error"))).toContain("Couldn't export the notes: Couldn't write /Volumes/USB/x.md: Read-only file system");
});

test("export file names drop characters no file system accepts", () => {
    expect(exportFileName("In-person meeting on Oct 7, 2026", "markdown")).toBe("In-person_meeting_on_Oct_7,_2026_transcript.md");
    expect(exportFileName("Budget: Q3/Q4 <draft>?", "text")).toBe("Budget_Q3_Q4_draft_transcript.txt");
    expect(exportFileName("  ", "json")).toBe("meeting_transcript.json");
    expect(speakerInitials("Speaker 1")).toBe("S1");
    expect(speakerInitials("Speaker1")).toBe("S1");
    expect(speakerInitials("Ada Lovelace")).toBe("AL");
    expect(speakerInitials("😀 Smith")).toBe("😀S");
    expect(speakerInitials("𝒜da")).toBe("𝒜D");
});

test("merging is offered on turns and persisted undo reloads the selected meeting", async () => {
    detail.turns = [
        { speaker_id: "a", speaker_name: "Dana", start_ms: 0, end_ms: 1000, channel: 1, text: "First" },
        { speaker_id: "b", speaker_name: "Speaker 2", start_ms: 1000, end_ms: 2000, channel: 1, text: "Second" },
    ];
    detail.merges = [{ id: 7, from_speaker_name: "Speaker 3", into_speaker_name: "Dana" }];
    const view = renderHook(() => MeetingsPanel(props)); await view.settle();
    invokeOverride = (cmd) => ["merge_meeting_speakers", "undo_meeting_speaker_merge"].includes(cmd) ? Promise.resolve() : undefined;
    const select = nodes(view.handle.current).find(n => n.props?.["aria-label"] === "Merge Speaker 2 into");
    await select.props.onChange({ target: { value: "a" } }); await view.settle();
    expect(calls.some(c => c.cmd === "merge_meeting_speakers" && c.args.meetingId === 1 && c.args.fromSpeakerId === "b" && c.args.intoSpeakerId === "a")).toBe(true);
    await byTest(view.handle.current,"meetings-undo-merge-btn").props.onClick(); await view.settle();
    expect(calls.some(c => c.cmd === "undo_meeting_speaker_merge" && c.args.mergeId === 7 && c.args.meetingId === 1)).toBe(true);
    expect(byTest(view.handle.current,"meetings-cycle-sample-btn-0")).toBeUndefined();
});
test("clicking transcript seeks and highlights all speakers active at that position", async () => {
    detail.turns = [
        { speaker_id: "a", speaker_name: "Dana", start_ms: 5000, end_ms: 8000, channel: 1, text: "First" },
        { speaker_id: "b", speaker_name: "Sam", start_ms: 6000, end_ms: 9000, channel: 1, text: "Second" },
    ];
    const view = renderHook(() => MeetingsPanel(props)); await view.settle();
    byTest(view.handle.current,"meetings-tab-transcript").props.onClick(); await view.settle();
    const seek = byTest(view.handle.current,"meetings-word-1-0");
    expect(seek).toBeDefined(); seek.props.onClick(); await view.settle();
    expect(byTest(view.handle.current,"meetings-turn-0").props["aria-current"]).toBe("true");
    expect(byTest(view.handle.current,"meetings-turn-1").props["aria-current"]).toBe("true");
});

test("re-separation requires confirmation and passes the selected model and count", async () => {
  const busy:boolean[]=[];invokeOverride=(cmd)=>cmd === "reseparate_meeting_speakers" ? Promise.resolve() : undefined;
  const view=renderHook(()=>MeetingsPanel({...props,modelId:"tiny",useGpu:false,onImportProcessingChange:v=>busy.push(v)}));await view.settle();
  const hint=nodes(view.handle.current).find(n=>n.props?.["aria-label"] === "Speaker count hint");
  hint.props.onChange({target:{value:"3"}});await view.settle();
  byTest(view.handle.current,"meetings-reseparate-btn").props.onClick();await view.settle();
  expect(calls.some(c=>c.cmd === "reseparate_meeting_speakers")).toBe(false);
  byTest(view.handle.current,"meetings-reseparate-btn").props.onClick();await view.settle();
  expect(calls.find(c=>c.cmd === "reseparate_meeting_speakers")?.args).toEqual({meetingId:1,expectedSpeakers:3,modelId:"tiny",useGpu:false});expect(busy).toEqual([true,false]);
});

test("re-transcribing defaults to Granite, follows the Settings default, and uses a one-off pick", async () => {
  let settingModel: string | null = null;
  invokeOverride=(cmd)=>cmd === "reseparate_meeting_speakers" ? Promise.resolve()
    : cmd === "get_meeting_transcription_model" ? Promise.resolve(settingModel) : undefined;
  const speechModels=[
    {id:"granite-speech-5-nc",label:"Granite Speech 5",engine:"granite" as const,size_mb:600},
    {id:"large-v3-turbo",label:"Whisper Large V3 Turbo",engine:"whisper" as const,size_mb:1600},
    {id:"small.en-q5_1",label:"Whisper Small",engine:"whisper" as const,size_mb:181},
    {id:"tiny.en-q5_1",label:"Whisper Tiny",engine:"whisper" as const,size_mb:31},
  ];
  const view=renderHook(()=>MeetingsPanel({...props,modelId:"tiny.en-q5_1",speechModels,useGpu:false}));await view.settle();
  expect(byTest(view.handle.current,"meetings-model-select").props.value).toBe("granite-speech-5-nc");
  byTest(view.handle.current,"meetings-reseparate-btn").props.onClick();await view.settle();
  byTest(view.handle.current,"meetings-reseparate-btn").props.onClick();await view.settle();
  expect(calls.find(c=>c.cmd === "reseparate_meeting_speakers")?.args.modelId).toBe("granite-speech-5-nc");
  // A pick here applies to this panel only.
  byTest(view.handle.current,"meetings-model-select").props.onChange({target:{value:"small.en-q5_1"}});await view.settle();
  expect(byTest(view.handle.current,"meetings-model-select").props.value).toBe("small.en-q5_1");
  // Changing the default in Settings replaces it.
  announceMeetingModel("large-v3-turbo");await view.settle();
  expect(byTest(view.handle.current,"meetings-model-select").props.value).toBe("large-v3-turbo");
  view.unmount();
  // A new panel starts from the saved default.
  settingModel="small.en-q5_1";
  const next=renderHook(()=>MeetingsPanel({...props,modelId:"tiny.en-q5_1",speechModels,useGpu:false}));await next.settle();
  expect(byTest(next.handle.current,"meetings-model-select").props.value).toBe("small.en-q5_1");
  next.unmount();
});

test("processing stage updates and completion clears the status", async () => {
    const view = render(); await view.settle();
    listeners.get("meeting-processing-started")!({ payload: { title: "Import", platform: "Imported recording" } }); await view.settle();
    listeners.get("meeting-processing-progress")!({ payload: { stage: "Converting and joining recordings" } }); await view.settle();
    expect(textOf(byTest(view.handle.current, "meetings-processing-status"))).toContain("Converting and joining recordings");
    listeners.get("meeting-processing-finished")!({ payload: { meeting_id: 1, error: null } }); await view.settle();
    expect(byTest(view.handle.current, "meetings-processing-status")).toBeUndefined();
});

test("meeting tabs separate reading from speaker tools and reset for another meeting", async () => {
    const view = render();
    await view.settle();
    const panel = (name: string) => nodes(view.handle.current).find(node => node.props?.id === `meetings-panel-${name}`);
    // A meeting opens on its summary; the transcript is one tab over.
    expect(panel("summary").props.hidden).toBe(false);
    expect(panel("transcript").props.hidden).toBe(true);
    byTest(view.handle.current, "meetings-tab-transcript").props.onClick();
    await view.settle();
    expect(panel("transcript").props.hidden).toBe(false);
    expect(panel("speakers").props.hidden).toBe(true);
    byTest(view.handle.current, "meetings-tab-speakers").props.onClick();
    await view.settle();
    expect(panel("speakers").props.hidden).toBe(false);
    expect(panel("transcript").props.hidden).toBe(true);
    // Reprocess and delete live in the ⋯ menu.
    byTest(view.handle.current, "meetings-more-btn").props.onClick();
    await view.settle();
    byTest(view.handle.current, "meetings-tab-tools").props.onClick();
    await view.settle();
    expect(panel("tools").props.hidden).toBe(false);
    expect(nodes(panel("tools")).some(node => node.props?.["data-testid"] === "meetings-delete-btn")).toBe(true);
    select(view.handle.current, 2);
    await view.settle();
    expect(panel("summary").props.hidden).toBe(false);
    view.unmount();
});

test("repeated transcript turns produce one speaker management card per person", async () => {
    detail.turns = [
        { speaker_id:"alex", speaker_name:"Alex", channel:1, start_ms:0, end_ms:1000, text:"One", snippet_path:"/alex.wav" },
        { speaker_id:"alex", speaker_name:"Alex", channel:1, start_ms:2000, end_ms:3000, text:"Two", snippet_path:"/alex.wav" },
        { speaker_id:"sam", speaker_name:"Sam", channel:1, start_ms:4000, end_ms:5000, text:"Three", snippet_path:"/sam.wav" },
    ];
    const view = render();
    await view.settle();
    expect(nodes(view.handle.current).filter(node => node.props?.className === "meeting-speaker-card").length).toBe(2);
    byTest(view.handle.current,"meetings-tab-transcript").props.onClick(); await view.settle();
    const transcript = nodes(view.handle.current).find(node => node.props?.id === "meetings-panel-transcript");
    expect(nodes(transcript).filter(node => String(node.props?.className).includes("turn-bubble")).length).toBe(2);
    expect(textOf(transcript)).toContain("One");
    expect(textOf(transcript)).toContain("Two");
    expect(nodes(transcript).some(node => node.props?.["data-testid"]?.startsWith("meetings-rename-speaker-btn"))).toBe(false);
    view.unmount();
});

test("speaker colours cycle without giving two people in a row the same one", async () => {
    detail.turns = ["a", "b", "c", "d", "e", "f", "g"].map((id, i) => (
        { speaker_id: id, speaker_name: id.toUpperCase(), channel: 1, start_ms: i * 1000, end_ms: i * 1000 + 900, text: id }
    ));
    const view = render();
    await view.settle();
    const tones = nodes(view.handle.current).filter(node => node.props?.className === "meeting-speaker-card").map(node => node.props["data-tone"]);
    expect(tones).toEqual([1, 2, 3, 4, 5, 1, 2]);
    view.unmount();
});

test("leaving Meetings stops its audio and revokes stale media-button playback", async () => {
    let visible = true;
    const view = renderHook(() => MeetingsPanel({ ...props, isVisible:visible }));
    await view.settle();
    byTest(view.handle.current,"meetings-audio-play-btn").props.onClick();
    await view.settle();
    const audio = audios[audios.length-1];
    expect(audio.paused).toBe(false);
    visible=false;view.rerender();await view.settle();
    expect(audio.paused).toBe(true);
    audio.paused=false;(audio as any).onplay({});
    expect(audio.paused).toBe(true);
    view.unmount();
});

test("closing during a pending play request does not report the recording as missing", async () => {
    let reject!: (error:Error)=>void;
    playPlans.push(new Promise<void>((_,failure)=>{reject=failure;}));
    let visible=true;
    const view=renderHook(()=>MeetingsPanel({...props,isVisible:visible}));
    await view.settle();
    byTest(view.handle.current,"meetings-audio-play-btn").props.onClick();
    visible=false;view.rerender();await view.settle();
    reject(Object.assign(new Error("The play request was interrupted by pause"),{name:"AbortError"}));
    await view.settle();
    visible=true;view.rerender();await view.settle();
    expect(byTest(view.handle.current,"meetings-audio-play-btn")).toBeDefined();
    expect(textOf(view.handle.current)).not.toContain("Audio file missing");
    view.unmount();
});

test("a passage can become a new person without relabeling the whole speaker group", async () => {
    detail.turn_ids = [101, 102, 103];
    detail.turns = [0, 1500, 9000].map(start => ({ speaker_id: "speaker_1", speaker_name: "Speaker 1", start_ms: start, end_ms: start + 1000, channel: 1, text: "Words" }));
    invokeOverride = (cmd) => cmd === "assign_meeting_turns" ? Promise.resolve() : undefined;
    const view = render(); await view.settle();
    byTest(view.handle.current,"meetings-tab-transcript").props.onClick(); await view.settle();
    nodes(view.handle.current).find(n => n.props?.["aria-label"] === "Assign speaker for passage at 0:00").props.onClick(); await view.settle();
    const form = () => nodes(view.handle.current).find(n => n.props?.["aria-label"] === "Assign passage speaker");
    nodes(form()).find(n => n.type === "input" && n.props.placeholder === "Person’s name").props.onChange({ target: { value: "Alice" } }); await view.settle();
    form().props.onSubmit({ preventDefault() {} }); await view.settle();
    expect(calls.find(c => c.cmd === "assign_meeting_turns")?.args).toEqual({ meetingId: 1, turnIds: [101, 102], speakerId: null, newName: "Alice" });
    expect(form()).toBeUndefined();
});

test("explicit whole-group assignment uses an existing meeting person", async () => {
    detail.turn_ids = [101, 102, 103];
    detail.turns = [
        { speaker_id: "speaker_1", speaker_name: "Speaker 1", start_ms: 0, end_ms: 1000, channel: 1, text: "First" },
        { speaker_id: "alice", speaker_name: "Alice", start_ms: 5000, end_ms: 6000, channel: 1, text: "Second" },
        { speaker_id: "speaker_1", speaker_name: "Speaker 1", start_ms: 9000, end_ms: 10000, channel: 1, text: "Third" },
    ];
    invokeOverride = cmd => cmd === "assign_meeting_turns" ? Promise.resolve() : undefined;
    const view = render(); await view.settle();
    byTest(view.handle.current,"meetings-tab-transcript").props.onClick(); await view.settle();
    nodes(view.handle.current).find(n => n.props?.["aria-label"] === "Assign speaker for passage at 0:00").props.onClick(); await view.settle();
    let form = nodes(view.handle.current).find(n => n.props?.["aria-label"] === "Assign passage speaker");
    nodes(form).find(n => n.type === "select").props.onChange({ target: { value: "alice" } });
    nodes(form).find(n => n.type === "input" && n.props.type === "checkbox").props.onChange({ target: { checked: true } }); await view.settle();
    form = nodes(view.handle.current).find(n => n.props?.["aria-label"] === "Assign passage speaker");
    form.props.onSubmit({ preventDefault() {} }); await view.settle();
    expect(calls.find(c => c.cmd === "assign_meeting_turns")?.args).toEqual({ meetingId: 1, turnIds: [101, 103], speakerId: "alice", newName: null });
});

test("model provenance is shown even if the recording is missing", async () => {
    detail.transcription_model = "granite-speech-5-nc";
    detail.audio_missing = true;
    const view = render(); await view.settle();
    const item = byTest(view.handle.current, "meeting-transcription-model");
    expect(textOf(item)).toBe("Granite");
    expect(item.props.title).toContain("Granite Speech 5");
});

test("import draft is readable before completion and saved meetings remain navigable", async () => {
    const view = render(); await view.settle();
    listeners.get("meeting-processing-started")!({ payload: { title: "New import", platform: "Imported recording" } });
    listeners.get("meeting-processing-preview")!({ payload: { title: "New import", model_id: "granite-speech-5-nc", paragraphs: [{start_ms:0,end_ms:30000,text:"Early text"}], completed_ms:30000,total_ms:90000 } });
    await view.settle();
    const read = nodes(view.handle.current).find(n => n.type === "button" && textOf(n).includes("Read transcript"));
    expect(read).toBeDefined(); read.props.onClick(); await view.settle();
    expect(textOf(byTest(view.handle.current, "meeting-import-preview"))).toContain("Early text");
    expect(textOf(view.handle.current)).toContain("speaker labels pending");
    select(view.handle.current, 2); await view.settle();
    expect(byTest(view.handle.current, "meeting-import-preview")).toBeUndefined();
    expect(textOf(view.handle.current)).toContain("Meeting 2");
    read.props.onClick(); await view.settle();
    finished(); await view.settle();
    expect(byTest(view.handle.current, "meeting-import-preview")).toBeUndefined();
    expect(textOf(view.handle.current)).toContain("Original transcript"); view.unmount();
});

test("failed import retains an explicitly partial unsaved draft", async () => {
    const view = render(); await view.settle();
    listeners.get("meeting-processing-started")!({payload:{title:"Import",platform:"Imported recording"}});
    listeners.get("meeting-processing-preview")!({payload:{title:"Import",paragraphs:[{start_ms:0,end_ms:30000,text:"Partial text"}],completed_ms:30000,total_ms:90000}});
    listeners.get("meeting-processing-finished")!({payload:{meeting_id:null,error:"Decode failed"}}); await view.settle();
    nodes(view.handle.current).find(n => n.type === "button" && textOf(n).includes("Read partial transcript")).props.onClick(); await view.settle();
    expect(textOf(view.handle.current)).toContain("Partial draft · processing failed · not saved");
    expect(textOf(byTest(view.handle.current,"meeting-import-preview"))).toContain("Partial text"); view.unmount();
});

test("returning to Meetings restores an in-flight draft from the backend", async () => {
    invokeOverride=(cmd)=>cmd==="get_meeting_import_status" ? Promise.resolve({title:"Restored import",platform:"Imported recording",startedAt:Date.now(),running:true,stage:"Labeling speakers",preview:{title:"Restored import",paragraphs:[{start_ms:0,end_ms:10000,text:"Retained draft"}],completed_ms:10000,total_ms:30000}}):undefined;
    const view=render(); await view.settle();
    expect(textOf(view.handle.current)).toContain("Labeling speakers");
    nodes(view.handle.current).find(n=>n.type==="button" && textOf(n).includes("Read transcript")).props.onClick(); await view.settle();
    expect(textOf(byTest(view.handle.current,"meeting-import-preview"))).toContain("Retained draft"); view.unmount();
});

test("Stop targets the displayed job and retains its unsaved draft", async () => {
 invokeOverride=cmd=>cmd==="cancel_meeting_processing"?Promise.resolve(true):undefined;
 const view=render();await view.settle();
 listeners.get("meeting-processing-started")!({payload:{title:"Import",platform:"Imported recording",job_id:"owned-job"}});
 listeners.get("meeting-processing-preview")!({payload:{title:"Import",paragraphs:[{start_ms:0,end_ms:30000,text:"Partial text"}],completed_ms:30000,total_ms:90000}});
 await view.settle();await byTest(view.handle.current,"meeting-processing-stop").props.onClick();await view.settle();
 expect(calls.find(c=>c.cmd==="cancel_meeting_processing")?.args.jobId).toBe("owned-job");
 expect(byTest(view.handle.current,"meeting-processing-stop").props.disabled).toBe(true);
 listeners.get("meeting-processing-finished")!({payload:{meeting_id:null,error:"Meeting processing stopped",cancelled:true}});await view.settle();
 expect(textOf(view.handle.current)).toContain("Meeting processing stopped");
 nodes(view.handle.current).find(n=>n.type==="button"&&textOf(n).includes("Read partial transcript")).props.onClick();await view.settle();
 expect(textOf(view.handle.current)).toContain("Partial draft · stopped · not saved");view.unmount();
});

test("both completion events preserve expanded history and Load more", async () => {
    invokeOverride = (cmd, args) => cmd === "list_meetings"
        ? Promise.resolve(Array.from({ length: Math.min(args.limit, 300) }, (_, i) => summary(i + 1))) : undefined;
    const { handle, settle } = render();
    await settle();
    const more = () => nodes(handle.current).find(n => n.props?.className === "meeting-load-more");
    more().props.onClick();
    await settle();
    expect(calls.filter(c => c.cmd === "list_meetings").at(-1)?.args.limit).toBe(200);
    for (const event of ["meeting-processing-finished", "meeting-processing-complete"]) {
        listeners.get(event)!({ payload: { meeting_id: 1, error: null } });
        await settle();
        expect(calls.filter(c => c.cmd === "list_meetings").at(-1)?.args.limit).toBe(200);
        expect(more()).toBeDefined();
    }
});

test("progress and a newer preview during hydration keep the running job visible", async () => {
    let snapshot!: (status: any) => void;
    invokeOverride = cmd => cmd === "get_meeting_import_status" ? new Promise(resolve => { snapshot = resolve; }) : undefined;
    const view = render(); await view.settle();
    listeners.get("meeting-processing-progress")!({ payload: { stage: "Newest stage" } });
    const preview = { title: "Restored job", paragraphs: [{ start_ms: 0, end_ms: 10000, text: "Newest draft" }], completed_ms: 10000, total_ms: 30000 };
    listeners.get("meeting-processing-preview")!({ payload: preview });
    snapshot({ title: "Restored job", platform: "Imported recording", job_id: "running", running: true, startedAt: Date.now(), stage: "Stale stage", preview: null });
    await view.settle();
    expect(textOf(byTest(view.handle.current, "meetings-processing-status"))).toContain("Newest stage");
    expect(byTest(view.handle.current, "meeting-processing-stop")).toBeDefined();
    nodes(view.handle.current).find(n => n.type === "button" && textOf(n).includes("Read transcript")).props.onClick(); await view.settle();
    expect(textOf(byTest(view.handle.current, "meeting-import-preview"))).toContain("Newest draft");
});

for (const event of ["meeting-processing-started", "meeting-processing-finished"]) {
    test(`${event} during hydration supersedes the stale snapshot`, async () => {
        let snapshot!: (status: any) => void;
        invokeOverride = cmd => cmd === "get_meeting_import_status" ? new Promise(resolve => { snapshot = resolve; }) : undefined;
        const view = render(); await view.settle();
        listeners.get(event)!({ payload: event.endsWith("started") ? { title: "New job", platform: "meet" } : { meeting_id: 1, error: null } });
        snapshot({ title: "Old job", running: true, startedAt: Date.now(), preview: null }); await view.settle();
        expect(textOf(view.handle.current)).not.toContain("Old job");
        expect(!!byTest(view.handle.current, "meetings-processing-status")).toBe(event.endsWith("started"));
    });
}

test("title saves run in order, preserve notes, and deduplicate Enter plus blur", async () => {
    const writes: { args: any; resolve: () => void }[] = [];
    invokeOverride = (cmd, args) => cmd === "update_meeting_title" ? new Promise<void>(resolve => { writes.push({ args, resolve }); }) : undefined;
    const view = render(); await view.settle();
    const input = () => byTest(view.handle.current, "meetings-detail-title-input");
    input().props.onChange({ target: { value: "First" } }); await view.settle();
    const first = input().props.onBlur(); await view.settle();
    input().props.onChange({ target: { value: "Latest" } }); await view.settle();
    const last = input().props.onBlur(); void input().props.onBlur(); await view.settle();
    expect(writes).toHaveLength(1); expect(writes[0].args).toEqual({ meetingId: 1, title: "First" });
    writes[0].resolve(); await first; await view.settle();
    expect(writes).toHaveLength(2); expect(writes[1].args).toEqual({ meetingId: 1, title: "Latest" });
    writes[1].resolve(); await last; await view.settle();
    expect(input().props.value).toBe("Latest");
    expect(calls.filter(c => c.cmd === "update_meeting")).toHaveLength(0);
});

test("reverting to the original title while a save is pending persists the reversal", async () => {
    const writes: { args: any; resolve: () => void }[] = [];
    invokeOverride = (cmd, args) => cmd === "update_meeting_title" ? new Promise<void>(resolve => { writes.push({ args, resolve }); }) : undefined;
    const view = render(); await view.settle(); const input = () => byTest(view.handle.current, "meetings-detail-title-input");
    input().props.onChange({ target: { value: "Changed" } }); await view.settle();
    const first = input().props.onBlur(); await view.settle();
    input().props.onChange({ target: { value: "Meeting 1" } }); await view.settle();
    const second = input().props.onBlur();
    writes[0].resolve(); await first; await view.settle();
    expect(writes[1].args.title).toBe("Meeting 1");
    writes[1].resolve(); await second;
});

test("a rejected title save is visible, retryable, and does not block the next title", async () => {
    let count = 0;
    invokeOverride = cmd => cmd === "update_meeting_title" ? (++count === 1 ? Promise.reject(new Error("database busy")) : Promise.resolve()) : undefined;
    const view = render(); await view.settle(); const input = () => byTest(view.handle.current, "meetings-detail-title-input");
    input().props.onChange({ target: { value: "Retry title" } }); await view.settle();
    await input().props.onBlur(); await view.settle();
    expect(textOf(byTest(view.handle.current, "meetings-toolbar-error"))).toContain("database busy");
    await input().props.onBlur(); await view.settle(); expect(count).toBe(2);
    expect(byTest(view.handle.current, "meetings-toolbar-error")).toBeUndefined();
});

test("a saved title from another meeting cannot replace the current title or show a stale error", async () => {
    let reject!: (error: Error) => void;
    invokeOverride = cmd => cmd === "update_meeting_title" ? new Promise<void>((_, fail) => { reject = fail; }) : undefined;
    const view = render(); await view.settle();
    byTest(view.handle.current, "meetings-detail-title-input").props.onChange({ target: { value: "Old view title" } }); await view.settle();
    const pending = byTest(view.handle.current, "meetings-detail-title-input").props.onBlur(); await view.settle();
    select(view.handle.current, 2); await view.settle(); reject(new Error("old view failed")); await pending; await view.settle();
    expect(byTest(view.handle.current, "meetings-detail-title-input").props.value).toBe("Meeting 2");
    expect(byTest(view.handle.current, "meetings-toolbar-error")).toBeUndefined();
});

test("a background detail refresh preserves a title draft and still refreshes the transcript", async () => {
    const view = render(); await view.settle();
    const input = () => byTest(view.handle.current, "meetings-detail-title-input");
    input().props.onChange({ target: { value: "Draft I am still typing" } }); await view.settle();
    detail = makeDetail(1, "Updated transcript");
    finished(); await view.settle();
    expect(input().props.value).toBe("Draft I am still typing");
    expect(textOf(view.handle.current)).toContain("Updated transcript");
    select(view.handle.current, 2); await view.settle();
    expect(input().props.value).toBe("Meeting 2");
    view.unmount();
});

test("a detail response started before a title save cannot restore the old saved title", async () => {
    const view = render(); await view.settle();
    let finishRead!: (value: any) => void, finishSave!: () => void;
    const input = () => byTest(view.handle.current, "meetings-detail-title-input");
    input().props.onChange({ target: { value: "Saved while refreshing" } }); await view.settle();
    invokeOverride = cmd => cmd === "update_meeting_title" ? new Promise<void>(resolve => { finishSave = resolve; }) : undefined;
    const saving = input().props.onBlur(); await view.settle();
    pendingDetail = new Promise(resolve => { finishRead = resolve; });
    finished(); await view.settle();
    finishSave(); await saving; await view.settle();
    finishRead(makeDetail(1, "Refreshed transcript")); await view.settle();
    expect(input().props.value).toBe("Saved while refreshing");
    expect(textOf(view.handle.current)).toContain("Refreshed transcript");
    // The stale response must not also change the saved-title comparison.
    await input().props.onBlur(); await view.settle();
    expect(calls.filter(c => c.cmd === "update_meeting_title")).toHaveLength(1);
    view.unmount();
});


test("library result opens the requested meeting and seeks after metadata",async()=>{
 const h=renderHook(()=>MeetingsPanel({...props,focusRequest:{id:2,startMs:450,request:12}}));await h.settle();
 expect(audios[audios.length-1].src).toBe("/meeting2.webm");expect(audios[audios.length-1].currentTime).toBe(.45);
 h.unmount();
});
test("a passage's Save clip button offers video and audio, and audio saves just that passage",async()=>{
 detail={...makeDetail(1),turns:[{speaker_id:"you",speaker_name:"You",start_ms:200,end_ms:700,channel:0,text:"First"},{speaker_id:"sam",speaker_name:"Sam",start_ms:900,end_ms:1500,channel:1,text:"Last"}]};
 savePath="/tmp/Sam at 0-00.wav";invokeOverride=(cmd)=>cmd==="export_meeting_clip_audio"?Promise.resolve(null):undefined;
 const h=render();await h.settle();byTest(h.handle.current,"meetings-tab-transcript").props.onClick();await h.settle();
 const passage=byTest(h.handle.current,"meetings-turn-1");
 expect(passage).toBeTruthy();
 byTest(h.handle.current,"meetings-turn-clip-1").props.onClick({currentTarget:{getBoundingClientRect:()=>({left:10,bottom:20})}});await h.settle();
 // The button's menu has only the two clip formats.
 expect(byTest(h.handle.current,"passage-menu-clip-video")).toBeTruthy();
 expect(byTest(h.handle.current,"passage-menu-copy")).toBeFalsy();
 byTest(h.handle.current,"passage-menu-clip-audio").props.onClick();await h.settle();
 expect(saveRequests.at(-1)).toMatchObject({defaultPath:"Sam at 0-00.wav",filters:[{extensions:["wav"]}]});
 expect(calls.find(c=>c.cmd==="export_meeting_clip_audio")?.args).toEqual({meetingId:1,startMs:900,endMs:1500,path:"/tmp/Sam at 0-00.wav"});
 expect(byTest(h.handle.current,"clip-status")).toBeTruthy();
 h.unmount();
});
test("excerpt exports a contiguous passage range with exact timing",async()=>{
 detail={...makeDetail(1),turns:[{speaker_id:"you",speaker_name:"You",start_ms:200,end_ms:700,channel:0,text:"First"},{speaker_id:"sam",speaker_name:"Sam",start_ms:900,end_ms:1500,channel:1,text:"Last"}]};
 savePath="/tmp/excerpt.zip";invokeOverride=(cmd)=>cmd==="export_meeting_excerpt"?Promise.resolve(null):undefined;
 const h=render();await h.settle();byTest(h.handle.current,"meetings-tab-transcript").props.onClick();await h.settle();byTest(h.handle.current,"excerpt-select").props.onClick();await h.settle();
 byTest(h.handle.current,"excerpt-passage-0").props.onChange();await h.settle();byTest(h.handle.current,"excerpt-passage-1").props.onChange();await h.settle();
 byTest(h.handle.current,"excerpt-export").props.onClick();await h.settle();
 expect(calls.find(c=>c.cmd==="export_meeting_excerpt")?.args).toEqual({meetingId:1,startMs:200,endMs:1500,path:"/tmp/excerpt.zip"});h.unmount();
});

test("paused words seek to their saved timing and remain clickable while filtering", async () => {
  detail={...makeDetail(1,"First second"),turn_ids:[41],word_timings:[{turn_id:41,words:[
    {text:"First",start_ms:100,end_ms:300,refined:true},{text:"second",start_ms:650,end_ms:950,refined:true}]}]};
  const h=render();await h.settle();
  byTest(h.handle.current,"meetings-tab-transcript").props.onClick();await h.settle();
  const word=byTest(h.handle.current,"meetings-word-0-1");expect(word.type).toBe("button");expect(word.props.disabled).toBe(false);
  word.props.onClick();await h.settle();expect(audios.at(-1)!.currentTime).toBe(.65);
  byTest(h.handle.current,"meetings-audio-play-btn").props.onClick();await h.settle();
  expect(audios.at(-1)!.paused).toBe(true);
  expect(byTest(h.handle.current,"meetings-word-0-1").props["data-word-active"]).toBe("true");
  expect(byTest(h.handle.current,"meetings-audio-scrubber").props.step).toBe(.01);
  byTest(h.handle.current,"meetings-transcript-search").props.onChange({target:{value:"First"}});await h.settle();
  byTest(h.handle.current,"meetings-word-0-0").props.onClick();await h.settle();expect(audios.at(-1)!.currentTime).toBe(.1);
});
test("missing recordings keep transcript words readable but disable seeking", async()=>{
  detail={...makeDetail(1),audio_missing:true};const h=render();await h.settle();
  byTest(h.handle.current,"meetings-tab-transcript").props.onClick();await h.settle();
  expect(byTest(h.handle.current,"meetings-word-0-0").props.disabled).toBe(true);
});

test("renaming a speaker refreshes names without unmounting the detail or stopping playback", async () => {
    detail = { ...makeDetail(1), turns: [{ ...makeDetail(1).turns[0], speaker_id: "speaker_remote_1", speaker_name: "Speaker 1", channel: 1 }] };
    const view = render(); await view.settle();
    byTest(view.handle.current, "meetings-audio-play-btn").props.onClick(); await view.settle();
    const audio = audios.at(-1)!; audio.currentTime = 19;
    byTest(view.handle.current, "meetings-rename-speaker-btn-0").props.onClick(); await view.settle();
    byTest(view.handle.current, "meetings-speaker-rename-input-0").props.onChange({ target: { value: "Dana" } }); await view.settle();
    let finish!: (value: any) => void;
    invokeOverride = cmd => cmd === "rename_speaker" ? Promise.resolve() : cmd === "get_meeting_detail" ? new Promise(resolve => { finish = resolve; }) : undefined;
    const rename = byTest(view.handle.current, "meetings-speaker-rename-input-0").props.onKeyDown({ key: "Enter" });
    await view.settle();
    expect(byTest(view.handle.current, "meeting-detail-skeleton")).toBeUndefined();
    expect(byTest(view.handle.current, "meetings-audio-scrubber")).toBeDefined();
    expect(audio.paused).toBe(false);
    finish({ ...detail, turns: detail.turns.map((t: any) => ({ ...t, speaker_id: "person_dana", speaker_name: "Dana" })) });
    await rename; await view.settle();
    expect(textOf(view.handle.current)).toContain("Dana");
    expect(audio.paused).toBe(false); expect(audio.currentTime).toBe(19);
    view.unmount();
});

test("a call recording keeps its stop button when meeting detection disappears", async () => {
    let stops = 0;
    const h = renderHook(() => MeetingsPanel({ ...props, activeMeeting: null, isRecording: true, isDualChannelRecording: true, onStopRecording: () => { stops++; } }));
    await h.settle();
    const stop = nodes(h.handle.current).find(n => n.props?.id === "meetings-stop-recording-btn");
    expect(stop).toBeDefined(); expect(textOf(h.handle.current)).toContain("Call recording");
    stop.props.onClick(); expect(stops).toBe(1);
});

test("an ended call stays labelled as a meeting recording with an accessible stop action", async () => {
    const h = renderHook(() => MeetingsPanel({ ...props,
        activeMeeting: { pid: 42, app_name: "Google Chrome", title: "Design review", url: "", platform: "meet", confidence: 100, should_record: true, is_using_mic: false, is_playing_audio: false },
        callEnded: true, isRecording: true, isDualChannelRecording: true,
    }));
    await h.settle();
    expect(textOf(h.handle.current)).toContain("Call no longer detected · recording continues");
    expect(textOf(h.handle.current)).toContain("Design review");
    expect(nodes(h.handle.current).some(n => n.props?.id === "meetings-stop-recording-btn")).toBe(true);
    expect(nodes(h.handle.current).some(n => n.props?.id === "meetings-record-call-btn")).toBe(false);
});

test("recorded meetings show a waiting card and unrelated completions cannot clear the active job", async () => {
    const h = render(); await h.settle();
    listeners.get("meeting-processing-started")!({ payload: { title: "Meeting A", job_id: "a" } });
    listeners.get("meeting-processing-queued")!({ payload: { title: "Meeting B", job_id: "b" } });
    await h.settle();
    expect(textOf(h.handle.current)).toContain("Audio saved · waiting to transcribe");
    expect(textOf(h.handle.current)).toContain("Meeting B");
    listeners.get("meeting-processing-finished")!({ payload: { meeting_id: null, error: "Meeting processing stopped", job_id: "b" } });
    await h.settle();
    expect(textOf(h.handle.current)).toContain("Meeting A");
    expect(nodes(h.handle.current).some(n => n.props?.['data-testid'] === "meeting-recording-queued")).toBe(false);
});

test("a background meeting completion does not open a review over a newer recording", async () => {
    const h = renderHook(() => MeetingsPanel({ ...props, isRecording: true, isDualChannelRecording: true })); await h.settle();
    listeners.get("meeting-processing-complete")!({ payload: { meeting_id: 1, imported: false } }); await h.settle();
    expect(nodes(h.handle.current).find(n => n.type?.name === "MeetingReviewModal")?.props.meetingId).toBeNull();
});

test("meetings shows the elapsed capture time even when the call detector has ended", async () => {
    const h = renderHook(() => MeetingsPanel({ ...props, activeMeeting: null, callEnded: true,
        isRecording: true, isDualChannelRecording: true, getRecordingMs: () => 3_723_000 }));
    await h.settle();
    expect(textOf(h.handle.current)).toContain("01:02:03");
    expect(nodes(h.handle.current).some(n => n.props?.["aria-label"] === "Recording duration")).toBe(true);
    h.unmount();
});

test("a hidden meetings library does not load summaries or full transcripts until opened", async () => {
    let visible = false;
    const h = renderHook(() => MeetingsPanel({ ...props, isVisible: visible }));
    await h.settle();
    expect(calls.filter(c => c.cmd === "list_meetings" || c.cmd === "get_meeting_detail")).toHaveLength(0);
    visible = true; h.rerender(); await h.settle();
    expect(calls.some(c => c.cmd === "get_meeting_detail")).toBe(true);
    visible = false; h.rerender(); await h.settle();
    expect(textOf(h.handle.current)).not.toContain("Original transcript");
    h.unmount();
});

test("Summary does not mount word buttons for the hidden Transcript panel", async () => {
    const h = render(); await h.settle();
    expect(nodes(h.handle.current).filter(n => String(n.props?.["data-testid"] ?? "").startsWith("meetings-word-"))).toHaveLength(0);
    byTest(h.handle.current,"meetings-tab-transcript").props.onClick(); await h.settle();
    expect(nodes(h.handle.current).some(n => String(n.props?.["data-testid"] ?? "").startsWith("meetings-word-"))).toBe(true);
    byTest(h.handle.current,"meetings-tab-summary").props.onClick(); await h.settle();
    expect(nodes(h.handle.current).filter(n => String(n.props?.["data-testid"] ?? "").startsWith("meetings-word-"))).toHaveLength(0);
    h.unmount();
});

test("playback volume updates the active player and survives switching meetings", async () => {
    const previous = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
    const saved = new Map<string, string>();
    Object.defineProperty(globalThis, "localStorage", { configurable: true, value: {
        getItem: (key: string) => saved.get(key) ?? null,
        setItem: (key: string, value: string) => saved.set(key, value),
    } });
    try {
        const view = render(); await view.settle();
        byTest(view.handle.current, "meetings-audio-play-btn").props.onClick(); await view.settle();
        byTest(view.handle.current, "meetings-audio-volume").props.onChange({ target: { value: "0" } });
        await view.settle();
        expect((audios.at(-1) as any).volume).toBe(0);
        expect(saved.get("meeting_playback_volume")).toBe("0");
        select(view.handle.current, 2); await view.settle();
        byTest(view.handle.current, "meetings-audio-play-btn").props.onClick(); await view.settle();
        expect((audios.at(-1) as any).volume).toBe(0);
        view.unmount();
        const reopened = render(); await reopened.settle();
        expect(byTest(reopened.handle.current, "meetings-audio-volume").props.value).toBe(0);
        reopened.unmount();
    } finally {
        if (previous) Object.defineProperty(globalThis, "localStorage", previous);
        else delete (globalThis as any).localStorage;
    }
});

test("audio levels during a call never re-render the meetings panel; only its meters subscribe", async () => {
    let renders = 0;
    const call = { ...props, isRecording: true, isDualChannelRecording: true };
    const view = renderHook(() => { renders++; return MeetingsPanel(call); });
    await view.settle();
    const before = renders;
    // The panel itself never listens for levels: 20 Hz updates go to MeetingLiveMeters.
    expect(listeners.has("dual-audio-levels")).toBe(false);
    const metersNode = nodes(view.handle.current).find((node) => node.type === MeetingLiveMeters);
    expect(metersNode).toBeDefined();
    const meters = renderHook(() => MeetingLiveMeters());
    await meters.settle();
    expect(listeners.has("dual-audio-levels")).toBe(true);
    listeners.get("dual-audio-levels")!({ payload: { mic: 0.5, system: 0 } });
    await meters.settle();
    await view.settle();
    expect(renders).toBe(before);
    expect(byTest(meters.handle.current, "meetings-panel-span-1-You").props["aria-valuenow"]).toBe(levelToPercent(0.5));
    expect(byTest(meters.handle.current, "meetings-panel-span-1-Callers").props["aria-valuenow"]).toBe(0);
    meters.unmount();
    view.unmount();
});

const rightClick = (node: any, x = 40, y = 60) => node.props.onContextMenu({ preventDefault: () => {}, clientX: x, clientY: y, target: { closest: () => null } });

test("right-clicking another meeting acts on it without opening it", async () => {
    invokeOverride = (cmd) => cmd === "delete_meeting" ? Promise.resolve(null) : undefined;
    const { handle, settle } = render();
    await settle();
    rightClick(byTest(handle.current, "meetings-card-2"));
    await settle();
    // Meeting 1 stays open; the menu offers to open meeting 2.
    expect(textOf(byTest(handle.current, "meetings-detail-title-input")) || byTest(handle.current, "meetings-detail-title-input").props.value).toBe("Meeting 1");
    expect(byTest(handle.current, "meetings-menu-open")).toBeDefined();
    byTest(handle.current, "meetings-panel-button-17").props.onClick();
    await settle();
    expect(deleteDialog(handle.current).props.title).toBe("Meeting 2");
    deleteDialog(handle.current).props.onConfirm();
    await settle();
    expect(calls.filter(c => c.cmd === "delete_meeting").map(c => c.args)).toEqual([{ meetingId: 2 }]);
    expect(byTest(handle.current, "meetings-detail-title-input").props.value).toBe("Meeting 1");
});

test("Copy and Export open their own pages, and Back returns", async () => {
    const { handle, settle } = render();
    await settle();
    byTest(handle.current, "meetings-more-btn").props.onClick();
    await settle();
    expect(byTest(handle.current, "meetings-menu-export-md")).toBeUndefined();
    byTest(handle.current, "meetings-menu-export-page").props.onClick();
    await settle();
    expect(byTest(handle.current, "meetings-menu-export-md")).toBeDefined();
    expect(byTest(handle.current, "meetings-panel-button-17")).toBeUndefined();
    byTest(handle.current, "meetings-menu-back").props.onClick();
    await settle();
    byTest(handle.current, "meetings-menu-copy-page").props.onClick();
    await settle();
    byTest(handle.current, "meetings-menu-copy").props.onClick();
    await settle();
    expect(copied.length).toBeGreaterThan(0);
});

test("right-clicking a passage offers play, copy and assign for it", async () => {
    const { handle, settle } = render();
    await settle();
    byTest(handle.current, "meetings-tab-transcript").props.onClick();
    await settle();
    const passage = nodes(handle.current).find(n => n.props?.["data-testid"] === "meetings-turn-0" && n.props.onContextMenu);
    passage.props.onContextMenu({ preventDefault: () => {}, clientX: 50, clientY: 80, target: { closest: (sel: string) => sel === "[data-word-ms]" ? { dataset: { wordMs: "1500" } } : null } });
    await settle();
    expect(textOf(byTest(handle.current, "passage-menu-play"))).toContain("Play from this word");
    const before = copied.length;
    byTest(handle.current, "passage-menu-copy").props.onClick();
    await settle();
    expect(copied.length).toBe(before + 1);
    passage.props.onContextMenu({ preventDefault: () => {}, clientX: 50, clientY: 80, target: { closest: () => null } });
    await settle();
    byTest(handle.current, "passage-menu-assign").props.onClick();
    await settle();
    expect(byTest(handle.current, "meetings-assign-person-0")).toBeDefined();
});

const meetingMenu = (root: any) => nodes(root).find(node => node.type?.name === "Menu" && node.props?.label === "Meeting actions");
const panelOf = (root: any, name: string) => nodes(root).find(node => node.props?.id === `meetings-panel-${name}`);
const lastCall = (cmd: string) => calls.filter(call => call.cmd === cmd).at(-1);

test("opening a meeting from the list shows its summary, transcript and speakers", async () => {
    invokeOverride = (cmd, args) => cmd === "get_meeting_detail" && args?.meetingId === 2 ? Promise.resolve({
        ...makeDetail(2, "Priya walked the launch"),
        summary: ["Ship the deck Friday"],
        speaker_count: 2,
        turns: [
            { speaker_id: "priya", speaker_name: "Priya", start_ms: 0, end_ms: 1000, channel: 1, text: "Priya walked the launch" },
            { speaker_id: "sam", speaker_name: "Sam", start_ms: 2000, end_ms: 3000, channel: 1, text: "Sam agreed" },
        ],
    }) : undefined;
    const { handle, settle } = render();
    await settle();
    select(handle.current, 2);
    await settle();
    expect(byTest(handle.current, "meetings-card-2").props.className.split(" ")).toContain("selected");
    expect(byTest(handle.current, "meetings-card-1").props.className.split(" ")).not.toContain("selected");
    expect(byTest(handle.current, "meetings-detail-title-input").props.value).toBe("Meeting 2");
    expect(textOf(panelOf(handle.current, "summary"))).toContain("Ship the deck Friday");
    expect(textOf(panelOf(handle.current, "summary"))).not.toContain("Original transcript");
    byTest(handle.current, "meetings-tab-transcript").props.onClick();
    await settle();
    const transcript = textOf(panelOf(handle.current, "transcript")).replace(/\s+/g, " ");
    expect(transcript).toContain("Priya walked the launch");
    expect(transcript).toContain("Sam agreed");
    byTest(handle.current, "meetings-tab-speakers").props.onClick();
    await settle();
    expect(textOf(byTest(handle.current, "meetings-tab-speakers"))).toContain("Speakers · 2");
    expect(textOf(panelOf(handle.current, "speakers"))).toContain("Priya");
    expect(textOf(panelOf(handle.current, "speakers"))).toContain("Sam");
    expect(byTest(handle.current, "meetings-card-2").props.className.split(" ")).toContain("selected");
    expect(lastCall("get_meeting_detail")?.args).toEqual({ meetingId: 2 });
});

test("speaker commands keep today's invoke names and payloads", async () => {
    detail.turns = [
        { speaker_id: "a", speaker_name: "Dana", start_ms: 0, end_ms: 1000, channel: 1, text: "First" },
        { speaker_id: "b", speaker_name: "Speaker 2", start_ms: 1000, end_ms: 2000, channel: 1, text: "Second" },
    ];
    detail.merges = [{ id: 7, from_speaker_name: "Speaker 3", into_speaker_name: "Dana" }];
    invokeOverride = cmd => ["merge_meeting_speakers", "undo_meeting_speaker_merge", "reseparate_meeting_speakers", "reprocess_meeting"].includes(cmd) ? Promise.resolve() : undefined;
    const view = renderHook(() => MeetingsPanel({ ...props, modelId: "tiny", useGpu: false }));
    await view.settle();
    const hint = () => nodes(view.handle.current).find(node => node.props?.["aria-label"] === "Speaker count hint");
    const rerun = async (id: string) => {
        byTest(view.handle.current, id).props.onClick();
        await view.settle();
        byTest(view.handle.current, id).props.onClick();
        await view.settle();
    };
    const merge = nodes(view.handle.current).find(node => node.props?.["aria-label"] === "Merge Speaker 2 into");
    await merge.props.onChange({ target: { value: "a" } });
    await view.settle();
    expect(lastCall("merge_meeting_speakers")?.args).toEqual({ meetingId: 1, fromSpeakerId: "b", intoSpeakerId: "a" });
    await byTest(view.handle.current, "meetings-undo-merge-btn").props.onClick();
    await view.settle();
    expect(lastCall("undo_meeting_speaker_merge")?.args).toEqual({ meetingId: 1, mergeId: 7 });

    hint().props.onChange({ target: { value: "2" } });
    await view.settle();
    await rerun("meetings-reseparate-btn");
    expect(lastCall("reseparate_meeting_speakers")?.args).toEqual({ meetingId: 1, expectedSpeakers: 2, modelId: "tiny", useGpu: false });
    hint().props.onChange({ target: { value: "" } });
    await view.settle();
    await rerun("meetings-reseparate-btn");
    expect(lastCall("reseparate_meeting_speakers")?.args).toEqual({ meetingId: 1, expectedSpeakers: null, modelId: "tiny", useGpu: false });

    // Both reseparate and full rerun validate the hint with speakerCountHint (1–32 or blank).
    const reseparation = () => calls.filter(call => call.cmd === "reseparate_meeting_speakers").length;
    const reprocessing = () => calls.filter(call => call.cmd === "reprocess_meeting").length;
    const beforeReseparateReject = reseparation();
    hint().props.onChange({ target: { value: "0" } });
    await view.settle();
    await rerun("meetings-reseparate-btn");
    expect(reseparation()).toBe(beforeReseparateReject);
    expect(textOf(byTest(view.handle.current, "meetings-toolbar-error"))).toContain("Choose about 1–32 people, or leave the hint blank.");

    hint().props.onChange({ target: { value: "2" } });
    await view.settle();
    await rerun("meetings-reprocess-btn");
    expect(lastCall("reprocess_meeting")?.args).toEqual({ meetingId: 1, expectedSpeakers: 2, modelId: "tiny", useGpu: false });
    expect(byTest(view.handle.current, "meetings-toolbar-error")).toBeUndefined();

    const beforeZeroReprocess = reprocessing();
    hint().props.onChange({ target: { value: "0" } });
    await view.settle();
    await rerun("meetings-reprocess-btn");
    expect(reprocessing()).toBe(beforeZeroReprocess);
    expect(textOf(byTest(view.handle.current, "meetings-toolbar-error"))).toContain("Choose about 1–32 people, or leave the hint blank.");

    hint().props.onChange({ target: { value: "" } });
    await view.settle();
    await rerun("meetings-reprocess-btn");
    expect(lastCall("reprocess_meeting")?.args).toEqual({ meetingId: 1, expectedSpeakers: null, modelId: "tiny", useGpu: false });
    expect(byTest(view.handle.current, "meetings-toolbar-error")).toBeUndefined();

    const beforeFractionalReprocess = reprocessing();
    hint().props.onChange({ target: { value: "1.5" } });
    await view.settle();
    await rerun("meetings-reprocess-btn");
    expect(reprocessing()).toBe(beforeFractionalReprocess);
    expect(textOf(byTest(view.handle.current, "meetings-toolbar-error"))).toContain("Choose about 1–32 people, or leave the hint blank.");
    view.unmount();
});

test("a rerun stops playback, and finishing it after another meeting is open reloads only the list", async () => {
    let finishRun!: (value?: unknown) => void;
    const busy: boolean[] = [];
    invokeOverride = cmd => cmd === "reprocess_meeting" ? new Promise(resolve => { finishRun = resolve; }) : undefined;
    const view = renderHook(() => MeetingsPanel({ ...props, modelId: "tiny", useGpu: false, onImportProcessingChange: value => busy.push(value) }));
    await view.settle();
    byTest(view.handle.current, "meetings-audio-play-btn").props.onClick();
    await view.settle();
    audios[0].currentTime = 18;
    audios[0].ontimeupdate();
    await view.settle();
    const rerun = async () => {
        byTest(view.handle.current, "meetings-reprocess-btn").props.onClick();
        await view.settle();
        byTest(view.handle.current, "meetings-reprocess-btn").props.onClick();
        await view.settle();
    };
    await rerun();
    expect(lastCall("reprocess_meeting")?.args).toEqual({ meetingId: 1, expectedSpeakers: null, modelId: "tiny", useGpu: false });
    expect(audios[0].paused).toBe(true);
    expect(byTest(view.handle.current, "meetings-audio-play-btn").props.title).toBe("Play Recording");
    expect(busy).toEqual([true]);
    select(view.handle.current, 2);
    await view.settle();
    const listed = () => calls.filter(call => call.cmd === "list_meetings").length;
    const reread = () => calls.filter(call => call.cmd === "get_meeting_detail" && call.args?.meetingId === 1).length;
    const listsBefore = listed();
    const readsBefore = reread();
    finishRun();
    await view.settle();
    expect(listed()).toBe(listsBefore + 1);
    expect(reread()).toBe(readsBefore);
    expect(byTest(view.handle.current, "meetings-toolbar-error")).toBeUndefined();
    expect(byTest(view.handle.current, "meetings-detail-title-input").props.value).toBe("Meeting 2");
    expect(busy).toEqual([true, false]);

    let rejectRun!: (error: Error) => void;
    invokeOverride = cmd => cmd === "reprocess_meeting" ? new Promise((_resolve, reject) => { rejectRun = reject; }) : undefined;
    await rerun();
    select(view.handle.current, 1);
    await view.settle();
    const listsAtSwitch = listed();
    rejectRun(new Error("engine busy"));
    await view.settle();
    expect(listed()).toBe(listsAtSwitch);
    expect(byTest(view.handle.current, "meetings-toolbar-error")).toBeUndefined();
    expect(textOf(view.handle.current)).not.toContain("engine busy");
    expect(byTest(view.handle.current, "meetings-detail-title-input").props.value).toBe("Meeting 1");
    expect(busy).toEqual([true, false, true, false]);
    view.unmount();
});

test("changing the selected meeting stops playback and clears the seek position", async () => {
    const { handle, settle } = render();
    await settle();
    byTest(handle.current, "meetings-audio-play-btn").props.onClick();
    await settle();
    audios[0].currentTime = 32;
    audios[0].ontimeupdate();
    await settle();
    expect(byTest(handle.current, "meetings-audio-play-btn").props.title).toBe("Pause Audio");
    expect(byTest(handle.current, "meetings-audio-scrubber").props.value).toBe(32);
    select(handle.current, 2);
    await settle();
    expect(audios).toHaveLength(1);
    expect(audios[0].paused).toBe(true);
    expect(byTest(handle.current, "meetings-audio-play-btn").props.title).toBe("Play Recording");
    expect(byTest(handle.current, "meetings-audio-scrubber").props.value).toBe(0);
    expect(byTest(handle.current, "meetings-audio-scrubber").props.max).toBe(60);
});

test("the row menu acts on the clicked meeting and the more menu acts on the open one", async () => {
    detail = { ...makeDetail(1), recording_sources: [{ path: "/imports/rec.wav", name: "rec.wav", offset_ms: 0 }] };
    savePath = "/tmp/notes.md";
    invokeOverride = (cmd, args) => {
        if (cmd === "get_meeting_detail" && args?.meetingId === 2) return Promise.resolve({
            ...makeDetail(2), recording_sources: [{ path: "/imports/b.wav", name: "b.wav", offset_ms: 0 }],
        });
        if (cmd === "set_meeting_archived" || cmd === "save_meeting_notes" || cmd === "delete_meeting") return Promise.resolve(null);
        if (cmd === "move_meeting_to_files") return Promise.resolve(9);
        return undefined;
    };
    const { handle, settle } = render();
    await settle();
    let prevented = false;
    byTest(handle.current, "meetings-card-2").props.onContextMenu({ preventDefault() { prevented = true; }, clientX: 40, clientY: 60, target: { closest: () => null } });
    await settle();
    expect(prevented).toBe(true);
    expect(meetingMenu(handle.current).props.open).toBe(true);
    expect(meetingMenu(handle.current).props.anchorPoint).toEqual({ x: 40, y: 60 });
    expect(byTest(handle.current, "meetings-menu-open")).toBeDefined();
    expect(byTest(handle.current, "meetings-menu-move-to-files")).toBeUndefined();
    expect(byTest(handle.current, "meetings-detail-title-input").props.value).toBe("Meeting 1");
    expect(byTest(handle.current, "meetings-card-1").props.className.split(" ")).toContain("selected");

    byTest(handle.current, "meetings-menu-archive").props.onClick();
    await settle();
    expect(calls.filter(call => call.cmd === "set_meeting_archived").map(call => call.args)).toEqual([{ meetingId: 2, archived: true }]);
    expect(byTest(handle.current, "meetings-detail-title-input").props.value).toBe("Meeting 1");

    rightClick(byTest(handle.current, "meetings-card-2"));
    await settle();
    byTest(handle.current, "meetings-menu-export-page").props.onClick();
    await settle();
    await byTest(handle.current, "meetings-menu-export-md").props.onClick();
    await settle();
    expect(lastCall("save_meeting_notes")?.args).toEqual({ meetingId: 2, format: "markdown", path: "/tmp/notes.md" });
    expect(saveRequests.at(-1).defaultPath).toBe("Meeting_2_transcript.md");

    byTest(handle.current, "meetings-more-btn").props.onClick();
    await settle();
    expect(meetingMenu(handle.current).props.anchorPoint).toBeNull();
    expect(byTest(handle.current, "meetings-menu-open")).toBeUndefined();
    expect(byTest(handle.current, "meetings-menu-move-to-files")).toBeDefined();
    byTest(handle.current, "meetings-menu-export-page").props.onClick();
    await settle();
    await byTest(handle.current, "meetings-menu-export-md").props.onClick();
    await settle();
    expect(lastCall("save_meeting_notes")?.args).toEqual({ meetingId: 1, format: "markdown", path: "/tmp/notes.md" });
    expect(saveRequests.at(-1).defaultPath).toBe("Meeting_1_transcript.md");

    confirmAnswer = false;
    byTest(handle.current, "meetings-more-btn").props.onClick();
    await settle();
    await byTest(handle.current, "meetings-menu-move-to-files").props.onClick();
    await settle();
    expect(confirmRequests.at(-1)).toMatchObject({
        message: expect.stringContaining("rec.wav"),
        options: { title: "Move to Files?", kind: "warning", okLabel: "Move to Files", cancelLabel: "Cancel" },
    });
    expect(calls.filter(call => call.cmd === "move_meeting_to_files")).toHaveLength(0);
    expect(byTest(handle.current, "meetings-detail-title-input").props.value).toBe("Meeting 1");

    confirmAnswer = true;
    byTest(handle.current, "meetings-more-btn").props.onClick();
    await settle();
    await byTest(handle.current, "meetings-menu-move-to-files").props.onClick();
    await settle();
    expect(calls.filter(call => call.cmd === "move_meeting_to_files").map(call => call.args)).toEqual([{ meetingId: 1 }]);

    // Delete from the ⋯ menu still names the open meeting, not the row that was right-clicked.
    select(handle.current, 2);
    await settle();
    select(handle.current, 1);
    await settle();
    byTest(handle.current, "meetings-more-btn").props.onClick();
    await settle();
    expect(byTest(handle.current, "meetings-menu-open")).toBeUndefined();
    byTest(handle.current, "meetings-panel-button-17").props.onClick();
    await settle();
    expect(deleteDialog(handle.current).props.title).toBe("Meeting 1");
    deleteDialog(handle.current).props.onConfirm();
    await settle();
    expect(calls.filter(call => call.cmd === "delete_meeting").map(call => call.args)).toEqual([{ meetingId: 1 }]);
});

test("the context-menu key opens that row's menu without opening the meeting or moving playback", async () => {
    const { handle, settle } = render();
    await settle();
    byTest(handle.current, "meetings-audio-play-btn").props.onClick();
    await settle();
    audios[0].currentTime = 18;
    audios[0].ontimeupdate();
    await settle();
    const press = (key: string, shiftKey: boolean, box: { left: number; bottom: number }) => {
        let prevented = false;
        byTest(handle.current, "meetings-card-2").props.onKeyDown({
            key, shiftKey, preventDefault() { prevented = true; },
            currentTarget: { getBoundingClientRect: () => ({ ...box, top: 0, right: box.left + 80 }) },
        });
        return prevented;
    };
    expect(press("ContextMenu", false, { left: 100, bottom: 80 })).toBe(true);
    await settle();
    expect(meetingMenu(handle.current).props.anchorPoint).toEqual({ x: 124, y: 74 });
    expect(byTest(handle.current, "meetings-menu-open")).toBeDefined();
    expect(byTest(handle.current, "meetings-detail-title-input").props.value).toBe("Meeting 1");
    expect(byTest(handle.current, "meetings-card-2").props.className.split(" ")).not.toContain("selected");
    expect(audios[0].paused).toBe(false);
    expect(audios[0].currentTime).toBe(18);
    expect(byTest(handle.current, "meetings-audio-scrubber").props.value).toBe(18);
    expect(press("F10", true, { left: 10, bottom: 30 })).toBe(true);
    await settle();
    expect(meetingMenu(handle.current).props.anchorPoint).toEqual({ x: 34, y: 24 });
    expect(byTest(handle.current, "meetings-detail-title-input").props.value).toBe("Meeting 1");
    expect(audios[0].currentTime).toBe(18);
    expect(audios[0].paused).toBe(false);
});

test("a narrow window does not auto-open the first meeting", async () => {
    const win = (globalThis as any).window;
    win.innerWidth = 500;
    try {
        const { handle, settle } = render();
        await settle();
        expect(byTest(handle.current, "meetings-detail-title-input")).toBeUndefined();
        expect(textOf(handle.current)).toContain("Select a meeting");
        expect(byTest(handle.current, "meetings-card-1").props.className.split(" ")).not.toContain("selected");
        expect(byTest(handle.current, "meetings-card-2").props.className.split(" ")).not.toContain("selected");
        select(handle.current, 2);
        await settle();
        expect(byTest(handle.current, "meetings-detail-title-input").props.value).toBe("Meeting 2");
        expect(byTest(handle.current, "meetings-card-2").props.className.split(" ")).toContain("selected");
    } finally {
        win.innerWidth = 1000;
    }
});

test("a live call fills the detail pane, and back to the list does not open a meeting", async () => {
    const view = renderHook(() => MeetingsPanel({ ...props, isRecording: true, isDualChannelRecording: true }));
    await view.settle();
    const lives = () => nodes(view.handle.current).filter(node => node.type?.name === "LiveMeetingTranscript");
    const layout = () => nodes(view.handle.current).find(node => String(node.props?.className).includes("meeting-catalog-layout"));
    expect(layout().props.className).toContain("has-selected-meeting");
    expect(lives().map(node => node.props.variant)).toEqual(["bar", "pane"]);
    expect(lives()[0].props.className).toContain("live-transcript--hidden");
    expect(byTest(view.handle.current, "meetings-detail-title-input")).toBeUndefined();
    byTest(view.handle.current, "meetings-live-back-btn").props.onClick();
    await view.settle();
    expect(layout().props.className).not.toContain("has-selected-meeting");
    expect(lives()[0].props.className).toContain("live-transcript--redundant");
    expect(byTest(view.handle.current, "meetings-detail-title-input")).toBeUndefined();
    expect(calls.filter(call => call.cmd === "get_meeting_detail")).toHaveLength(0);
    select(view.handle.current, 1);
    await view.settle();
    expect(lives()).toHaveLength(1);
    expect(lives()[0].props.variant).toBe("bar");
    expect(lives()[0].props.className).toBe("");
    lives()[0].props.onOpen();
    await view.settle();
    expect(byTest(view.handle.current, "meetings-detail-title-input")).toBeUndefined();
    expect(layout().props.className).toContain("has-selected-meeting");
    expect(lives().map(node => node.props.variant)).toEqual(["bar", "pane"]);
    expect(lives()[0].props.className).toContain("live-transcript--hidden");
    view.unmount();
});

test("the archive view requests archived meetings and leaves the open meeting", async () => {
    const { handle, settle } = render();
    await settle();
    expect(lastCall("list_meetings")?.args.archived).toBe(false);
    byTest(handle.current, "meetings-archive-view").props.onChange({ target: { value: "archived" } });
    await settle();
    expect(lastCall("list_meetings")?.args).toMatchObject({ archived: true, search: null, platform: null, category: null, limit: 100, offset: 0 });
    expect(byTest(handle.current, "meetings-archive-banner")).toBeDefined();
    byTest(handle.current, "meetings-archive-back").props.onClick();
    await settle();
    expect(lastCall("list_meetings")?.args.archived).toBe(false);
    expect(byTest(handle.current, "meetings-archive-banner")).toBeUndefined();
});

const { resetMyName } = await import("../../../src/meetings/myName");
const { clearImportBatch } = await import("../../../src/meetings/importBatch");

test("an export that fails with no meeting open is reported above the list, and can be dismissed", async () => {
    savePath = "/Volumes/USB/Meeting_2.md";
    invokeOverride = (cmd) => cmd === "save_meeting_notes" ? Promise.reject("Couldn't write it: Read-only file system") : undefined;
    const view = render();
    await view.settle();
    const exportRow = async () => {
        rightClick(byTest(view.handle.current, "meetings-card-2"));
        await view.settle();
        byTest(view.handle.current, "meetings-menu-export-page").props.onClick();
        await view.settle();
        await byTest(view.handle.current, "meetings-menu-export-md").props.onClick();
        await view.settle();
    };
    // With a meeting open the error stays on its page, once.
    await exportRow();
    expect(byTest(view.handle.current, "meetings-toolbar-error")).toBeDefined();
    expect(byTest(view.handle.current, "meetings-action-error")).toBeUndefined();
    byTest(view.handle.current, "meetings-detail-back-btn").props.onClick();
    await view.settle();
    expect(byTest(view.handle.current, "meetings-action-error")).toBeUndefined();
    await exportRow();
    expect(textOf(byTest(view.handle.current, "meetings-action-error"))).toContain("Couldn't export the notes: Couldn't write it: Read-only file system");
    byTest(view.handle.current, "meetings-dismiss-action-error-btn").props.onClick();
    await view.settle();
    expect(byTest(view.handle.current, "meetings-action-error")).toBeUndefined();
    view.unmount();
});

test("a new import takes down the last import's failure, but not a recorded call's", async () => {
    clearImportBatch();
    const view = render();
    await view.settle();
    const started = listeners.get("meeting-processing-started")!, done = listeners.get("meeting-processing-finished")!;
    // As the backend sends them: every start has a job id; an import's end has none.
    started({ payload: { job_id: "call-1", title: "Standup", platform: "meet" } });
    await view.settle();
    done({ payload: { job_id: "call-1", meeting_id: null, error: "Microphone lost" } });
    await view.settle();
    started({ payload: { job_id: "file-1", title: "Broken file", platform: "Imported recording" } });
    await view.settle();
    done({ payload: { meeting_id: null, error: "No audio track" } });
    await view.settle();
    expect(textOf(view.handle.current)).toContain("No audio track");
    started({ payload: { job_id: "file-2", title: "Next file", platform: "Imported recording" } });
    await view.settle();
    expect(textOf(view.handle.current)).not.toContain("No audio track");
    expect(textOf(view.handle.current)).toContain("Microphone lost");
    view.unmount();
});

test("clips, excerpts and a copied summary use your name where the screen does", async () => {
    resetMyName("Abdullah");
    copied.length = 0;
    clipboardFails = false;
    try {
        detail = { ...makeDetail(1), action_items: [{ id: "a", task: "Send it", assignee: "You", status: "todo" }],
            turns: [{ speaker_id: "you", speaker_name: "You", start_ms: 200, end_ms: 700, channel: 0, text: "First" }] };
        savePath = null; // cancelled: only the offered file name matters
        saveRequests.length = 0;
        const view = render();
        await view.settle();
        byTest(view.handle.current, "meetings-tab-transcript").props.onClick();
        await view.settle();
        for (const kind of ["video", "audio"]) {
            byTest(view.handle.current, "meetings-turn-clip-0").props.onClick({ currentTarget: { getBoundingClientRect: () => ({ left: 10, bottom: 20 }) } });
            await view.settle();
            byTest(view.handle.current, `passage-menu-clip-${kind}`).props.onClick();
            await view.settle();
        }
        expect(saveRequests.map(request => request.defaultPath)).toEqual(["Abdullah at 0-00.mp4", "Abdullah at 0-00.wav"]);

        savePath = "/tmp/excerpt.zip";
        invokeOverride = (cmd) => cmd === "export_meeting_excerpt" ? Promise.resolve(null) : undefined;
        byTest(view.handle.current, "excerpt-select").props.onClick();
        await view.settle();
        byTest(view.handle.current, "excerpt-passage-0").props.onChange();
        await view.settle();
        byTest(view.handle.current, "excerpt-export").props.onClick();
        await view.settle();
        expect(lastCall("export_meeting_excerpt")?.args.myName).toBe("Abdullah");

        byTest(view.handle.current, "meetings-more-btn").props.onClick();
        await view.settle();
        byTest(view.handle.current, "meetings-menu-copy-page").props.onClick();
        await view.settle();
        await byTest(view.handle.current, "meetings-menu-copy-summary").props.onClick();
        await view.settle();
        expect(copied.at(-1)).toContain("- [ ] Abdullah: Send it");
        view.unmount();
    } finally { resetMyName(""); }
});

test("an opening meeting shows one placeholder shaped like the page, never an empty message", async () => {
    let finish!: (value: any) => void;
    invokeOverride = cmd => cmd === "get_meeting_detail" ? new Promise(resolve => { finish = resolve; }) : undefined;
    const view = render(); await view.settle();
    expect(byTest(view.handle.current, "meeting-detail-skeleton")).toBeDefined();
    expect(textOf(view.handle.current)).not.toContain("Select a meeting");
    expect(textOf(view.handle.current)).not.toContain("Couldn't open this meeting");
    finish(detail); await view.settle();
    expect(byTest(view.handle.current, "meeting-detail-skeleton")).toBeUndefined();
    expect(byTest(view.handle.current, "meetings-detail-title-input")).toBeDefined();
});
