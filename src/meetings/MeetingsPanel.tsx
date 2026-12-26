import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { MutableRefObject, ReactNode, RefObject } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { save as saveDialog } from "@tauri-apps/plugin-dialog";
import { ask } from "@tauri-apps/plugin-dialog";
import { IconBookmark, IconCheck, IconChevronDown, IconEdit, IconFileText, IconPlus, IconRecord, IconStop, IconUsers, IconVideo } from "../shared/Icons";
import { DeleteMeetingDialog } from "./DeleteMeetingDialog";
import { LiveDraftTranscript, LiveMeetingTranscript, type LivePiece } from "./LiveMeetingTranscript";
import { MeetingLibrary, type ImportPreviewParagraphs, type LibraryProcessing, type ProcessingFailure } from "./MeetingLibrary";
import { MeetingDetail, meetingSummaryText, transcriptText, type DetailCommands, type MeetingJump, type OpenMeetingSnapshot } from "./MeetingDetail";
import { MeetingMenu, type ExportFormat, type MeetingMenuPage } from "./MeetingMenu";
import { MeetingRecordingImport, type ImportTriggerState, type MeetingImportRequest } from "./MeetingRecordingImport";
import { MeetingTranscriptImport } from "./MeetingTranscriptImport";
import { MeetingReviewModal } from "./MeetingReviewModal";
import { Menu } from "../shared/Menu";
import { Presence } from "../shared/Presence";
import { SpeakerVaultModal } from "./SpeakerVaultModal";
import type { MeetingFocus } from "../shared/LibrarySearch";
import type { MeetingInfo } from "./MeetingHeaderPill";
import { MeetingLiveMeters, dayBucket, exportFileName, speakerInitials, type MeetingImportStatus } from "./MeetingsPanelParts";
import { MODELS } from "../settings/types";
import type { MeetingDetailRecord, MeetingSummaryRecord, PlatformCount } from "../shared/types/meetings";
import { EVENTS } from "../events";
import { useMeetingWaiting, WAITING_TEXT } from "./useMeetingWaiting";
import { copyText as copyToClipboard } from "../shared/clipboard";
import { formatTotalDuration } from "../shared/formatTime";
import { ignorableSite, ignoreSite, loadIgnoredSites, onIgnoredSitesChange, unignoreSite } from "./ignoredSites";
import { log } from "../shared/log";
import { meetingModelFor, onMeetingModelChange, recommendedMeetingModel, type SpeechModelChoice } from "./meetingModel";
import { shownName, useMyName } from "./myName";
import { requestImportStop } from "./importBatch";
import "./MeetingLibrary.css";
import "./MeetingDetail.css";
import "./MeetingWorkspace.css";
import "./MeetingStudio.css";

export { dayBucket, exportFileName, speakerInitials };

interface MeetingActionsMenuProps {
  moreOpen: boolean;
  morePoint: { x: number; y: number } | null;
  moreAnchorRef: RefObject<HTMLButtonElement | null>;
  menuTargetId: number | null;
  menuPage: MeetingMenuPage;
  onMenuPage: (page: MeetingMenuPage) => void;
  onClose: () => void;
  meetings: MeetingSummaryRecord[];
  selectedMeetingId: number | null;
  showArchived: boolean;
  ignoredSites: string[];
  snapshot: OpenMeetingSnapshot | null;
  commandsRef: MutableRefObject<DetailCommands | null>;
  runMenu: (action: () => void) => () => void;
  onSelectMeeting: (id: number) => void;
  onFocusTitle: (id: number) => void;
  onLoadMeeting: (id: number) => Promise<MeetingDetailRecord | null>;
  onCopyTranscript: (meeting: MeetingDetailRecord) => Promise<void>;
  onCopySummary: (meeting: MeetingDetailRecord) => Promise<void>;
  onCopyLink: (url: string) => Promise<void>;
  onExport: (format: ExportFormat, target: { id: number; title: string }) => Promise<void>;
  onReveal: (path: string | null | undefined) => void;
  onSetArchived: (meetingId: number, archived: boolean) => Promise<void>;
  onToggleIgnoredSite: (site: string) => Promise<void>;
  onDelete: (target: Pick<MeetingSummaryRecord, "id" | "title" | "created_at" | "duration_ms">) => void;
  onEditDetails: (meetingId: number) => void;
  onMoveToFiles: (meeting: MeetingDetailRecord) => Promise<void>;
}

export function MeetingActionsMenu({
  moreOpen, morePoint, moreAnchorRef, menuTargetId, menuPage, onMenuPage, onClose,
  meetings, selectedMeetingId, showArchived, ignoredSites, snapshot, commandsRef, runMenu,
  onSelectMeeting, onFocusTitle, onLoadMeeting, onCopyTranscript, onCopySummary, onCopyLink,
  onExport, onReveal, onSetArchived, onToggleIgnoredSite, onDelete, onEditDetails, onMoveToFiles,
}: MeetingActionsMenuProps) {
  const fileManager = navigator.userAgent.includes("Windows") ? "Explorer" : "Finder";
  const row = menuTargetId === null ? null : meetings.find(m => m.id === menuTargetId) ?? null;
  const meeting = snapshot?.meeting ?? null;
  const meetingArchived = meetings.find(m => m.id === meeting?.id)?.archived ?? showArchived;
  const meetingSite = ignorableSite(meeting);
  const rowSite = row ? ignorableSite(row) : null;
  return (
    <Menu anchorRef={menuTargetId === null ? moreAnchorRef : undefined} anchorPoint={morePoint} open={moreOpen} onClose={onClose}
      label="Meeting actions" page={menuPage} onBack={menuPage === "main" ? undefined : () => onMenuPage("main")}>
      {row ? (
        <MeetingMenu variant="row" page={menuPage} onPage={onMenuPage} isOpen={row.id === selectedMeetingId}
          archived={!!row.archived} hasAudio={row.has_audio && !row.audio_missing} hasLink={!!row.url} hasSummary fileManager={fileManager} run={runMenu}
          site={rowSite} siteIgnored={!!rowSite && ignoredSites.includes(rowSite)}
          on={{
            open: () => onSelectMeeting(row.id),
            rename: () => { if (selectedMeetingId !== row.id) onSelectMeeting(row.id); onFocusTitle(row.id); },
            copyTranscript: () => { void onLoadMeeting(row.id).then(m => { if (m) void onCopyTranscript(m); }); },
            copySummary: () => { void onLoadMeeting(row.id).then(m => { if (m) void onCopySummary(m); }); },
            copyLink: () => void onCopyLink(row.url),
            exportAs: format => void onExport(format, row),
            reveal: () => { void onLoadMeeting(row.id).then(m => { if (m) onReveal(m.audio_path); }); },
            archive: () => void onSetArchived(row.id, !row.archived),
            ignoreSite: () => { if (rowSite) void onToggleIgnoredSite(rowSite); },
            remove: () => onDelete(row),
          }} />
      ) : (
        <MeetingMenu variant="detail" page={menuPage} onPage={onMenuPage} disabled={!meeting}
          hasAudio={!!meeting?.audio_path && !meeting.audio_missing && !snapshot?.audioFailed} hasLink={!!meeting?.url}
          hasSummary={!!meeting && (meeting.summary.length > 0 || (snapshot?.actionItems.length ?? 0) > 0)}
          canMoveToFiles={meeting?.recording_sources?.length === 1} archived={meetingArchived} fileManager={fileManager} run={runMenu}
          site={meetingSite} siteIgnored={!!meetingSite && ignoredSites.includes(meetingSite)}
          on={{
            copyTranscript: () => { if (meeting) void onCopyTranscript(meeting); },
            copySummary: () => { if (meeting) void onCopySummary(meeting); },
            copyLink: () => { if (meeting) void onCopyLink(meeting.url); },
            exportAs: format => { if (meeting) void onExport(format, meeting); },
            rename: () => { if (meeting) onFocusTitle(meeting.id); },
            editDetails: () => { if (meeting) onEditDetails(meeting.id); },
            search: () => commandsRef.current?.focusTranscriptSearch(),
            reveal: () => onReveal(meeting?.audio_path),
            moveToFiles: () => { if (meeting) void onMoveToFiles(meeting); },
            archive: () => { if (meeting) void onSetArchived(meeting.id, !meetingArchived); },
            ignoreSite: () => { if (meetingSite) void onToggleIgnoredSite(meetingSite); },
            retranscribe: () => commandsRef.current?.showView("tools"),
            trim: meeting?.audio_path && !meeting.audio_missing ? () => commandsRef.current?.scrollTrim() : undefined,
            remove: () => { if (meeting) onDelete(meeting); },
          }} />
      )}
    </Menu>
  );
}

