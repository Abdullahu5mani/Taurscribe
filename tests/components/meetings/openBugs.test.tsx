// Bugs from the December 2026 audit, each shown failing before it was fixed.
import "../dom";
import { afterAll, afterEach, beforeEach, expect, mock, test } from "bun:test";
import { backend, installBackend } from "../backend";

await installBackend();
const realWebview = { ...(await import("@tauri-apps/api/webview")) };
mock.module("@tauri-apps/api/webview", () => ({ ...realWebview, getCurrentWebview: () => ({ onDragDropEvent: async () => () => {} }) }));
const { render, screen, waitFor, cleanup, fireEvent, act } = await import("@testing-library/react");
const { MeetingsPanel } = await import("../../../src/meetings/MeetingsPanel");
const { SpeakerNamingDialog } = await import("../../../src/meetings/SpeakerNamingDialog");
const { MeetingReviewModal } = await import("../../../src/meetings/MeetingReviewModal");
const { SpeakerVaultModal } = await import("../../../src/meetings/SpeakerVaultModal");
const { DeleteMeetingDialog } = await import("../../../src/meetings/DeleteMeetingDialog");
const { LibrarySearch } = await import("../../../src/shared/LibrarySearch");
const { VoiceEnrollment } = await import("../../../src/meetings/VoiceEnrollment");
const { HotkeyCapture } = await import("../../../src/settings/HotkeyCapture");
const { BulkNameSuggestions } = await import("../../../src/meetings/BulkNameSuggestions");
const { safeFileName } = await import("../../../src/files/fileName");
const { createMeetingDictation } = await import("../../../src/dictation/meetingDictation");

const realMatchMedia = globalThis.matchMedia;
afterAll(() => { (globalThis as any).matchMedia = realMatchMedia; });
(globalThis as any).matchMedia = (query: string) => ({
    matches: query.includes("prefers-reduced-motion: reduce"), media: query,
    addEventListener() {}, removeEventListener() {}, addListener() {}, removeListener() {}, onchange: null, dispatchEvent: () => false,
});
const summary = (id: number, over: Record<string, unknown> = {}) => ({
    id, session_id: `s${id}`, title: `Meeting ${id}`, platform: "meet", app_name: "", url: "",
    created_at: "2026-09-30T12:00:00Z", duration_ms: 1_860_000, category: "General", speaker_count: 2,
    snippet_preview: "", action_item_count: 0, has_audio: false, ...over,
});
const turn = (speaker_id: string, speaker_name: string, start_ms: number, channel = 1) =>
    ({ speaker_id, speaker_name, start_ms, end_ms: start_ms + 900, channel, text: "Morning." });
const turns = [turn("speaker_you", "You", 0, 0), turn("sam", "Sam", 1200), turn("background", "Background noise", 2400), turn("speaker_2", "Speaker 2", 3600)];
const props = { activeMeeting: null, isRecording: false, isDualChannelRecording: false, onStartDualRecording: () => {}, onStopRecording: () => {} };
const settle = (ms = 30) => act(async () => { await new Promise(r => setTimeout(r, ms)); });

let list: any[] = [];
beforeEach(() => {
    backend.reset();
    try { localStorage.clear(); } catch { /* none */ }
    list = [summary(1), summary(2, { duration_ms: 1_080_000 })];
    backend.handlers.set("list_meetings", () => list);
    for (const cmd of ["get_meeting_platform_counts", "get_meeting_tags", "list_meeting_bookmarks", "suggest_speaker_names", "get_meeting_video_sources", "list_vault_speakers", "list_speaker_vault"]) backend.handlers.set(cmd, () => []);
    backend.handlers.set("get_meeting_detail", ({ meetingId }) => ({ ...summary(meetingId), audio_path: null, transcript_raw: "", summary: [], action_items: [], turns }));
});
afterEach(() => cleanup());
const panel = async () => {
    const view = render(<MeetingsPanel {...props} />);
    await waitFor(() => expect(!!document.getElementById("meetings-card-1")).toBe(true));
    return view;
};
const footerCount = () => document.querySelector(".meeting-history-count")!.textContent!;

