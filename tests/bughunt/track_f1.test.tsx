// Bug-hunt track F1 (Frontend: meetings UI & app shell).
// Every test asserts the CORRECT behaviour: a FAILING test proves the bug is
// currently live; a PASSING test disproves it (kept as a regression guard).
import "../components/dom";
import React from "react";
import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { backend, installBackend } from "../components/backend";

await installBackend();

// Provide Tauri window/webview internals without calling mock.module on
// internal src/ modules so tests/bughunt/* all share one clean bun process.
(window as any).__TAURI_EVENT_PLUGIN_INTERNALS__ ??= { unregisterListener: () => {} };
(window as any).__TAURI_INTERNALS__ ??= {
  invoke: async (cmd: string, args?: any) => {
    backend.calls.push({ cmd, args });
    return backend.handlers.get(cmd)?.(args) ?? null;
  },
  transformCallback: () => 0,
  unregisterCallback: () => {},
  convertFileSrc: (p: string) => p,
  metadata: {
    currentWindow: { label: "main" },
    currentWebview: { windowLabel: "main", label: "main" },
  },
};
(globalThis as any).matchMedia = (query: string) => ({
  matches: query.includes("prefers-reduced-motion: reduce"),
  media: query,
  addEventListener() {},
  removeEventListener() {},
  addListener() {},
  removeListener() {},
  onchange: null,
  dispatchEvent: () => false,
});

const { render, renderHook, fireEvent, screen, cleanup, act, waitFor } =
  await import("@testing-library/react");
const { Store } = await import("@tauri-apps/plugin-store");
const { resetSettingsStore } = await import("../../src/settings/store");
const { MeetingDetailTranscriptTab } = await import("../../src/meetings/MeetingDetailTranscriptTab");
const { MeetingDetail } = await import("../../src/meetings/MeetingDetail");
const { MeetingsPanel } = await import("../../src/meetings/MeetingsPanel");
const { useSpeechMachine } = await import("../../src/models/useSpeechMachine");
const { useActiveMeeting } = await import("../../src/meetings/useActiveMeeting");
const { PARK_AFTER_MS } = await import("../../src/shared/useWindowParked");
const { conversationBlocks } = await import("../../src/meetings/meetingTimeline");
const { default: App } = await import("../../src/App");