interface MeetingsPanelProps {
  focusRequest?: MeetingFocus | null;
  /** The request was opened: forget it, so this panel opening again (after the window was hidden) doesn't play it again. */
  onFocusHandled?: () => void;
  onBookmarkRecording?: () => void;
  modelId?: string | null;
  /** Downloaded speech models a meeting can be transcribed with. */
  speechModels?: SpeechModelChoice[];
  useGpu?: boolean;
  activeMeeting: MeetingInfo | null;
  callEnded?: boolean;
  getRecordingMs?: () => number;
  isRecording: boolean;
  isDualChannelRecording: boolean;
  onStartDualRecording: () => void;
  onStopRecording: () => void;
  onOpenSettings?: () => void;
  /** Opens Settings → Models (speaker recognition model for the Speaker Vault). */
  onOpenModelSettings?: () => void;
  onOpenActionModelSettings?: () => void;
  /** The selected speech engine has no model downloaded: meetings can't be transcribed. */
  speechModelMissing?: boolean;
  /** Shows the in-person recording section (InPersonPanel). */
  onRecordInPerson?: () => void;
  /** The in-person recording section, shown at the top while open. */
  inPerson?: ReactNode;
  isVisible?: boolean;
  importBlocked?: boolean;
  /** Recordings to open in the import dialog (Files → "Process as meeting…"). */
  importRequest?: MeetingImportRequest | null;
  hasDiarizationModel?: boolean;
  onImportProcessingChange?: (busy: boolean) => void;
  /** A meeting was moved to Files ("Move to Files…"); shows that entry. */
  onMovedToFiles?: (fileId: number) => void;
}