test("dictating during a call applies replacements, cleanup and snippets, and keeps that text", async () => {
    backend.handlers.set("stop_meeting_dictation", () => ({ text: "tell jon brb", history_id: 7 }));
    backend.handlers.set("correct_text", ({ text }) => `${text[0].toUpperCase()}${text.slice(1)}.`);
    const controller = createMeetingDictation({
        overlay: { feedback: async () => {}, waitForPendingClips: async () => {} } as any,
        playError() {}, setHeaderStatus() {},
        text: { dictionary: () => [{ soundsLike: "jon", correct: "John" }], snippets: () => [{ trigger: "brb", expansion: "be right back" }], cleanup: () => "Auto" },
    } as any);
    await controller.press();
    await controller.release();
    expect(backend.called("type_text").map(c => c.args.text)).toEqual(["Tell John be right back."]);
    expect(backend.called("update_transcript_history").map(c => [c.args.id, c.args.transcript, c.args.grammarLlmUsed]))
        .toEqual([[7, "Tell John be right back.", true]]);
});

const naming = (over: Record<string, unknown> = {}) => render(<SpeakerNamingDialog meetingId={1} speakers={[{ speaker_id: "speaker_2", name: "Speaker 2" }] as any} turns={turns as any}
    audioUrl={null} knownNames={["You", "Sam", "Background noise", "Speaker 2"]}
    people={[{ speaker_id: "sam", name: "Sam" }, { speaker_id: "background", name: "Background noise" }]}
    onRename={async () => {}} onMerge={async () => {}} onBackground={async () => {}} onClose={() => {}} {...over as any} />);

test("Background noise is not offered as a person's name, and typing it files them as background", async () => {
    const renamed: string[] = [], background: string[] = [];
    naming({ onRename: async (_: string, n: string) => { renamed.push(n); }, onBackground: async (id: string) => { background.push(id); } });
    await settle();
    expect(!!screen.queryByTestId("speaker-naming-name-Background noise")).toBe(false);
    fireEvent.change(screen.getByTestId("speaker-naming-name"), { target: { value: "background noise" } });
    fireEvent.click(screen.getByTestId("speaker-naming-save"));
    await settle();
    expect({ renamed, background }).toEqual({ renamed: [], background: ["speaker_2"] });
});

test("Who is speaking? covers the whole window", async () => {
    const { container } = naming();
    expect(container.contains(screen.getByTestId("speaker-naming-dialog"))).toBe(false);
});

test("Edit details shows readable values, leaves out background noise and works as a dialog", async () => {
    let closed = 0;
    render(<MeetingReviewModal meetingId={1} onClose={() => { closed++; }} />);
    await waitFor(() => expect(!!document.querySelector(".meeting-review-modal")).toBe(true));
    await settle();
    const modal = document.querySelector<HTMLElement>(".meeting-review-modal")!;
    const badges = document.querySelector(".review-meta")!.textContent!;
    expect(badges).toContain("Google Meet");
    expect(badges).not.toContain("1860s");
    expect([...modal.querySelectorAll("input")].map(i => i.value)).not.toContain("Background noise");
    expect(modal.getAttribute("role")).toBe("dialog");
    expect(modal.contains(document.activeElement)).toBe(true);
    fireEvent.keyDown(document.activeElement!, { key: "Escape" });
    await settle();
    expect(closed).toBe(1);
});

test("the Speaker Vault is a dialog and takes the keyboard", async () => {
    render(<SpeakerVaultModal isOpen onClose={() => {}} />);
    await settle();
    const modal = document.querySelector<HTMLElement>(".speaker-vault-modal")!;
    expect(modal.getAttribute("role")).toBe("dialog");
    expect(modal.contains(document.activeElement)).toBe(true);
});