function deferred<T = void>() {
  let resolve!: (value: T | PromiseLike<T>) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

class CaptureErrorBoundary extends React.Component<
  { onError: (error: Error) => void; children: React.ReactNode },
  { hasError: boolean }
> {
  state = { hasError: false };
  static getDerivedStateFromError() {
    return { hasError: true };
  }
  componentDidCatch(error: Error) {
    this.props.onError(error);
  }
  render() {
    return this.state.hasError ? <div data-testid="caught-crash">crashed</div> : this.props.children;
  }
}

const makeSummary = (id: number, over: Record<string, unknown> = {}) => ({
  id,
  session_id: `s${id}`,
  title: `Meeting ${id}`,
  platform: "zoom",
  app_name: "zoom.us",
  url: "",
  created_at: "2026-09-30T12:00:00Z",
  duration_ms: 120_000,
  category: "General",
  speaker_count: 2,
  snippet_preview: "",
  action_item_count: 0,
  has_audio: false,
  ...over,
});

const makeTurn = (
  speaker_id: string,
  speaker_name: string,
  start_ms: number,
  end_ms: number,
  text: string,
  channel = 1,
) => ({ speaker_id, speaker_name, start_ms, end_ms, channel, text });

const makeDetail = (id: number, over: Record<string, unknown> = {}) => ({
  ...makeSummary(id),
  audio_path: null,
  transcript_raw: "",
  summary: [],
  action_items: [],
  turns: [
    makeTurn("speaker_you", "You", 0, 1000, "Hello there.", 0),
    makeTurn("sam", "Sam", 1500, 3000, "Morning everyone.", 1),
  ],
  ...over,
});

function installMeetingHandlers(listRef: () => any[], detailMap: Map<number, any>) {
  backend.handlers.set("list_meetings", () => listRef());
  backend.handlers.set("get_meeting_platform_counts", () => []);
  backend.handlers.set("get_meeting_detail", ({ meetingId }: { meetingId: number }) =>
    detailMap.get(meetingId) ?? makeDetail(meetingId),
  );
  for (const cmd of [
    "get_meeting_tags",
    "list_meeting_bookmarks",
    "suggest_speaker_names",
    "get_meeting_video_sources",
    "list_vault_speakers",
  ]) {
    backend.handlers.set(cmd, () => []);
  }
}

function installAppBaseHandlers(over: {
  engineState?: Record<string, unknown>;
  models?: any[];
  graniteModels?: any[];
  cohere2Models?: any[];
  downloadStatus?: any[];
  meetings?: any[];
  detailMap?: Map<number, any>;
} = {}) {
  const engineState = {
    active_engine: "whisper",
    selected_model_id: null,
    loaded_engine: null,
    loaded_model_id: null,
    asr_models_loaded: false,
    can_unload_asr: false,
    engine_loading: false,
    backend: "CPU",
    ...(over.engineState ?? {}),
  };
  const h = backend.handlers;
  h.set("take_factory_reset_completed", () => false);
  h.set("get_backend_info", () => "CPU");
  h.set("get_platform", () => "macos");
  h.set("is_apple_silicon", () => false);
  h.set("get_system_info", () => ({
    cpu_name: "Ryzen",
    cpu_cores: 8,
    ram_total_gb: 16,
    gpu_name: "RTX",
    cuda_available: true,
    vram_gb: 8,
    backend_hint: "CUDA",
  }));
  h.set("get_download_status", () => over.downloadStatus ?? []);
  h.set("list_models", () => over.models ?? []);
  h.set("list_granite_models", () => over.graniteModels ?? []);
  h.set("list_cohere2_models", () => over.cohere2Models ?? []);
  h.set("get_engine_selection_state", () => engineState);
  h.set("get_current_model", () => null);
  h.set("get_cohere2_status", () => ({ loaded: false, model_id: null }));
  h.set("get_granite_status", () => ({ loaded: false, model_id: null, model_type: null, backend: "CPU" }));
  h.set("get_align_status", () => ({ supported: false, enabled: false, downloaded: false, model_bytes: 0 }));
  h.set("get_model_page_urls", () => ({}));
  h.set("list_transcript_history", () => []);
  h.set("list_input_devices", () => []);
  h.set("get_active_input_device", () => "Default Mic");
  h.set("scan_active_meetings", () => []);
  h.set("get_meeting_detection_status", () => ({ is_watching: false, active_meetings: [] }));
  h.set("list_speaker_vault", () => []);
  h.set("list_my_action_items", () => []);
  h.set("list_voiceprints", () => []);
  h.set("list_app_profiles", () => []);
  h.set("get_meeting_action_model_status", () => ({ downloaded: false }));
  for (const cmd of ["switch_model", "init_cohere2", "init_granite"]) {
    h.set(cmd, () => ({ ok: true, data: "loaded" }));
  }
  const meetings = over.meetings ?? [];
  const detailMap = over.detailMap ?? new Map<number, any>();
  installMeetingHandlers(() => meetings, detailMap);
}

async function settleApp() {
  await waitFor(
    () => expect(backend.called("get_engine_selection_state").length).toBeGreaterThan(0),
    { timeout: 3000 },
  );
  await act(async () => {
    await new Promise((r) => setTimeout(r, 80));
  });
}

function makeMeetingDetailProps(meetingId: number, over: Record<string, unknown> = {}) {
  return {
    meetingId,
    isVisible: true,
    refreshKey: 0,
    isRecording: false,
    importBlocked: false,
    speechModels: [],
    meetingModelId: null,
    recommendedModelId: null,
    onChooseModel: () => {},
    toolbarError: "",
    onToolbarError: () => {},
    onMeetingsChanged: () => {},
    onReloadIfCurrent: () => {},
    onBack: () => {},
    onDelete: () => {},
    jump: null,
    moreAnchorRef: { current: null },
    detailMenuOpen: false,
    onOpenDetailMenu: () => {},
    onCopyTranscript: () => {},
    onExport: () => {},
    onCopyText: () => {},
    snapshotRef: { current: null },
    commandsRef: { current: null },
    ...over,
  };
}

beforeEach(() => {
  backend.reset();
  resetSettingsStore();
  try { localStorage.clear(); } catch { /* ignore */ }
});

afterEach(() => {
  cleanup();
});

// ═══════════════════════════════════════════════════════════════════════════
// ASSIGNED FINDINGS
// ═══════════════════════════════════════════════════════════════════════════

describe("track_f1 assigned findings", () => {
  test("f01_excerpt_toolbar_survives_blocks_shrinking", () => {
    const meetingTwo = makeDetail(1, {
      turns: [
        makeTurn("speaker_you", "You", 0, 1000, "First passage.", 0),
        makeTurn("sam", "Sam", 2000, 4000, "Second passage.", 1),
      ],
    });
    const blocksTwo = conversationBlocks(meetingTwo.turns);
    expect(blocksTwo.length).toBe(2);

    const makeProps = (meeting: any, blocks: any[]) => ({
      meeting,
      active: true,
      isVisible: true,
      blocks,
      visibleBlocks: blocks.map((block, index) => ({ block, index })),
      meetingSpeakers: meeting.turns,
      transcriptQuery: "",
      myName: "You",
      toneOf: () => 0,
      isRecording: false,
      importBlocked: false,
      speakerBusy: false,
      playable: false,
      isPlayingAudio: false,
      audioCurrentTime: 0,
      playbackSpeed: 1,
      videoSeekVersion: 0,
      transcriptScrollRef: { current: null },
      timelineRefs: { current: new Map<number, HTMLDivElement>() },
      manualScrollUntilRef: { current: 0 },
      scrolledBlockRef: { current: -1 },
      scrollToPassage: () => {},
      onPlayFrom: () => {},
      onShowSpeakers: () => {},
      onAssignTurnIds: async () => {},
      onAligned: () => {},
      onCopyText: () => {},
      onToolbarError: () => {},
    });

    let caughtError: Error | null = null;
    const view = render(
      <CaptureErrorBoundary onError={(e) => { caughtError = e; }}>
        <MeetingDetailTranscriptTab {...makeProps(meetingTwo, blocksTwo)} />
      </CaptureErrorBoundary>,
    );
    // Enter excerpt mode and select the last block (index 1) via its checkbox.
    fireEvent.click(screen.getByTestId("excerpt-select"));
    fireEvent.click(screen.getByTestId("excerpt-passage-1"));
    expect(screen.getByTestId("meetings-panel-span-5").textContent).toContain("1 passage");

    // Same meeting.id, but blocks shrinks from 2 to 1 (e.g. speaker merge / sync refresh).
    const meetingOne = makeDetail(1, {
      turns: [makeTurn("speaker_you", "You", 0, 4000, "Merged passage.", 0)],
    });
    const blocksOne = conversationBlocks(meetingOne.turns);
    expect(blocksOne.length).toBe(1);

    view.rerender(
      <CaptureErrorBoundary onError={(e) => { caughtError = e; }}>
        <MeetingDetailTranscriptTab {...makeProps(meetingOne, blocksOne)} />
      </CaptureErrorBoundary>,
    );

    // Must not throw TypeError reading blocks[lo].start_ms on undefined.
    expect(caughtError).toBeNull();
    expect(screen.getByTestId("meetings-panel-span-5").textContent).toContain(
      "Pick the first passage, then the last.",
    );
  });

  test("f02a_meeting_detail_does_not_linkify_non_http_url_schemes", async () => {
    const details = new Map<number, any>([
      [1, makeDetail(1, { platform: "meet", url: "file:///etc/passwd" })],
      [2, makeDetail(2, { platform: "meet", url: "ms-msdt:/id PCWDiagnostic" })],
      [4, makeDetail(4, { platform: "meet", url: "https://meet.google.com/abc-defg-hij" })],
    ]);
    installMeetingHandlers(() => [], details);

    // 1) file:// must NOT render as a clickable <a href>.
    const v1 = render(<MeetingDetail {...makeMeetingDetailProps(1)} />);
    await waitFor(() => expect(screen.getByTestId("meetings-detail-title-input")).toBeDefined());
    expect(v1.container.querySelector("a.detail-platform-url-link")?.getAttribute("href") ?? null).toBeNull();
    v1.unmount();

    // 2) ms-msdt: must NOT render as a clickable <a href>.
    const v2 = render(<MeetingDetail {...makeMeetingDetailProps(2)} />);
    await waitFor(() => expect(screen.getByTestId("meetings-detail-title-input")).toBeDefined());
    expect(v2.container.querySelector("a.detail-platform-url-link")?.getAttribute("href") ?? null).toBeNull();
    v2.unmount();

    // 3) https: DOES render as a link.
    const v4 = render(<MeetingDetail {...makeMeetingDetailProps(4)} />);
    await waitFor(() => expect(screen.getByTestId("meetings-detail-title-input")).toBeDefined());
    expect(v4.container.querySelector("a.detail-platform-url-link")?.getAttribute("href")).toBe(
      "https://meet.google.com/abc-defg-hij",
    );
  });

  test("f02b_meeting_detail_does_not_crash_on_javascript_url", async () => {
    const details = new Map<number, any>([
      [3, makeDetail(3, { platform: "meet", url: "javascript:alert(1)" })],
    ]);
    installMeetingHandlers(() => [], details);

    let caughtError: Error | null = null;
    const view = render(
      <CaptureErrorBoundary onError={(e) => { caughtError = e; }}>
        <MeetingDetail {...makeMeetingDetailProps(3)} />
      </CaptureErrorBoundary>,
    );
    await waitFor(() =>
      expect(
        Boolean(screen.queryByTestId("meetings-detail-title-input") || screen.queryByTestId("caught-crash")),
      ).toBe(true),
    );
    expect(caughtError?.message ?? null).toBeNull();
    expect(view.container.querySelector("a.detail-platform-url-link")?.getAttribute("href") ?? null).toBeNull();
  });

  test("f03_views_parked_does_not_cancel_active_nuextract_summary_job", async () => {
    const summaryJob = deferred<string[]>();
    const details = new Map<number, any>([[1, makeDetail(1)]]);
    backend.settings = { setup_complete: true, active_engine: "whisper", load_model_on_launch: false };
    installAppBaseHandlers({
      meetings: [makeSummary(1)],
      detailMap: details,
    });
    backend.handlers.set("get_meeting_action_model_status", () => ({ downloaded: true }));
    backend.handlers.set("summarize_meeting", () => summaryJob.promise);

    // Intercept ONLY the 60s park timer so waitFor/short timers work normally without sleeps.
    const realSetTimeout = globalThis.setTimeout;
    const realClearTimeout = globalThis.clearTimeout;
    const parkCallbacks = new Map<number, () => void>();
    let nextFakeId = 900_000;
    (globalThis as any).setTimeout = (fn: any, ms?: number, ...rest: any[]) => {
      if (typeof ms === "number" && ms >= PARK_AFTER_MS) {
        const id = nextFakeId++;
        parkCallbacks.set(id, () => fn(...rest));
        return id as any;
      }
      return realSetTimeout(fn, ms, ...rest);
    };
    (globalThis as any).clearTimeout = (id: any) => {
      if (parkCallbacks.delete(id)) return;
      realClearTimeout(id);
    };

    try {
      render(<App />);
      await settleApp();
      fireEvent.click(screen.getByTestId("mode-toggle-meetings"));
      const writeBtn = await waitFor(() => screen.getByTestId("meetings-write-summary-btn"));
      fireEvent.click(writeBtn);
      await waitFor(() => expect(backend.called("summarize_meeting").length).toBe(1));

      // Hide window and advance past the 60s park delay while NuExtract summary is still running.
      await act(async () => {
        backend.emit("window-hidden", null);
      });
      await waitFor(() => expect(parkCallbacks.size).toBeGreaterThan(0));
      await act(async () => {
        for (const cb of [...parkCallbacks.values()]) cb();
        parkCallbacks.clear();
      });

      // Views must stay mounted and must NOT cancel the active NuExtract summary job.
      expect(backend.called("cancel_meeting_action_generation")).toHaveLength(0);
      expect(Boolean(screen.queryByTestId("meetings-panel"))).toBe(true);
    } finally {
      summaryJob.resolve(["Summary point"]);
      (globalThis as any).setTimeout = realSetTimeout;
      (globalThis as any).clearTimeout = realClearTimeout;
    }
  });

  test("f04a_delete_active_whisper_model_resets_current_model_to_fallback", async () => {
    let whisperList = [
      { id: "large-v3-turbo-q5_0", display_name: "Large v3 Turbo Q5", file_name: "ggml-large-v3-turbo-q5_0.bin", size_mb: 574, has_coreml: false },
      { id: "tiny.en", display_name: "Tiny (English)", file_name: "ggml-tiny.en.bin", size_mb: 75, has_coreml: false },
    ];
    let dlStatus = [
      { id: "whisper-large-v3-turbo-q5_0", downloaded: true, verified: true },
      { id: "whisper-tiny-en", downloaded: true, verified: true },
    ];
    backend.settings = {
      setup_complete: true,
      active_engine: "whisper",
      whisper_model: "large-v3-turbo-q5_0",
      load_model_on_launch: false,
    };
    installAppBaseHandlers({
      engineState: {
        active_engine: "whisper",
        selected_model_id: "large-v3-turbo-q5_0",
        loaded_engine: "whisper",
        loaded_model_id: "large-v3-turbo-q5_0",
        asr_models_loaded: true,
        can_unload_asr: true,
      },
    });
    backend.handlers.set("list_models", () => whisperList);
    backend.handlers.set("get_download_status", () => dlStatus);
    backend.handlers.set("delete_model", ({ modelId }: { modelId: string }) => {
      if (modelId === "whisper-large-v3-turbo-q5_0") {
        whisperList = whisperList.filter((m) => m.id !== "large-v3-turbo-q5_0");
        dlStatus = dlStatus.map((s) => (s.id === modelId ? { ...s, downloaded: false, verified: false } : s));
      }
      return { ok: true, data: "deleted" };
    });

    render(<App />);
    await settleApp();

    // Open Settings -> Models tab
    fireEvent.click(screen.getByTestId("settings-open-btn"));
    fireEvent.click(await waitFor(() => screen.getByTestId("settings-tab-models")));

    // Delete the active Whisper model via its catalog ID ("whisper-large-v3-turbo-q5_0").
    fireEvent.click(await waitFor(() => screen.getByTestId("model-delete-btn-whisper-large-v3-turbo-q5_0")));
    fireEvent.click(await waitFor(() => screen.getByTestId("model-confirm-delete-yes-whisper-large-v3-turbo-q5_0")));

    await waitFor(() => expect(backend.called("delete_model").length).toBe(1));
    await act(async () => { await new Promise((r) => setTimeout(r, 80)); });

    // Open "More models" to see older installed whisper-tiny-en, which should now be the active fallback ("In use").
    const moreToggle = screen.getByTestId("models-more-toggle");
    if (moreToggle.getAttribute("aria-expanded") !== "true") fireEvent.click(moreToggle);
    expect(Boolean(screen.queryByTestId("model-in-use-badge-whisper-tiny-en"))).toBe(true);
  });

  test("f04b_delete_inactive_granite_model_does_not_clear_loaded_cohere_engine", async () => {
    let graniteList = [
      { id: "granite-speech-5", display_name: "Granite Speech 5", model_type: "gguf", size_mb: 700 },
    ];
    let cohereList = [
      { id: "cohere-transcribe-2.0-nano", display_name: "Cohere Transcribe 2 Nano", size_mb: 528 },
    ];
    let dlStatus = [
      { id: "granite-speech-5", downloaded: true, verified: true },
      { id: "cohere-transcribe-2.0-nano", downloaded: true, verified: true },
    ];
    backend.settings = {
      setup_complete: true,
      active_engine: "cohere2",
      cohere2_model: "cohere-transcribe-2.0-nano",
      granite_model: "granite-speech-5",
      load_model_on_launch: true,
    };
    installAppBaseHandlers({
      engineState: {
        active_engine: "cohere2",
        selected_model_id: "cohere-transcribe-2.0-nano",
        loaded_engine: "cohere2",
        loaded_model_id: "cohere-transcribe-2.0-nano",
        asr_models_loaded: true,
        can_unload_asr: true,
      },
    });
    backend.handlers.set("list_granite_models", () => graniteList);
    backend.handlers.set("list_cohere2_models", () => cohereList);
    backend.handlers.set("get_download_status", () => dlStatus);
    backend.handlers.set("delete_model", ({ modelId }: { modelId: string }) => {
      if (modelId === "granite-speech-5") {
        graniteList = [];
        dlStatus = dlStatus.map((s) => (s.id === modelId ? { ...s, downloaded: false, verified: false } : s));
      }
      return { ok: true, data: "deleted" };
    });

    render(<App />);
    await waitFor(() => expect(backend.called("init_cohere2").length).toBe(1), { timeout: 3000 });
    await act(async () => { await new Promise((r) => setTimeout(r, 80)); });

    // Delete INACTIVE Granite model while Cohere is active and already loaded.
    fireEvent.click(screen.getByTestId("settings-open-btn"));
    fireEvent.click(await waitFor(() => screen.getByTestId("settings-tab-models")));
    fireEvent.click(await waitFor(() => screen.getByTestId("models-more-toggle")));
    fireEvent.click(await waitFor(() => screen.getByTestId("model-delete-btn-granite-speech-5")));
    fireEvent.click(await waitFor(() => screen.getByTestId("model-confirm-delete-yes-granite-speech-5")));
    await waitFor(() => expect(backend.called("delete_model").length).toBe(1));
    await act(async () => { await new Promise((r) => setTimeout(r, 80)); });

    // Now finish an unrelated background download of cohere-transcribe-2.0.
    // Because loadedEngine must STILL be "cohere2" (not cleared to null by deleting Granite),
    // App.tsx's `if (loadedEngine) return;` guard must prevent auto-loading cohere-transcribe-2.0!
    cohereList = [
      ...cohereList,
      { id: "cohere-transcribe-2.0", display_name: "Cohere Transcribe 2", size_mb: 2350 },
    ];
    await act(async () => {
      backend.emit("download-progress", {
        model_id: "cohere-transcribe-2.0",
        request_id: null,
        status: "done",
        total_bytes: 100,
        downloaded_bytes: 100,
        current_file: 1,
        total_files: 1,
      });
      await new Promise((r) => setTimeout(r, 120));
    });

    expect(backend.called("init_cohere2").map((c) => c.args?.modelId)).toEqual(["cohere-transcribe-2.0-nano"]);
  });

  test("f08_meetings_synced_deselects_remotely_removed_meeting", async () => {
    let list = [makeSummary(10), makeSummary(11)];
    const details = new Map<number, any>([
      [10, makeDetail(10)],
      [11, makeDetail(11)],
    ]);
    installMeetingHandlers(() => list, details);

    render(
      <MeetingsPanel
        activeMeeting={null}
        isRecording={false}
        isDualChannelRecording={false}
        onStartDualRecording={() => {}}
        onStopRecording={() => {}}
      />,
    );

    const titleInput = await waitFor(
      () => screen.getByTestId("meetings-detail-title-input") as HTMLInputElement,
    );
    await waitFor(() => expect(titleInput.value).toBe("Meeting 10"));

    // Remote device deletes Meeting 10 and syncs.
    list = [makeSummary(11)];
    await act(async () => {
      backend.emit("meetings-synced", { changed_ids: [], removed_ids: [10] });
    });

    await waitFor(() => expect(Boolean(screen.queryByTestId("meetings-card-10"))).toBe(false));
    // Meeting 10 must no longer remain open in MeetingDetail.
    const currentInput = screen.queryByTestId("meetings-detail-title-input") as HTMLInputElement | null;
    expect(currentInput?.value).not.toBe("Meeting 10");
  });

  test("f09_failed_action_toggle_preserves_freshly_synced_items", async () => {
    const saveGate = deferred<void>();
    const initialItems = [
      { id: "a1", task: "Send slides", assignee: "You", status: "todo" },
    ];
    const syncedItems = [
      { id: "a1", task: "Send slides", assignee: "You", status: "todo" },
      { id: "a2", task: "Synced from laptop", assignee: "Sam", status: "todo" },
    ];
    let currentDetail = makeDetail(1, { action_items: initialItems });
    installMeetingHandlers(() => [makeSummary(1)], new Map([[1, currentDetail]]));
    backend.handlers.set("get_meeting_detail", () => currentDetail);
    backend.handlers.set("save_meeting_action_items", () => saveGate.promise);

    const view = render(<MeetingDetail {...makeMeetingDetailProps(1, { refreshKey: 0 })} />);
    const checkbox = await waitFor(() => screen.getByTestId("meetings-action-a1") as HTMLInputElement);
    expect(Boolean(screen.queryByTestId("meetings-action-a2"))).toBe(false);

    // Toggle a1 -> optimistic update starts, save_meeting_action_items is in flight.
    fireEvent.click(checkbox);
    await waitFor(() => expect(backend.called("save_meeting_action_items").length).toBe(1));

    // Before the save settles, a sync refresh delivers a newer 2-item list (with a2).
    currentDetail = makeDetail(1, { action_items: syncedItems });
    view.rerender(<MeetingDetail {...makeMeetingDetailProps(1, { refreshKey: 1 })} />);
    await waitFor(() => expect(Boolean(screen.queryByTestId("meetings-action-a2"))).toBe(true));

    // Now the stale save rejects due to optimistic-concurrency mismatch.
    await act(async () => {
      saveGate.reject(new Error("Action items changed on another device"));
      await new Promise((r) => setTimeout(r, 20));
    });

    // Error must show AND the freshly synced item a2 must NOT be clobbered by stale rollback.
    await waitFor(() => expect(screen.getByTestId("meetings-panel-p-3").textContent).toContain("Could not save"));
    expect(Boolean(screen.queryByTestId("meetings-action-a2"))).toBe(true);
  });

  test("f11a_setup_complete_awaits_store_set_before_store_save", async () => {
    backend.settings = { setup_complete: true, active_engine: "whisper", load_model_on_launch: false };
    installAppBaseHandlers();

    const storeObj = await Store.load("settings.json");
    const origSet = storeObj.set;
    const origSave = storeObj.save;
    const events: string[] = [];
    const setGate = deferred<void>();

    storeObj.set = async (key: string, value: unknown) => {
      events.push(`set:start:${key}`);
      if (key === "setup_complete") await setGate.promise;
      await origSet(key, value);
      events.push(`set:end:${key}`);
    };
    storeObj.save = async () => {
      events.push("save");
      await origSave();
    };

    try {
      render(<App />);
      await settleApp();
      await act(async () => {
        (window as any).__TAURSCRIBE_TEST__.completeSetup({
          openSettings: false,
          useCase: "meetings",
        });
      });
      setGate.resolve();
      await act(async () => {
        await new Promise((r) => setTimeout(r, 40));
      });

      // App startup can save settings before setup finishes (after the store was
      // wrapped): the save that matters is the first one after setup's writes began.
      const endIdx = events.indexOf("set:end:setup_complete");
      const saveIdx = events.indexOf("save", events.indexOf("set:start:setup_complete"));
      expect(endIdx).toBeGreaterThan(-1);
      expect(saveIdx).toBeGreaterThan(endIdx);
    } finally {
      storeObj.set = origSet;
      storeObj.save = origSave;
    }
  });

  test("f11b_setup_complete_persists_when_initial_store_load_failed", async () => {
    installAppBaseHandlers();
    const origLoad = Store.load;
    let shouldFail = true;
    (Store as any).load = async (path: string) => {
      if (shouldFail) throw new Error("transient store failure");
      return origLoad(path);
    };
    resetSettingsStore();

    try {
      render(<App />);
      await waitFor(
        () => expect((window as any).__TAURSCRIBE_TEST__?.completeSetup).toBeDefined(),
        { timeout: 3000 },
      );
      await act(async () => {
        await new Promise((r) => setTimeout(r, 80));
      });

      // Store is healthy again when user finishes SetupWizard.
      shouldFail = false;
      await act(async () => {
        (window as any).__TAURSCRIBE_TEST__.completeSetup({
          openSettings: false,
          useCase: "meetings",
        });
        await new Promise((r) => setTimeout(r, 60));
      });

      expect(backend.settings.setup_complete).toBe(true);
      expect(backend.settings.onboarding_use_case).toBe("meetings");
    } finally {
      (Store as any).load = origLoad;
      resetSettingsStore();
    }
  });

  test("f16_clearing_meeting_title_restores_saved_title_and_unblocks_sync", async () => {
    let currentTitle = "Quarterly Review";
    installMeetingHandlers(() => [makeSummary(1, { title: currentTitle })], new Map());
    backend.handlers.set("get_meeting_detail", () => makeDetail(1, { title: currentTitle }));

    const view = render(<MeetingDetail {...makeMeetingDetailProps(1, { refreshKey: 0 })} />);
    const input = await waitFor(
      () => screen.getByTestId("meetings-detail-title-input") as HTMLInputElement,
    );
    await waitFor(() => expect(input.value).toBe("Quarterly Review"));

    // Clear the title completely and blur.
    fireEvent.change(input, { target: { value: "" } });
    fireEvent.blur(input);

    // Blurring an empty title must restore record.title instead of leaving titleDraft.current = "".
    expect(input.value).toBe("Quarterly Review");

    // Subsequent sync refresh must also propagate into the title input.
    currentTitle = "Synced Title";
    view.rerender(<MeetingDetail {...makeMeetingDetailProps(1, { refreshKey: 1 })} />);
    await waitFor(() => expect(input.value).toBe("Synced Title"));
  });

  test("f17a_open_live_draft_ignores_stale_response_after_selecting_meeting", async () => {
    const pieces = [{ start_ms: 0, end_ms: 2000, text: "Draft line.", catch_up: false }];
    let draftGate: ReturnType<typeof deferred<typeof pieces>> | null = null;
    const list = [makeSummary(1), makeSummary(2)];
    const details = new Map<number, any>([
      [1, makeDetail(1)],
      [2, makeDetail(2)],
    ]);
    installMeetingHandlers(() => list, details);
    backend.handlers.set("get_meeting_import_status", () => ({
      running: true,
      title: "Standup",
      platform: "zoom",
      startedAt: Date.now(),
      job_id: "j1",
      queued_recordings: [],
    }));
    backend.handlers.set("get_meeting_live_draft", () => (draftGate ? draftGate.promise : pieces));

    render(
      <MeetingsPanel
        activeMeeting={null}
        isRecording={false}
        isDualChannelRecording={false}
        onStartDualRecording={() => {}}
        onStopRecording={() => {}}
      />,
    );

    const readLiveBtn = await waitFor(() => screen.getByTestId("meetings-processing-read-live-btn"));

    // Delay openLiveDraft's IPC, click Read live transcript, then immediately select saved Meeting 2.
    draftGate = deferred<typeof pieces>();
    fireEvent.click(readLiveBtn);
    fireEvent.click(screen.getByTestId("meetings-card-2"));
    await waitFor(() =>
      expect((screen.getByTestId("meetings-detail-title-input") as HTMLInputElement).value).toBe("Meeting 2"),
    );

    // Now resolve the stale openLiveDraft IPC.
    await act(async () => {
      draftGate!.resolve(pieces);
      await new Promise((r) => setTimeout(r, 30));
    });

    // Saved Meeting 2 must stay open; stale live draft must NOT hijack the pane.
    expect(Boolean(screen.queryByTestId("live-draft"))).toBe(false);
    expect((screen.queryByTestId("meetings-detail-title-input") as HTMLInputElement | null)?.value).toBe("Meeting 2");
  });

  test("f17b_focus_request_not_cleared_when_active_list_empty", async () => {
    const listGate = deferred<any[]>();
    const details = new Map<number, any>([[42, makeDetail(42, { title: "Archived Gem", archived: true })]]);
    installMeetingHandlers(() => [], details);
    backend.handlers.set("list_meetings", () => listGate.promise);

    render(
      <MeetingsPanel
        focusRequest={{ id: 42, request: 1, startMs: null }}
        activeMeeting={null}
        isRecording={false}
        isDualChannelRecording={false}
        onStartDualRecording={() => {}}
        onStopRecording={() => {}}
      />,
    );

    // Wait for Meeting 42 detail to load.
    const input = await waitFor(
      () => screen.getByTestId("meetings-detail-title-input") as HTMLInputElement,
    );
    expect(input.value).toBe("Archived Gem");

    // Active (non-archived) list finishes loading with 0 items.
    await act(async () => {
      listGate.resolve([]);
      await new Promise((r) => setTimeout(r, 30));
    });

    // Focused archived meeting 42 must NOT be closed just because the active list is empty.
    expect((screen.queryByTestId("meetings-detail-title-input") as HTMLInputElement | null)?.value).toBe(
      "Archived Gem",
    );
  });

  test("f19_use_speech_machine_updates_when_onboarding_use_case_changes", async () => {
    backend.handlers.set("get_system_info", () => ({
      cpu_name: "Apple M3",
      cpu_cores: 8,
      ram_total_gb: 16,
      gpu_name: "Apple M3",
      cuda_available: false,
      vram_gb: null,
      backend_hint: "Metal",
    }));
    backend.handlers.set("is_apple_silicon", () => true);

    const storeObj = (await Store.load("settings.json")) as any;
    const origSet = storeObj.set;
    const origOnKeyChange = storeObj.onKeyChange;
    const origOnChange = storeObj.onChange;
    const anyListeners = new Set<(key: string, value: unknown) => void>();
    const keyListeners = new Map<string, Set<(value: unknown) => void>>();

    storeObj.onChange = async (cb: (key: string, value: unknown) => void) => {
      anyListeners.add(cb);
      return () => { anyListeners.delete(cb); };
    };
    storeObj.onKeyChange = async (key: string, cb: (value: unknown) => void) => {
      if (!keyListeners.has(key)) keyListeners.set(key, new Set());
      keyListeners.get(key)!.add(cb);
      return () => { keyListeners.get(key)?.delete(cb); };
    };
    storeObj.set = async (key: string, value: unknown) => {
      await origSet(key, value);
      for (const cb of anyListeners) cb(key, value);
      for (const cb of keyListeners.get(key) ?? []) cb(value);
    };

    try {
      const { result } = renderHook(() => useSpeechMachine());
      await waitFor(() => expect(result.current).not.toBeNull());
      expect(result.current!.useCase).toBe("quick_notes");

      await act(async () => {
        await storeObj.set("onboarding_use_case", "multilingual");
        await new Promise((r) => setTimeout(r, 30));
      });

      expect(result.current!.useCase).toBe("multilingual");
    } finally {
      storeObj.set = origSet;
      storeObj.onKeyChange = origOnKeyChange;
      storeObj.onChange = origOnChange;
    }
  });
});

// ═══════════════════════════════════════════════════════════════════════════
// NEW NEARBY BUGS DISCOVERED BY TRACK F1
// ═══════════════════════════════════════════════════════════════════════════

describe("track_f1 new bugs", () => {
  test("f1_n1_use_active_meeting_ignores_other_tab_events_sharing_browser_pid", async () => {
    const callA = {
      platform: "meet",
      app_name: "Google Chrome",
      title: "Design Review",
      url: "https://meet.google.com/aaa-bbbb-ccc",
      pid: 500,
      is_using_mic: true,
      is_playing_audio: true,
      confidence: 95,
      should_record: true,
    };
    const callB = {
      platform: "meet",
      app_name: "Google Chrome",
      title: "Other Standup",
      url: "https://meet.google.com/xxx-yyyy-zzz",
      pid: 500,
      is_using_mic: false,
      is_playing_audio: false,
      confidence: 80,
      should_record: false,
    };
    backend.handlers.set("scan_active_meetings", () => [callA]);
    backend.handlers.set("get_meeting_detection_status", () => ({ active_meetings: [callA] }));

    const { result } = renderHook(() => useActiveMeeting(true));
    await waitFor(() => expect(result.current?.url).toBe(callA.url));

    // Sibling tab Call B in the SAME browser process (pid 500) ends.
    await act(async () => {
      backend.emit("meeting-ended", callB);
    });
    expect(result.current?.url).toBe(callA.url);

    // Sibling tab Call B updates while Call A is being recorded.
    await act(async () => {
      backend.emit("meeting-changed", callB);
    });
    expect(result.current?.url).toBe(callA.url);
  });

  test("f1_n2_transcript_search_arrow_and_home_end_keys_do_not_switch_detail_tab", async () => {
    const details = new Map<number, any>([[1, makeDetail(1)]]);
    installMeetingHandlers(() => [makeSummary(1)], details);

    render(<MeetingDetail {...makeMeetingDetailProps(1)} />);
    const transcriptTab = await waitFor(() => screen.getByTestId("meetings-tab-transcript"));
    fireEvent.click(transcriptTab);
    expect(transcriptTab.getAttribute("aria-selected")).toBe("true");

    const searchInput = screen.getByTestId("meetings-transcript-search") as HTMLInputElement;
    fireEvent.change(searchInput, { target: { value: "Hello" } });

    // Moving the text cursor inside the transcript search box must NOT switch tabs!
    fireEvent.keyDown(searchInput, { key: "ArrowLeft" });
    expect(screen.getByTestId("meetings-tab-transcript").getAttribute("aria-selected")).toBe("true");
    expect(Boolean(screen.queryByTestId("meetings-transcript-search"))).toBe(true);

    fireEvent.keyDown(searchInput, { key: "ArrowRight" });
    expect(screen.getByTestId("meetings-tab-transcript").getAttribute("aria-selected")).toBe("true");

    fireEvent.keyDown(searchInput, { key: "Home" });
    expect(screen.getByTestId("meetings-tab-transcript").getAttribute("aria-selected")).toBe("true");

    fireEvent.keyDown(searchInput, { key: "End" });
    expect(screen.getByTestId("meetings-tab-transcript").getAttribute("aria-selected")).toBe("true");
  });

  test("f1_n3_app_keeps_views_unparked_when_unrelated_queued_job_finishes", async () => {
    backend.settings = { setup_complete: true, active_engine: "whisper", load_model_on_launch: false };
    installAppBaseHandlers({ meetings: [makeSummary(1)] });

    const realSetTimeout = globalThis.setTimeout;
    const realClearTimeout = globalThis.clearTimeout;
    const parkCallbacks = new Map<number, () => void>();
    let nextFakeId = 910_000;
    (globalThis as any).setTimeout = (fn: any, ms?: number, ...rest: any[]) => {
      if (typeof ms === "number" && ms >= PARK_AFTER_MS) {
        const id = nextFakeId++;
        parkCallbacks.set(id, () => fn(...rest));
        return id as any;
      }
      return realSetTimeout(fn, ms, ...rest);
    };
    (globalThis as any).clearTimeout = (id: any) => {
      if (parkCallbacks.delete(id)) return;
      realClearTimeout(id);
    };

    try {
      render(<App />);
      await settleApp();

      // Job j1 starts processing; j2 is queued and then cancelled while j1 is STILL active.
      await act(async () => {
        backend.emit("meeting-processing-started", { job_id: "j1", title: "Active Call", platform: "zoom" });
        backend.emit("meeting-processing-queued", { job_id: "j2", title: "Queued Call" });
        backend.emit("meeting-processing-finished", {
          job_id: "j2",
          meeting_id: null,
          error: null,
          cancelled: true,
        });
      });

      // Hide window and expire the 60s park timer.
      await act(async () => {
        backend.emit("window-hidden", null);
      });
      await waitFor(() => expect(parkCallbacks.size).toBeGreaterThan(0));
      await act(async () => {
        for (const cb of [...parkCallbacks.values()]) cb();
        parkCallbacks.clear();
      });

      // j1 is STILL processing, so App must NOT park/unmount MeetingsPanel.
      expect(Boolean(screen.queryByTestId("meetings-panel"))).toBe(true);
    } finally {
      (globalThis as any).setTimeout = realSetTimeout;
      (globalThis as any).clearTimeout = realClearTimeout;
    }
  });

  test("f1_n4_live_draft_closes_when_viewed_job_is_cancelled_or_fails", async () => {
    const pieces = [{ start_ms: 0, end_ms: 2000, text: "Draft line.", catch_up: false }];
    installMeetingHandlers(() => [makeSummary(1)], new Map([[1, makeDetail(1)]]));
    backend.handlers.set("get_meeting_import_status", () => ({
      running: true,
      title: "Standup",
      platform: "zoom",
      startedAt: Date.now(),
      job_id: "j1",
      queued_recordings: [],
    }));
    backend.handlers.set("get_meeting_live_draft", () => pieces);

    render(
      <MeetingsPanel
        activeMeeting={null}
        isRecording={false}
        isDualChannelRecording={false}
        onStartDualRecording={() => {}}
        onStopRecording={() => {}}
      />,
    );

    const readBtn = await waitFor(() => screen.getByTestId("meetings-processing-read-live-btn"));
    fireEvent.click(readBtn);
    await waitFor(() => expect(screen.getByTestId("live-draft-state").textContent).toContain("still processing"));

    // Job j1 is cancelled (not saved).
    await act(async () => {
      backend.emit("meeting-processing-finished", {
        job_id: "j1",
        meeting_id: null,
        error: null,
        cancelled: true,
      });
    });

    // LiveDraftTranscript must NOT stay stuck saying "Live transcript · still processing".
    expect(screen.queryByTestId("live-draft-state")?.textContent ?? null).toBeNull();
  });
});