export function MeetingsPanel({
  focusRequest, onFocusHandled, onBookmarkRecording,
  modelId, useGpu, speechModels = [],
  activeMeeting,
  callEnded = false,
  getRecordingMs,
  isRecording,
  isDualChannelRecording,
  onStartDualRecording,
  onStopRecording,
  onOpenModelSettings, onOpenActionModelSettings, speechModelMissing = false,
  onRecordInPerson,
  inPerson,
  isVisible = true,
  importBlocked = false,
  importRequest = null,
  hasDiarizationModel = true,
  onImportProcessingChange,
  onMovedToFiles,
}: MeetingsPanelProps) {
  const [recordingMs, setRecordingMs] = useState(0);
  useEffect(() => {
    if (!isRecording || !isDualChannelRecording || !getRecordingMs || !isVisible) return;
    const update = () => setRecordingMs(getRecordingMs());
    update();
    const timer = setInterval(update, 1000);
    return () => clearInterval(timer);
  }, [isRecording, isDualChannelRecording, getRecordingMs, isVisible]);
  const recordingClock = new Date(Math.max(0, recordingMs)).toISOString().slice(11, 19);
  const recordingRef = useRef(isRecording);
  recordingRef.current = isRecording;
  const visibleRef = useRef(isVisible);
  visibleRef.current = isVisible;

  const [meetings, setMeetings] = useState<MeetingSummaryRecord[]>([]);
  const [selectedMeetingId, setSelectedMeetingId] = useState<number | null>(null);
  const [loadingList, setLoadingList] = useState(false);
  const [listError, setListError] = useState("");
  const [searchQuery, setSearchQuery] = useState("");
  const [selectedPlatform, setSelectedPlatform] = useState("All");
  const [showArchived, setShowArchived] = useState(false);
  const [ignoredSites, setIgnoredSites] = useState<string[]>([]);
  const [platformCounts, setPlatformCounts] = useState<PlatformCount[]>([]);
  const [historyPages, setHistoryPages] = useState(1);
  const [toolbarError, setToolbarError] = useState("");
  const [deleteTarget, setDeleteTarget] = useState<Pick<MeetingSummaryRecord, "id" | "title" | "created_at" | "duration_ms"> | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [deleteError, setDeleteError] = useState("");
  const [detailRefresh, setDetailRefresh] = useState(0);
  const [jump, setJump] = useState<MeetingJump | null>(null);
  const [moreOpen, setMoreOpen] = useState(false);
  const [morePoint, setMorePoint] = useState<{ x: number; y: number } | null>(null);
  const [menuTargetId, setMenuTargetId] = useState<number | null>(null);
  const [menuPage, setMenuPage] = useState<MeetingMenuPage>("main");
  const [isVaultOpen, setIsVaultOpen] = useState(false);
  // "Add meeting ▾": one menu for importing a recording or adding a transcript.
  const [addMeetingOpen, setAddMeetingOpen] = useState(false);
  const closeAddMeeting = useCallback(() => setAddMeetingOpen(false), []);
  const addMeetingAnchor = useRef<HTMLButtonElement>(null);
  const openRecordingImport = useRef<(() => void) | null>(null);
  const openTranscriptImport = useRef<(() => void) | null>(null);
  const [importTrigger, setImportTrigger] = useState<ImportTriggerState>({ label: "Import recording…", disabled: false });
  const [reviewMeetingId, setReviewMeetingId] = useState<number | null>(null);
  const [myTasksOpen, setMyTasksOpen] = useState(false);
  const [liveOpen, setLiveOpen] = useState(false);
  const [queuedRecordings, setQueuedRecordings] = useState<{ job_id: string; title: string }[]>([]);
  const [processing, setProcessing] = useState<{ title: string; platform: string; startedAt: number; stage?: string; job_id?: string } | null>(null);
  const [importPreview, setImportPreview] = useState<ImportPreviewParagraphs | null>(null);
  const [showImportPreview, setShowImportPreview] = useState(false);
  // A stopped meeting's live transcript, read while it waits or processes.
  const [liveDraft, setLiveDraft] = useState<{ jobId: string; title: string; pieces: LivePiece[] } | null>(null);
  const liveDraftRef = useRef(liveDraft);
  liveDraftRef.current = liveDraft;
  const [liveDraftJobs, setLiveDraftJobs] = useState<string[]>([]);
  const [failures, setFailures] = useState<ProcessingFailure[]>([]);
  const failureIds = useRef(0);
  const processingTitle = useRef("");
  // Kept until dismissed: with meetings back to back, the next one starts at once.
  const addFailure = useCallback((message: string, imported = false) => {
    const failure = { id: ++failureIds.current, title: processingTitle.current, message, imported };
    setFailures(current => [...current, failure]);
  }, []);
  const [processingStopped, setProcessingStopped] = useState(false);
  const [keptRecordingId, setKeptRecordingId] = useState<number | null>(null);
  const [stoppingProcessing, setStoppingProcessing] = useState(false);
  const [processingElapsed, setProcessingElapsed] = useState(0);
  const [defaultMeetingModel, setDefaultMeetingModel] = useState<string | null>(null);
  const [pickedMeetingModel, setPickedMeetingModel] = useState<string | null>(null);

  const showArchivedRef = useRef(showArchived);
  showArchivedRef.current = showArchived;
  const searchQueryRef = useRef(searchQuery);
  const selectedPlatformRef = useRef(selectedPlatform);
  searchQueryRef.current = searchQuery;
  selectedPlatformRef.current = selectedPlatform;
  const selectedMeetingIdRef = useRef<number | null>(null);
  const listRequestRef = useRef(0);
  const historyPagesRef = useRef(historyPages);
  historyPagesRef.current = historyPages;
  const listChosen = useRef(false);
  const previewOpenRef = useRef(false);
  const processingJobRef = useRef<string | undefined>(undefined);
  const menuMeetingRef = useRef<number | null>(null);
  const moreAnchorRef = useRef<HTMLButtonElement>(null);
  const jumpNonce = useRef(0);
  const meetingDropTargetRef = useRef<HTMLDivElement>(null);
  const snapshotRef = useRef<OpenMeetingSnapshot | null>(null);
  const commandsRef = useRef<DetailCommands | null>(null);
  const wasRecordingCall = useRef(false);

  const myName = useMyName();
  const who = (speaker: string) => shownName(speaker, myName);
  const meetingModelId = meetingModelFor(speechModels, pickedMeetingModel ?? defaultMeetingModel, modelId);
  const recommendedModelId = recommendedMeetingModel(speechModels, modelId);
  const isRecordingCall = isRecording && isDualChannelRecording;
  const liveInPane = isRecordingCall && !selectedMeetingId && !showImportPreview && !liveDraft;

  const reportError = useCallback((id: number, message: string) => {
    if (selectedMeetingIdRef.current === id) setToolbarError(message);
  }, []);
  const reloadIfCurrent = useCallback((id: number) => {
    if (selectedMeetingIdRef.current === id) setDetailRefresh(n => n + 1);
  }, []);

  // Bumped by every navigation, so a live draft that answers late doesn't take over.
  const liveDraftRequestRef = useRef(0);
  // The meeting a focus request (library search) opened: it can be outside this view's list.
  const focusOpenedRef = useRef<number | null>(null);
  const selectMeeting = useCallback((id: number | null) => {
    liveDraftRequestRef.current += 1;
    if (id !== null) { listChosen.current = false; setLiveOpen(false); }
    previewOpenRef.current = false;
    setShowImportPreview(false);
    setLiveDraft(null);
    if (selectedMeetingIdRef.current !== id) {
      selectedMeetingIdRef.current = id;
      setToolbarError("");
      setDeleteTarget(null);
      setDeleteError("");
      commandsRef.current?.resetAudio();
      if (id === null) {
        commandsRef.current = null;
        snapshotRef.current = null;
      }
    }
    setSelectedMeetingId(id);
    // A search hit's moment belongs to its meeting: opening another one, or
    // coming back to it later, starts quietly.
    setJump(current => current && current.meetingId !== id ? null : current);
  }, []);

  const loadMeetings = useCallback(async () => {
    if (!visibleRef.current) return;
    const request = ++listRequestRef.current;
    setLoadingList(true);
    try {
      const [list, counts] = await Promise.all([
        invoke<MeetingSummaryRecord[]>("list_meetings", {
          search: searchQueryRef.current.trim() || null,
          category: null,
          platform: selectedPlatformRef.current === "All" ? null : selectedPlatformRef.current,
          limit: historyPagesRef.current * 100,
          offset: 0,
          archived: showArchivedRef.current,
        }),
        invoke<PlatformCount[]>("get_meeting_platform_counts").catch(() => []),
      ]);
      if (request !== listRequestRef.current) return;
      setListError("");
      setMeetings(list);
      setPlatformCounts(counts || []);
      // Not after Back: on a small window the list and a meeting take turns,
      // so a search typed there must not jump into its first result.
      if (list.length > 0) {
        const selected = selectedMeetingIdRef.current;
        const filtered = searchQueryRef.current.trim() || selectedPlatformRef.current !== "All";
        if (!selected || (filtered && !list.some(m => m.id === selected))) {
          if (listChosen.current) { if (selected) selectMeeting(null); }
          else if (window.innerWidth >= 768) selectMeeting(list[0].id);
        }
      } else if (selectedMeetingIdRef.current == null || selectedMeetingIdRef.current !== focusOpenedRef.current) selectMeeting(null);
    } catch (err) {
      log.error("Failed to load meetings list:", err);
      if (request === listRequestRef.current) setListError(String(err));
    } finally {
      if (request === listRequestRef.current) setLoadingList(false);
    }
  }, [selectMeeting]);

  const openMeetingAt = (id: number, ms?: number) => {
    if (ms != null) setJump({ nonce: ++jumpNonce.current, meetingId: id, ms, fromFocus: false });
    selectMeeting(id);
  };
  const openLive = () => { liveDraftRequestRef.current += 1; listChosen.current = true; selectMeeting(null); setLiveOpen(true); };
  const closeLive = () => { listChosen.current = true; setLiveOpen(false); };
  const openImportPreview = () => {
    commandsRef.current?.stopAudio();
    liveDraftRequestRef.current += 1;
    previewOpenRef.current = true;
    setLiveDraft(null);
    setShowImportPreview(true);
  };
  const openLiveDraft = async (jobId: string) => {
    const title = (processing?.job_id === jobId ? processing.title : queuedRecordings.find(job => job.job_id === jobId)?.title) || "Meeting";
    const request = ++liveDraftRequestRef.current;
    try {
      const pieces = await invoke<LivePiece[]>("get_meeting_live_draft", { jobId });
      if (request !== liveDraftRequestRef.current) return;
      commandsRef.current?.stopAudio();
      listChosen.current = true;
      selectMeeting(null);
      setLiveOpen(false);
      setLiveDraft({ jobId, title, pieces });
    } catch (err) {
      log.error("Couldn't read the live transcript:", err);
    }
  };
  // Which waiting or processing meetings have a live transcript to read.
  const draftCandidates = [processing?.job_id, ...queuedRecordings.map(job => job.job_id)].filter((id): id is string => !!id).join(",");
  useEffect(() => {
    let disposed = false;
    const refresh = () => {
      const ids = draftCandidates ? draftCandidates.split(",") : [];
      void Promise.all(ids.map(jobId => invoke<LivePiece[]>("get_meeting_live_draft", { jobId })
        .then(pieces => pieces.length ? jobId : null).catch(() => null)))
        .then(found => { if (!disposed) setLiveDraftJobs(found.filter((id): id is string => !!id)); });
    };
    refresh();
    // The lines are kept as the recording ends, just after its job is queued.
    const off = listen(EVENTS.meetingLiveStatus, refresh);
    return () => { disposed = true; void off.then(fn => fn()); };
  }, [draftCandidates]);
  const openMeetingMenuAt = (meetingId: number, at: { x: number; y: number }) => {
    menuMeetingRef.current = meetingId;
    setMenuTargetId(meetingId);
    setMenuPage("main");
    setMorePoint(at);
    setMoreOpen(true);
  };
  const switchArchiveView = (archived: boolean) => { setShowArchived(archived); selectMeeting(null); };

  useEffect(() => {
    let live = true;
    void loadIgnoredSites().then(sites => { if (live) setIgnoredSites(sites); }).catch(() => {});
    const off = onIgnoredSitesChange(setIgnoredSites);
    return () => { live = false; off(); };
  }, []);
  useEffect(() => {
    void invoke<string | null>("get_meeting_transcription_model").then(id => setDefaultMeetingModel(id ?? null)).catch(() => {});
    return onMeetingModelChange(id => { setDefaultMeetingModel(id); setPickedMeetingModel(null); });
  }, []);
  useEffect(() => {
    if (isVisible) void loadMeetings();
    else {
      ++listRequestRef.current;
      setMeetings([]);
      setLoadingList(false);
    }
  }, [searchQuery, selectedPlatform, showArchived, historyPages, isVisible, loadMeetings]);
  const focusHandled = useRef(onFocusHandled);
  focusHandled.current = onFocusHandled;
  const focusToken = focusRequest?.request ?? null;
  const focusId = focusRequest?.id ?? null;
  const focusMs = focusRequest?.startMs ?? null;
  useEffect(() => {
    if (focusToken == null || focusId == null) return;
    setSearchQuery("");
    setSelectedPlatform("All");
    setJump({ nonce: ++jumpNonce.current, meetingId: focusId, ms: focusMs, fromFocus: true });
    selectMeeting(focusId);
    focusOpenedRef.current = focusId;
    focusHandled.current?.();
  }, [focusToken, focusId, focusMs, selectMeeting]);
  useEffect(() => {
    if (menuMeetingRef.current !== selectedMeetingId) setMoreOpen(false);
  }, [selectedMeetingId, isVisible]);
  useEffect(() => {
    if (isRecordingCall && !wasRecordingCall.current) openLive();
    if (!isRecordingCall) setLiveOpen(false);
    wasRecordingCall.current = isRecordingCall;
  // eslint-disable-next-line react-hooks/exhaustive-deps -- opens the live view once, as a call recording starts
  }, [isRecordingCall]);
  useEffect(() => { if (!isVisible) commandsRef.current?.stopAudio(); }, [isVisible]);
  useEffect(() => {
    if (!processing) return;
    const timer = setInterval(() => setProcessingElapsed(Math.floor((Date.now() - processing.startedAt) / 1000)), 1000);
    return () => clearInterval(timer);
  }, [processing]);

  useEffect(() => {
    let disposed = false;
    let receivedLifecycleEvent = false;
    let receivedQueueEvent = false;
    let pendingStage: string | undefined;
    let pendingPreview: ImportPreviewParagraphs | undefined;
    const unlisteners: Promise<() => void>[] = [
      listen<{ job_id: string; title: string }>(EVENTS.meetingProcessingQueued, ({ payload }) => {
        if (disposed) return;
        receivedQueueEvent = true;
        setQueuedRecordings(current => [...current.filter(job => job.job_id !== payload.job_id), payload]);
      }),
      listen<{ title: string; platform: string; job_id?: string }>(EVENTS.meetingProcessingStarted, event => {
        if (disposed) return;
        receivedLifecycleEvent = true;
        processingJobRef.current = event.payload?.job_id;
        setQueuedRecordings(current => current.filter(job => job.job_id !== event.payload?.job_id));
        setProcessingStopped(false);
        setStoppingProcessing(false);
        processingTitle.current = event.payload?.title || "Meeting";
        // A new import replaces what the last one reported. A recorded meeting's
        // failure stays: the next call often starts at once, with the same title.
        if (event.payload?.platform === "Imported recording") setFailures(current => current.filter(failure => !failure.imported));
        setImportPreview(null);
        previewOpenRef.current = false;
        setShowImportPreview(false);
        setProcessingElapsed(0);
        setProcessing({ title: event.payload?.title || "Meeting", platform: event.payload?.platform || "", startedAt: Date.now(), job_id: event.payload?.job_id });
      }),
      listen<{ stage: string }>(EVENTS.meetingProcessingProgress, event => {
        if (disposed) return;
        pendingStage = event.payload.stage;
        setProcessing(previous => previous ? { ...previous, stage: event.payload.stage } : previous);
      }),
      listen<ImportPreviewParagraphs>(EVENTS.meetingProcessingPreview, event => {
        if (disposed) return;
        pendingPreview = event.payload;
        setImportPreview(event.payload);
      }),
      listen<{ meeting_id: number | null; error: string | null; cancelled?: boolean; job_id?: string; kept_recording_id?: number | null }>(EVENTS.meetingProcessingFinished, event => {
        if (disposed) return;
        setQueuedRecordings(current => current.filter(job => job.job_id !== event.payload?.job_id));
        // The live transcript being read ended without a saved meeting (cancelled,
        // failed): close it, queued job or not. A saved one is opened below.
        const draftEnded = !!event.payload?.job_id && liveDraftRef.current?.jobId === event.payload.job_id;
        const savedDraft = !!event.payload?.meeting_id && (!event.payload?.error || event.payload.error.startsWith("Meeting saved"));
        if (draftEnded && !savedDraft) setLiveDraft(null);
        if (event.payload?.job_id && processingJobRef.current && event.payload.job_id !== processingJobRef.current) {
          if (draftEnded && savedDraft) selectMeeting(event.payload.meeting_id!);
          void loadMeetings();
          return;
        }
        processingJobRef.current = undefined;
        receivedLifecycleEvent = true;
        setProcessing(null);
        setStoppingProcessing(false);
        const stopped = !!event.payload?.cancelled || !!event.payload?.error?.includes("Meeting processing stopped");
        const savedWithGap = !!event.payload?.meeting_id && !!event.payload?.error?.startsWith("Meeting saved");
        setProcessingStopped(stopped);
        setKeptRecordingId(stopped ? event.payload?.kept_recording_id ?? null : null);
        if (!event.payload?.job_id) setFailures(current => current.filter(failure => !failure.imported));
        if (!stopped && (event.payload?.error || !event.payload?.meeting_id)) {
          addFailure(event.payload?.error || "Nothing was saved: no speech was transcribed from the recording.", !event.payload?.job_id);
        }
        void loadMeetings();
        const savedId = event.payload?.meeting_id;
        const kept = !!savedId && (!event.payload?.error || savedWithGap);
        // Reading this meeting's live transcript: the full one replaces it.
        if (kept && event.payload?.job_id && liveDraftRef.current?.jobId === event.payload.job_id) selectMeeting(savedId!);
        if (kept && previewOpenRef.current) selectMeeting(savedId!);
        if (kept && savedId === selectedMeetingIdRef.current) {
          commandsRef.current?.reload();
          setDetailRefresh(n => n + 1);
        }
      }),
    ];
    void Promise.all(unlisteners).then(() => invoke<MeetingImportStatus | null>("get_meeting_import_status")).then(status => {
      if (disposed || receivedLifecycleEvent || !status) return;
      if (!receivedQueueEvent) setQueuedRecordings(status.queued_recordings ?? []);
      processingJobRef.current = status.job_id;
      setImportPreview(pendingPreview ?? status.preview ?? null);
      const stopped = !!status.error?.includes("Meeting processing stopped");
      setProcessingStopped(stopped);
      processingTitle.current = status.title;
      if (!stopped && status.error) addFailure(status.error, !status.job_id);
      if (status.running) setProcessing({ title: status.title, platform: status.platform, startedAt: status.startedAt, stage: pendingStage ?? status.stage, job_id: status.job_id });
    }).catch(() => {});
    return () => {
      disposed = true;
      unlisteners.forEach(u => u.then(fn => fn()));
    };
  }, [loadMeetings, selectMeeting, addFailure]);

  useEffect(() => {
    const off = listen<{ changed_ids: number[]; removed_ids: number[] }>(EVENTS.meetingsSynced, event => {
      void loadMeetings();
      const selected = selectedMeetingIdRef.current;
      const removed = event.payload.removed_ids ?? [];
      // Deleted on another computer: close it here instead of editing a meeting that is gone.
      if (selected != null && removed.includes(selected)) selectMeeting(null);
      else if (selected != null && event.payload.changed_ids.includes(selected)) setDetailRefresh(n => n + 1);
      setDeleteTarget(target => target && removed.includes(target.id) ? null : target);
      setReviewMeetingId(id => id != null && removed.includes(id) ? null : id);
    });
    return () => { void off.then(f => f()); };
  }, [loadMeetings, selectMeeting]);

  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let disposed = false;
    void listen<{ meeting_id: number; imported?: boolean }>(EVENTS.meetingProcessingComplete, event => {
      const id = event.payload?.meeting_id;
      if (!id) return;
      if (!event.payload.imported && visibleRef.current && !recordingRef.current) selectMeeting(id);
      void loadMeetings();
      if (id === selectedMeetingIdRef.current) setDetailRefresh(n => n + 1);
    }).then(u => { if (disposed) u(); else unlisten = u; });
    return () => {
      disposed = true;
      unlisten?.();
      commandsRef.current?.stopAudio();
    };
  }, [loadMeetings, selectMeeting]);

  const availablePlatforms = useMemo(() => {
    const standard = ["Google Meet", "Zoom", "Microsoft Teams", "Slack", "Webex", "Discord", "Direct Audio"];
    if (platformCounts.length === 0) return ["All", ...standard];
    return ["All", ...Array.from(new Set(platformCounts.filter(c => c.count + (c.archived ?? 0) > 0).map(c => c.platform)))];
  }, [platformCounts]);
  // A source with nothing left in it is no longer offered: stop filtering by it.
  useEffect(() => {
    if (!availablePlatforms.includes(selectedPlatform)) setSelectedPlatform("All");
  }, [availablePlatforms, selectedPlatform]);

  const stopProcessing = async () => {
    setStoppingProcessing(true);
    requestImportStop();
    try { if (!await invoke<boolean>("cancel_meeting_processing", { jobId: processing?.job_id ?? null })) setStoppingProcessing(false); }
    catch (error) { setStoppingProcessing(false); addFailure(String(error)); }
  };
  const toggleIgnoredSite = async (site: string) => {
    try { setIgnoredSites(ignoredSites.includes(site) ? await unignoreSite(site) : await ignoreSite(site)); }
    catch (err) {
      log.error("Failed to change the ignored sites:", err);
      setToolbarError(`Couldn't change ${site}: ${err}`);
    }
  };
  const setMeetingArchived = async (meetingId: number, archived: boolean) => {
    try {
      await invoke("set_meeting_archived", { meetingId, archived });
      setToolbarError("");
      if (selectedMeetingIdRef.current === meetingId) selectMeeting(null);
      void loadMeetings();
    } catch (err) {
      log.error("Failed to archive meeting:", err);
      setToolbarError(`Couldn't ${archived ? "archive" : "unarchive"} the meeting: ${err}`);
    }
  };
  const openDeleteDialog = (target: Pick<MeetingSummaryRecord, "id" | "title" | "created_at" | "duration_ms">) => {
    setDeleteError("");
    setDeleteTarget({ id: target.id, title: target.title, created_at: target.created_at, duration_ms: target.duration_ms });
  };
  const handleDeleteMeeting = async () => {
    const meetingId = deleteTarget?.id ?? null;
    if (meetingId === null || deleting) return;
    setDeleting(true);
    try {
      await invoke("delete_meeting", { meetingId });
      setDeleteTarget(null);
      setDeleteError("");
      setToolbarError("");
      if (selectedMeetingIdRef.current === meetingId) selectMeeting(null);
      void loadMeetings();
    } catch (err) {
      log.error("Failed to delete meeting:", err);
      setDeleteError(String(err));
    } finally { setDeleting(false); }
  };
  const moveMeetingToFiles = async (meeting: MeetingDetailRecord) => {
    const source = meeting.recording_sources?.[0];
    if (meeting.recording_sources?.length !== 1 || !source) return;
    const confirmed = await ask(
      `"${meeting.title}" will become a Files transcript for ${source.name}. The meeting, its speaker labels, summary and playback copy are removed. Your original recording is not changed.`,
      { title: "Move to Files?", kind: "warning", okLabel: "Move to Files", cancelLabel: "Cancel" },
    ).catch(() => false);
    if (!confirmed) return;
    try {
      const fileId = await invoke<number>("move_meeting_to_files", { meetingId: meeting.id });
      setToolbarError("");
      if (selectedMeetingIdRef.current === meeting.id) selectMeeting(null);
      void loadMeetings();
      onMovedToFiles?.(fileId);
    } catch (err) {
      reportError(meeting.id, `Couldn't move this meeting to Files: ${err}`);
    }
  };
  const handleExport = async (format: ExportFormat, target: { id: number; title: string }) => {
    const fileName = exportFileName(target.title, format);
    const extension = fileName.slice(fileName.lastIndexOf(".") + 1);
    try {
      const path = await saveDialog({
        defaultPath: fileName,
        filters: [{ name: format === "markdown" ? "Markdown" : format === "json" ? "JSON" : "Text", extensions: [extension] }],
      });
      if (!path) return;
      await invoke("save_meeting_notes", { meetingId: target.id, format, path });
      setToolbarError("");
      commandsRef.current?.flashExported();
    } catch (err) {
      log.error("Failed to export meeting notes:", err);
      setToolbarError(`Couldn't export the notes: ${err}`);
    }
  };
  const handleCopyTranscript = async (meeting: MeetingDetailRecord) => {
    try { await copyToClipboard(transcriptText(meeting, who)); }
    catch (err) { setToolbarError(`Couldn't copy the transcript: ${err}`); return; }
    setToolbarError("");
    commandsRef.current?.flashCopied();
  };
  const copyText = async (text: string, what: string) => {
    try { await copyToClipboard(text); setToolbarError(""); }
    catch (err) { setToolbarError(`Couldn't copy the ${what}: ${err}`); }
  };
  const meetingRecord = async (id: number): Promise<MeetingDetailRecord | null> => {
    const open = snapshotRef.current;
    if (open?.meeting.id === id) return open.meeting;
    try { return await invoke<MeetingDetailRecord>("get_meeting_detail", { meetingId: id }); }
    catch (err) { setToolbarError(`Couldn't read that meeting: ${err}`); return null; }
  };
  const summaryOf = (meeting: MeetingDetailRecord) => {
    const open = snapshotRef.current;
    const items = open?.meeting.id === meeting.id ? open.actionItems : meeting.action_items ?? [];
    return meetingSummaryText(meeting, items, who);
  };
  const focusTitleWhenReady = (id: number, tries = 40) => {
    if (selectedMeetingIdRef.current !== id || tries <= 0 || typeof requestAnimationFrame !== "function") return;
    const input = document.getElementById("meetings-detail-title-input") as HTMLInputElement | null;
    if (input) { input.focus(); input.select(); return; }
    requestAnimationFrame(() => focusTitleWhenReady(id, tries - 1));
  };
  const runMenu = (action: () => void) => () => { setMoreOpen(false); action(); };
  const waitingForOthers = useMeetingWaiting(isRecordingCall) && isRecordingCall;
  // Not "0 meetings": nobody knows how many there are.
  const unreadable = !!listError && meetings.length === 0;
  // The backend counts the library; a search, filter or the archive counts what is listed.
  const narrowed = !!searchQuery.trim() || selectedPlatform !== "All";
  const canLoadMore = meetings.length >= historyPages * 100;
  const total = (key: "count" | "archived" | "total_ms") => platformCounts.reduce((sum, platform) => sum + (platform[key] ?? 0), 0);
  const wholeLibrary = !narrowed && !showArchived && platformCounts.length > 0;
  const listedCount = wholeLibrary ? total("count") : meetings.length;
  const listedMs = wholeLibrary && platformCounts.every(platform => platform.total_ms != null)
    ? total("total_ms") : meetings.reduce((sum, m) => sum + m.duration_ms, 0);
  const noun = narrowed ? (listedCount === 1 ? "match" : "matches") : listedCount === 1 ? "meeting" : "meetings";
  const countLabel = `${listedCount}${!wholeLibrary && canLoadMore ? "+" : ""} ${showArchived && !narrowed ? "archived " : ""}${noun}`;
  const lastFailure = processing ? undefined : failures[failures.length - 1]?.message;
  const libraryProcessing: LibraryProcessing = {
    queued: queuedRecordings,
    job: processing ? { title: processing.title, stage: processing.stage, job_id: processing.job_id } : null,
    liveDraftJobs,
    elapsed: processingElapsed,
    preview: importPreview,
    stopping: stoppingProcessing,
    stopped: processingStopped,
    keptRecordingId,
    failures,
  };

  const revealFileSource = (path: string | null | undefined) => {
    if (path) void invoke("reveal_file_source", { path }).catch(err => setToolbarError(`Couldn't show the recording: ${err}`));
  };

  const addMeetingBlocked = isVaultOpen || reviewMeetingId !== null;
  const detailShown = !liveDraft && !(showImportPreview && importPreview) && selectedMeetingId != null;
  return (
    <div ref={meetingDropTargetRef} className="meetings-panel meetings-panel--workspace" data-testid="meetings-panel">
      {inPerson}
      <div className="meeting-workspace-header">
        <div className="meeting-workspace-title">
          <h1>Meetings</h1>
          <p>{unreadable ? "Your meetings can't be read right now" : `${countLabel} · ${formatTotalDuration(listedMs)}`}</p>
        </div>
        <div className="meeting-workspace-actions">
          {isRecording && onBookmarkRecording && (
            <button id="meeting-bookmark-live" data-testid="meeting-bookmark-live" type="button" className="meeting-vault-btn meeting-bookmark-live"
              onClick={onBookmarkRecording} title="Bookmark this moment (Ctrl+Shift+B)" aria-keyshortcuts="Control+Shift+B">
              <IconBookmark size={13} /><span className="vault-btn-text">Bookmark moment</span><kbd aria-hidden="true">Ctrl ⇧ B</kbd>
            </button>
          )}
          {onRecordInPerson && !inPerson && !isRecording && (
            <button id="meetings-record-in-person-btn" data-testid="meetings-record-in-person-btn" type="button" className="meeting-vault-btn meeting-record-in-person-btn"
              onClick={onRecordInPerson} title="Record a meeting in the room on this computer's microphone">
              <IconRecord size={12} /><span className="vault-btn-text">Record in person</span>
            </button>
          )}
          <button id="meetings-my-tasks-btn" data-testid="meetings-my-tasks-btn" type="button" className="meeting-vault-btn" aria-pressed={myTasksOpen}
            onClick={() => { setMyTasksOpen(open => !open); listChosen.current = true; selectMeeting(null); }} title="Action items assigned to you, across all meetings">
            <IconCheck size={12} /><span className="vault-btn-text">My tasks</span>
          </button>
          <button id="meetings-vault-btn" data-testid="meetings-vault-btn" type="button" className="meeting-vault-btn" onClick={() => setIsVaultOpen(true)} title="Manage identified speakers & voiceprints">
            <IconUsers size={13} /><span className="vault-btn-text">Speaker Vault</span>
          </button>
          <MeetingRecordingImport compact isVisible={isVisible} modelId={meetingModelId} useGpu={useGpu} dropTargetRef={meetingDropTargetRef}
            blocked={speechModelMissing || isRecording || !!processing || importBlocked || isVaultOpen || reviewMeetingId !== null}
            blockedReason={speechModelMissing ? "Download a speech model in Settings → Models to import meetings"
              : isRecording ? "Finish the current recording to import"
              : processing ? "Wait for this meeting to finish processing"
              : importBlocked ? "Wait for the current transcription or model load to finish"
              : undefined}
            hasDiarizationModel={hasDiarizationModel} onProcessingChange={onImportProcessingChange}
            onComplete={id => { setSelectedPlatform("All"); setSearchQuery(""); selectMeeting(id); void loadMeetings(); }}
            request={importRequest} hideTrigger openRef={openRecordingImport} onTriggerChange={setImportTrigger} />
          <MeetingTranscriptImport blocked={addMeetingBlocked} hideTrigger openRef={openTranscriptImport}
            onComplete={id => { setSelectedPlatform("All"); setSearchQuery(""); selectMeeting(id); void loadMeetings(); }} />
          <button ref={addMeetingAnchor} id="meetings-add-meeting-btn" data-testid="meetings-add-meeting-btn" type="button" className="meeting-vault-btn meeting-add-btn"
            aria-haspopup="menu" aria-expanded={addMeetingOpen} onClick={() => setAddMeetingOpen(open => !open)}
            title="Import a recording or add a transcript made elsewhere">
            <IconPlus size={12} /><span className="vault-btn-text">{importTrigger.label === "Importing…" ? "Importing…" : "Add meeting"}</span>
            <IconChevronDown size={11} className="meeting-add-chevron" aria-hidden="true" />
          </button>
          <Menu anchorRef={addMeetingAnchor} open={addMeetingOpen} onClose={closeAddMeeting} label="Add meeting" id="meetings-add-meeting-menu" testId="meetings-add-meeting-menu">
            <button type="button" role="menuitem" id="meetings-add-recording" data-testid="meetings-add-recording" disabled={importTrigger.disabled} title={importTrigger.title}
              onClick={() => { setAddMeetingOpen(false); openRecordingImport.current?.(); }}>
              <IconFileText size={13} className="app-menu-icon" aria-hidden="true" /><span>{importTrigger.label}</span>
            </button>
            <button type="button" role="menuitem" id="meetings-add-transcript" data-testid="meetings-add-transcript" disabled={addMeetingBlocked}
              title="Add a meeting from an Otter.ai, Zoom, Teams or Meet transcript, or pasted text"
              onClick={() => { setAddMeetingOpen(false); openTranscriptImport.current?.(); }}>
              <IconEdit size={13} className="app-menu-icon" aria-hidden="true" /><span>Add transcript…</span>
            </button>
          </Menu>
        </div>
      </div>

      {speechModelMissing && (
        <div id="meetings-no-model" data-testid="meetings-no-model" className="meeting-processing-card meeting-no-model-card" role="status">
          <div className="meeting-processing-body">
            <span className="meeting-processing-label">No speech model downloaded</span>
            <span className="meeting-processing-detail">Meetings need one to transcribe imports and recordings. Cohere Transcribe 2 Nano suits most computers. This goes away once one is installed.</span>
          </div>
          {onOpenModelSettings && <button id="meetings-no-model-open" data-testid="meetings-no-model-open" className="detail-tool-btn" type="button" onClick={onOpenModelSettings}>Get a model</button>}
        </div>
      )}

      {(activeMeeting || isRecordingCall) && (
        <div className={`meeting-live-banner ${isRecordingCall ? "recording" : ""} ${selectedMeetingId ? "meeting-live-banner--has-selection" : ""}`}>
          <div className="meeting-live-left">
            <div className="meeting-live-pulse-dot" />
            <div className="meeting-live-meta">
              <div className="meeting-live-title-row">
                <span className="meeting-live-title">{activeMeeting?.title.trim() || (activeMeeting ? `${activeMeeting.platform} Call` : "Call recording")}</span>
                <span className="meeting-card-platform-badge">{activeMeeting?.platform.toUpperCase() || "CALL"}</span>
              </div>
              <span className="meeting-live-sub">
                {isRecordingCall && <span aria-label="Recording duration" style={{ fontVariantNumeric: "tabular-nums" }}>{recordingClock} · </span>}
                {isRecordingCall ? (callEnded ? "Call no longer detected · recording continues" : waitingForOthers ? WAITING_TEXT : "Dual-channel recording in progress...") : "Live meeting detected"}
                {" • "}
                {activeMeeting?.app_name || "System audio"}
              </span>
            </div>
          </div>
          {isRecordingCall && <MeetingLiveMeters />}
          <div>
            {isRecordingCall ? (
              <button id="meetings-stop-recording-btn" data-testid="meetings-stop-recording-btn" type="button" className="meeting-live-btn meeting-live-btn--stop" onClick={onStopRecording}>
                <IconStop size={14} /><span>Stop & Transcribe Call</span>
              </button>
            ) : (
              <button id="meetings-record-call-btn" data-testid="meetings-record-call-btn" type="button" className="meeting-live-btn meeting-live-btn--record" onClick={onStartDualRecording}>
                <IconRecord size={14} /><span>Record Call (Mic + Audio)</span>
              </button>
            )}
          </div>
        </div>
      )}
      {isRecordingCall && <LiveMeetingTranscript variant="bar"
        className={liveInPane ? (liveOpen ? "live-transcript--hidden" : "live-transcript--redundant") : ""}
        onOpen={liveInPane && liveOpen ? undefined : openLive} />}

      <div className={`meeting-catalog-layout ${selectedMeetingId || showImportPreview || liveDraft || (liveInPane && liveOpen) ? "has-selected-meeting" : ""}`}>
        <MeetingLibrary meetings={meetings} loading={loadingList} loadError={listError} onRetry={() => void loadMeetings()} selectedId={selectedMeetingId} searchQuery={searchQuery} onSearch={setSearchQuery}
          platform={selectedPlatform} onPlatform={setSelectedPlatform} platforms={availablePlatforms} showArchived={showArchived} onArchiveView={switchArchiveView}
          onOpen={selectMeeting} onOpenAt={openMeetingAt} onOpenMenu={openMeetingMenuAt} onLoadMore={() => setHistoryPages(pages => pages + 1)}
          canLoadMore={canLoadMore} historyCount={total("count") + total("archived")} countLabel={countLabel}
          recording={isRecordingCall} recordingClock={recordingClock} activeMeeting={activeMeeting} liveSelected={!selectedMeetingId && !showImportPreview} onOpenLive={openLive}
          processing={libraryProcessing} onOpenImported={id => { setSelectedPlatform("All"); setSearchQuery(""); selectMeeting(id); }}
          onReadPreview={openImportPreview} onReadLiveDraft={jobId => void openLiveDraft(jobId)} onStopProcessing={() => void stopProcessing()} onDismissStopped={() => setProcessingStopped(false)} onDismissError={id => setFailures(current => current.filter(failure => id == null ? !failure.imported : failure.id !== id))}
          tasksOpen={myTasksOpen} onOpenTask={openMeetingAt} onCloseTasks={() => setMyTasksOpen(false)} useGpu={useGpu} speechModelMissing={speechModelMissing}
          onRenamed={id => { reloadIfCurrent(id); void loadMeetings(); }} onTaskChanged={reloadIfCurrent}
          actionError={detailShown ? "" : toolbarError} onDismissActionError={() => setToolbarError("")} />
        {liveDraft ? (
          <div className="meeting-detail-card">
            <div className="detail-top-row">
              <button id="meetings-live-draft-back-btn" data-testid="meetings-live-draft-back-btn" type="button" className="detail-back-btn" onClick={() => { listChosen.current = true; setLiveDraft(null); }} title="Back to all meetings">
                <IconChevronDown style={{ transform: "rotate(90deg)" }} size={13} /><span>Meetings</span>
              </button>
            </div>
            <LiveDraftTranscript title={liveDraft.title} pieces={liveDraft.pieces} />
          </div>
        ) : showImportPreview && importPreview ? (
          <div className="meeting-detail-card">
            <div className="detail-header meeting-draft-header">
              <button id="meetings-draft-back-btn" data-testid="meetings-draft-back-btn" className="detail-tool-btn" type="button" onClick={() => { previewOpenRef.current = false; setShowImportPreview(false); }}>Back to meetings</button>
              <h3>{importPreview.title}</h3>
              <div className="meeting-transcription-model">Transcribed with <strong>{MODELS.find(model => model.id === importPreview.model_id)?.name || importPreview.model_id || "Selected speech model"}</strong></div>
              <p id="meetings-draft-status" data-testid="meetings-draft-status" role="status">{processingStopped ? "Partial draft · stopped · not saved" : lastFailure?.startsWith("Meeting saved") ? "Saved · some recorded audio is missing" : lastFailure ? "Partial draft · processing failed · not saved" : "Draft transcript · speaker labels pending"}</p>
              <p>{Math.round(importPreview.completed_ms / 1000)} / {Math.round(importPreview.total_ms / 1000)} seconds transcribed</p>
            </div>
            <div className="meeting-detail-scroll" data-testid="meeting-import-preview">
              {importPreview.paragraphs.map((paragraph, index) => <div className="meeting-draft-passage" key={`${paragraph.start_ms}-${index}`}>
                <span>{Math.floor(paragraph.start_ms / 60000)}:{String(Math.floor(paragraph.start_ms / 1000) % 60).padStart(2, "0")}</span>
                <p>{paragraph.text}</p>
              </div>)}
            </div>
          </div>
        ) : selectedMeetingId != null ? (
          <MeetingDetail key={selectedMeetingId} meetingId={selectedMeetingId} isVisible={isVisible} refreshKey={detailRefresh} useGpu={useGpu}
            isRecording={isRecording} importBlocked={importBlocked} speechModels={speechModels} meetingModelId={meetingModelId} recommendedModelId={recommendedModelId}
            onChooseModel={setPickedMeetingModel} toolbarError={toolbarError} onToolbarError={reportError} onMeetingsChanged={() => void loadMeetings()} onReloadIfCurrent={reloadIfCurrent}
            onBack={() => { listChosen.current = true; selectMeeting(null); }} onDelete={openDeleteDialog}
            onImportProcessingChange={onImportProcessingChange} onOpenModelSettings={onOpenModelSettings} onOpenActionModelSettings={onOpenActionModelSettings}
            jump={jump} onJumpHandled={nonce => setJump(current => current?.nonce === nonce ? null : current)} moreAnchorRef={moreAnchorRef} detailMenuOpen={moreOpen && menuTargetId === null}
            onOpenDetailMenu={() => { setMorePoint(null); setMenuTargetId(null); setMenuPage("main"); menuMeetingRef.current = selectedMeetingId; setMoreOpen(open => !open); }}
            onCopyTranscript={meeting => void handleCopyTranscript(meeting)} onExport={(format, target) => void handleExport(format, target)}
            onCopyText={(text, what) => void copyText(text, what)} snapshotRef={snapshotRef} commandsRef={commandsRef} />
        ) : liveInPane ? (
          <div className="meeting-detail-card">
            <div className="detail-top-row">
              <button id="meetings-live-back-btn" data-testid="meetings-live-back-btn" type="button" className="detail-back-btn" onClick={closeLive} title="Back to all meetings">
                <IconChevronDown style={{ transform: "rotate(90deg)" }} size={13} /><span>Meetings</span>
              </button>
            </div>
            <LiveMeetingTranscript variant="pane" />
          </div>
        ) : (
          <div className="meeting-detail-card">
            <div className="meeting-detail-empty">
              <IconVideo size={36} style={{ opacity: 0.2 }} />
              <h4>Select a meeting to view transcript</h4>
              <p style={{ fontSize: "12px", maxWidth: "260px" }}>Review the full speaker-diarized transcript, listen to call audio, and compare speaker previews.</p>
            </div>
          </div>
        )}
      </div>
      <MeetingActionsMenu
        moreOpen={moreOpen} morePoint={morePoint} moreAnchorRef={moreAnchorRef} menuTargetId={menuTargetId}
        menuPage={menuPage} onMenuPage={setMenuPage} onClose={() => setMoreOpen(false)}
        meetings={meetings} selectedMeetingId={selectedMeetingId} showArchived={showArchived} ignoredSites={ignoredSites}
        snapshot={snapshotRef.current} commandsRef={commandsRef} runMenu={runMenu}
        onSelectMeeting={selectMeeting} onFocusTitle={focusTitleWhenReady} onLoadMeeting={meetingRecord}
        onCopyTranscript={handleCopyTranscript} onCopySummary={meeting => copyText(summaryOf(meeting), "summary")}
        onCopyLink={url => copyText(url, "meeting link")} onExport={handleExport} onReveal={revealFileSource}
        onSetArchived={setMeetingArchived} onToggleIgnoredSite={toggleIgnoredSite} onDelete={openDeleteDialog}
        onEditDetails={setReviewMeetingId} onMoveToFiles={moveMeetingToFiles} />
      <Presence show={!!deleteTarget}>{deleteTarget && (
        <DeleteMeetingDialog title={deleteTarget.title} createdAt={deleteTarget.created_at} durationMs={deleteTarget.duration_ms}
          busy={deleting} error={deleteError} onConfirm={() => void handleDeleteMeeting()} onCancel={() => { setDeleteTarget(null); setDeleteError(""); }} />
      )}</Presence>
      <SpeakerVaultModal isOpen={isVaultOpen} onClose={() => setIsVaultOpen(false)} onOpenModelSettings={onOpenModelSettings}
        onSpeakerUpdated={() => { if (selectedMeetingIdRef.current != null) setDetailRefresh(n => n + 1); }} />
      <Presence show={reviewMeetingId != null}><MeetingReviewModal meetingId={reviewMeetingId} onClose={() => setReviewMeetingId(null)}
        onViewInCatalog={id => {
          setReviewMeetingId(null);
          const already = selectedMeetingIdRef.current === id;
          selectMeeting(id);
          if (already) setDetailRefresh(n => n + 1);
          void loadMeetings();
        }} /></Presence>
    </div>
  );
}