test("the page behind Delete meeting can't be reached while it asks", async () => {
    const root = document.createElement("div");
    root.id = "root";
    document.body.append(root);
    const view = render(<DeleteMeetingDialog title="Standup" createdAt="2026-09-30T12:00:00Z" durationMs={1000} busy={false} error={null as any} onCancel={() => {}} onConfirm={() => {}} />);
    await settle();
    expect(!!root.inert).toBe(true);
    expect(document.activeElement?.id).toBe("meetings-delete-cancel-btn");
    view.unmount();
    expect(!!root.inert).toBe(false);
    root.remove();
});

test("closing library search gives the keyboard back to what opened it", async () => {
    const opener = document.createElement("button");
    document.body.append(opener);
    opener.focus();
    const view = render(<LibrarySearch onClose={() => {}} onOpenMeeting={() => {}} onOpenTranscript={() => {}} />);
    await settle();
    expect(document.activeElement?.id).toBe("library-query");
    view.unmount();
    expect(document.activeElement === opener).toBe(true);
    opener.remove();
});

test("the filter menu closes on Escape from its button and on a click elsewhere", async () => {
    await panel();
    const button = screen.getByTestId("meetings-filter-btn");
    const open = () => button.getAttribute("aria-expanded");
    fireEvent.click(button);
    fireEvent.keyDown(button, { key: "Escape" });
    expect(open()).toBe("false");
    fireEvent.click(button);
    fireEvent.pointerDown(document.querySelector(".meeting-workspace-title")!);
    expect(open()).toBe("false");
    fireEvent.click(button);
    fireEvent.pointerDown(screen.getByTestId("meetings-list-order"));
    expect(open()).toBe("true");
});

test("the list's count says what a search found, not the whole library, and only once", async () => {
    backend.handlers.set("get_meeting_platform_counts", () => [{ platform: "meet", count: 2 }]);
    backend.handlers.set("list_meetings", (args) => JSON.stringify(args).includes("pricing") ? [list[1]] : list);
    await panel();
    await waitFor(() => expect(footerCount()).toBe("2 meetings · 49 min"));
    fireEvent.change(screen.getByTestId("meetings-search-input"), { target: { value: "pricing" } });
    await waitFor(() => expect(footerCount()).toBe("1 match · 18 min"));
    expect(document.querySelector(".meeting-workspace-title")!.textContent).toBe("Meetings");
});

test("a failed meeting's message stays when the next one starts and finishes", async () => {
    await panel();
    const start = (id: string) => act(async () => backend.emit("meeting-processing-started", { title: "Google Meet call", platform: "meet", job_id: id }));
    const finish = (id: string, over: object) => act(async () => backend.emit("meeting-processing-finished", { job_id: id, meeting_id: null, error: null, ...over }));
    const shown = () => document.body.textContent!.includes("The disk is full");
    await start("a");
    await finish("a", { error: "The disk is full" });
    expect(shown()).toBe(true);
    await start("b");
    expect(shown()).toBe(true);
    await finish("b", { meeting_id: 2 });
    expect(shown()).toBe(true);
    fireEvent.click(document.querySelector<HTMLElement>("[data-testid^=meetings-dismiss-processing-error-btn]")!);
    await settle();
    expect(shown()).toBe(false);
});

test("stopping says the recording was kept, and opens it", async () => {
    await panel();
    await act(async () => backend.emit("meeting-processing-started", { title: "Call", platform: "meet", job_id: "a" }));
    await act(async () => backend.emit("meeting-processing-finished", { job_id: "a", meeting_id: null, error: null, cancelled: true, kept_recording_id: 2 }));
    expect(screen.getByTestId("meeting-processing-stopped").textContent).toContain("The recording is in your meetings");
    fireEvent.click(screen.getByTestId("meetings-stopped-open-btn"));
    await waitFor(() => expect(backend.called("get_meeting_detail").some(c => c.args.meetingId === 2)).toBe(true));
});

test("Escape cancels choosing a hotkey, and Tab still moves", async () => {
    render(<HotkeyCapture />);
    await settle();
    fireEvent.click(screen.getByTestId("hotkey-change-btn"));
    await settle();
    expect(!!screen.queryByTestId("hotkey-change-btn")).toBe(false);
    // fireEvent returns false when the page cancelled the key.
    expect(fireEvent.keyDown(document.body, { key: "Tab", code: "Tab" })).toBe(true);
    fireEvent.keyDown(document.body, { key: "Escape", code: "Escape" });
    await settle();
    expect(!!screen.queryByTestId("hotkey-change-btn")).toBe(true);
});

test("a saved voice can be deleted", async () => {
    const status = (enrolled: boolean) => ({ enrolled, speech_seconds: enrolled ? 20 : null, created_at: null, speaker_model_installed: true });
    backend.handlers.set("get_my_voice", () => status(true));
    backend.handlers.set("delete_my_voice", () => status(false));
    render(<VoiceEnrollment idPrefix="t" description="" />);
    await waitFor(() => expect(!!screen.queryByTestId("t-voice-delete-btn")).toBe(true));
    fireEvent.click(screen.getByTestId("t-voice-delete-btn"));
    expect(backend.called("delete_my_voice")).toHaveLength(0);
    fireEvent.click(screen.getByTestId("t-voice-delete-btn"));
    await waitFor(() => expect(!!screen.queryByTestId("t-voice-delete-btn")).toBe(false));
    expect(backend.called("delete_my_voice")).toHaveLength(1);
});

test("a file name offered for a transcript has no folder separators", () => {
    expect(safeFileName("Q3 / Q4: plan?", "transcript")).toBe("Q3 Q4 plan");
    expect(safeFileName("///", "transcript")).toBe("transcript");
});

test("a finished or cancelled download is named the way Models names it", async () => {
    const said: string[] = [];
    const { toast } = await import("sonner");
    const { useDownloads } = await import("../../../src/models/useDownloads");
    const success = toast.success; (toast as any).success = (m: string) => { said.push(m); return 1; };
    let api: any;
    const Host = () => { api = useDownloads(() => {}); return null; };
    render(<Host />);
    await act(async () => { await api.handleDownload("speaker-campplus-en", "x"); });
    await settle();
    (toast as any).success = success;
    expect(said).toHaveLength(1);
    expect(said[0]).not.toContain("campplus");
});

test("Shift+Tab goes back in the setup wizard instead of becoming the hotkey", async () => {
    const { StepDictation } = await import("../../../src/setup/StepDictation");
    render(<StepDictation {...{ flowScribe: false, setFlowScribe() {}, transcriptionStyle: "Auto", setTranscriptionStyle() {}, onNext() {}, onBack() {} } as any} />);
    await settle();
    fireEvent.click(screen.getByTestId("wizard-hotkey-change-btn"));
    await settle();
    fireEvent.keyDown(document.body, { key: "Shift", code: "ShiftLeft" });
    expect(fireEvent.keyDown(document.body, { key: "Tab", code: "Tab" })).toBe(true);
    fireEvent.keyUp(document.body, { key: "Tab", code: "Tab" });
    await settle();
    expect(backend.called("set_hotkey")).toHaveLength(0);
    fireEvent.keyDown(document.body, { key: "Control", code: "ControlLeft" });
    fireEvent.keyDown(document.body, { key: "Alt", code: "AltLeft" });
    fireEvent.keyUp(document.body, { key: "Alt", code: "AltLeft" });
    await settle();
    expect(backend.called("set_hotkey").map(c => c.args.binding.keys)).toEqual([["ControlLeft", "AltLeft"]]);
});

test("a suggested name can be read in full before it is used", async () => {
    const long = "Launch date, pricing for teams and the Windows installer schedule";
    backend.handlers.set("suggest_meeting_title", () => long);
    render(<BulkNameSuggestions meetings={[{ id: 1, title: "rec_0001.wav" }]} onRenamed={() => {}} onOpen={() => {}} onClose={() => {}} />);
    await waitFor(() => expect(document.querySelector(".bulk-names-new strong")?.textContent).toBe(long));
    expect(document.querySelector(".bulk-names-new")!.getAttribute("title")).toBe(long);
});
