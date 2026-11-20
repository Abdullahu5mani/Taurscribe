import { MeetingActionDrafts, mergeActionDrafts, unnamedSpeakers } from "./MeetingActionDrafts";
import { useMeetingTitleSuggestion, useNuExtractSuggestion, type Suggestion, type TitleSuggestion } from "../hooks/useMeetingTitleSuggestion";
import { EXIT_MS, usePresence } from "../hooks/usePresence";
import { MeetingBookmarks } from "./MeetingBookmarks";
import { Menu } from "./Menu";
import type { MeetingFocus } from "./LibrarySearch";
import { useMeetingAudio } from "../hooks/useMeetingAudio";
import { serialTasks } from "../utils/serialTasks";
import { useState, useEffect, useRef, useMemo, useCallback } from "react";
import { DeleteMeetingDialog } from "./DeleteMeetingDialog";
import { MeetingMenu, type ExportFormat, type MeetingMenuPage } from "./MeetingMenu";
import { ask, save as saveDialog } from "@tauri-apps/plugin-dialog";
import { SpeakerSuggestions } from "./SpeakerSuggestions";
import { invoke } from "@tauri-apps/api/core";
import { convertFileSrc } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import {
  IconVideo,
  IconRecord,
  IconSearch,
  IconX,
  IconUsers,
  IconPlay,
  IconStop,
  IconDownloadFile,
  IconCopy,
  IconEdit,
  IconCheck,
  IconChevronRight,
  IconChevronDown,
  IconExternalLink,
  IconBookmark,
  IconFilter,
  IconUser,
} from "./Icons";
import type { MeetingInfo } from "./MeetingHeaderPill";
import {
  MeetingSummaryRecord,
  MeetingDetailRecord,
  ActionItem,
  PlatformCount,
} from "../types/meetings";
import { MEETING_KEYS, MODELS } from "./settings/types";
import { engineShortName } from "../utils/modelDisplay";
import { MeetingTags } from "./MeetingTags";
import { MeetingHistoryControls } from "./MeetingHistoryControls";
import { SpeakerPreviewModal } from "./SpeakerPreviewModal";
import { SpeakerVaultModal } from "./SpeakerVaultModal";
import { SpeakerNamingDialog } from "./SpeakerNamingDialog";
import { MeetingReviewModal } from "./MeetingReviewModal";
import { ImportBatchList } from "./ImportBatchList";
import { BulkNameSuggestions } from "./BulkNameSuggestions";
import { MyTasks } from "./MyTasks";
import { looksLikeFileName } from "../utils/meetingNames";
import { createMeetingShortcutReader } from "../utils/meetingShortcuts";
import { clearImportBatch, dismissImportBatch, importBatchCounts, importFailureReasons, requestImportStop, retryFailedImports, useImportBatch } from "../utils/importBatch";
import { MeetingRecordingImport, type MeetingImportRequest } from "./MeetingRecordingImport";
import { conversationBlocks, spokenAt, speakerCountHint, wordsForTurn, wordAt } from "../utils/meetingTimeline";
import { MeetingVideo } from "./MeetingVideo";
import { DeviceChip } from "./DeviceChip";
import { LiveMeetingTranscript } from "./LiveMeetingTranscript";
import { useMeetingWaiting, WAITING_TEXT } from "../hooks/useMeetingWaiting";
import { shownName, useMyName } from "../utils/myName";
import { clipFileName, clipPathHeader, renderClipVideo } from "../utils/clipVideo";
import { MeetingAudioDock } from "./MeetingAudioDock";
import { MeetingToolsTab, type RerunCommand } from "./MeetingToolsTab";
import type { TrimReport } from "./MeetingTrimCard";
import { TranscriptPassage, type AssignForm, type PassageActions } from "./TranscriptPassage";
import { formatDurationMs, formatSeconds } from "../utils/formatTime";
import { AlignMeetingTiming } from "./AlignMeetingTiming";
import { onMeetingModelChange, meetingModelFor, recommendedMeetingModel, type SpeechModelChoice } from "../utils/meetingModel";
import "./MeetingsPanel.css";
import "./MeetingWorkspace.css";

const NO_WORDS: never[] = [];
import "./MeetingStudio.css";
import { settingsStore } from "../settings";
import { MeetingLiveMeters, SPEAKER_TONE_COUNT, dayBucket, exportFileName, getPlatformMeta, highlightMatches, namingCandidates, speakerInitials, type MeetingImportStatus } from "./MeetingsPanelParts";
import { EVENTS } from "../events";
import { log } from "../utils/log";
import { copyText as copyToClipboard } from "../utils/clipboard";
import { Presence } from "./Presence";
import { useSyncArrivals } from "../hooks/useSyncArrivals";
import { originOf as deviceOrigin, useSyncDevices } from "../utils/syncDevices";
import { deviceColorVar } from "../utils/deviceColors";
import { useSlidingIndicator } from "../hooks/useSlidingIndicator";

export { dayBucket, exportFileName, speakerInitials };

interface MeetingsPanelProps {
  focusRequest?: MeetingFocus | null;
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
  inPerson?: React.ReactNode;
  isVisible?: boolean;
  importBlocked?: boolean;
  /** Recordings to open in the import dialog (Files → "Process as meeting…"). */
  importRequest?: MeetingImportRequest | null;
  hasDiarizationModel?: boolean;
  onImportProcessingChange?: (busy: boolean) => void;
  /** A meeting was moved to Files ("Move to Files…"); shows that entry. */
  onMovedToFiles?: (fileId: number) => void;
}



const HIDE_BACKGROUND_KEY = "meeting_hide_background";

export function MeetingsPanel({
  focusRequest, onBookmarkRecording,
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
  // Meetings Catalog
  const [meetings, setMeetings] = useState<MeetingSummaryRecord[]>([]);
  // Meetings a sync just brought in slide in with their computer's color.
  const arrivals = useSyncArrivals(meetings, m => m.id, m => m.origin_device, "meetings");
  const syncDeviceState = useSyncDevices();
  const meetingDropTargetRef = useRef<HTMLDivElement>(null);
  const [selectedMeetingId, setSelectedMeetingId] = useState<number | null>(null);
  const [selectedMeeting, setSelectedMeeting] = useState<MeetingDetailRecord | null>(null);
  const selectedMeetingRef = useRef(selectedMeeting);
  selectedMeetingRef.current = selectedMeeting;
  const [loadingList, setLoadingList] = useState(false);
  const [loadingDetail, setLoadingDetail] = useState(false);
  const [searchQuery, setSearchQuery] = useState("");
  const [selectedPlatform, setSelectedPlatform] = useState<string>("All");
  const searchQueryRef = useRef(searchQuery);
  const selectedPlatformRef = useRef(selectedPlatform);
  searchQueryRef.current = searchQuery;
  selectedPlatformRef.current = selectedPlatform;
  const selectedMeetingIdRef = useRef<number | null>(null);
  const listRequestRef = useRef(0);
  const detailRequestRef = useRef(0);
  const [platformCounts, setPlatformCounts] = useState<PlatformCount[]>([]);
  const [groupByPlatform, setGroupByPlatform] = useState<boolean>(false);
  const [collapsedPlatforms, setCollapsedPlatforms] = useState<Record<string, boolean>>({});

  // Audio Playback State (Full Recording Scrubber)
  const {
    isPlayingAudio, audioFailed, setAudioFailed, audioCurrentTime, setAudioCurrentTime, audioDuration, setAudioDuration,
    playbackSpeed, playbackVolume, stopFullAudio, seekFullAudio, toggleFullAudio, cycleSpeed, changeVolume,
    playingSnippetSpeakerId, stopSnippetAudio, playSnippet, resetFullAudio,
  } = useMeetingAudio(selectedMeeting);
  const [videoSeekVersion, setVideoSeekVersion] = useState(0);
  const selectedAudioPathRef = useRef<string | null>(null);

  const timelineRefs = useRef<Map<number, HTMLDivElement>>(new Map());
  const silenceRefs = useRef<Map<number, HTMLDivElement>>(new Map());
  const scrolledSilence = useRef(-1);
  const manualScrollUntil = useRef(0);
  const scrolledBlock = useRef(-1);
  const [speakerHint, setSpeakerHint] = useState("");
  const [assignBlock, setAssignBlock] = useState<number | null>(null);
  const [assignPerson, setAssignPerson] = useState("");
  const [assignName, setAssignName] = useState("");
  const [assignAll, setAssignAll] = useState(false);
  const transcriptScroll = useRef<HTMLDivElement>(null);
  const scrollToPassage = (index: number) => {
    const pane = transcriptScroll.current, node = timelineRefs.current.get(index);
    if (pane && node) {
      const p = pane.getBoundingClientRect();
      const videoBottom = pane.querySelector(".meeting-video")?.getBoundingClientRect().bottom ?? p.top;
      const top = Math.min(p.top + pane.clientHeight - 40, Math.max(p.top, videoBottom + 8));
      const target = top + Math.max(40, p.top + pane.clientHeight - top) * .2;
      pane.scrollTo({ top: pane.scrollTop + node.getBoundingClientRect().top - target, behavior: "smooth" });
    }
  };
  const [detailView, setDetailView] = useState<"summary" | "transcript" | "speakers" | "tools">("summary");
  // One underline that slides to the chosen tab instead of jumping.
  const detailTabsRef = useRef<HTMLDivElement | null>(null);
  const tabIndicator = useSlidingIndicator(detailTabsRef, '[role="tab"][aria-selected="true"]', `${detailView}-${selectedMeetingId}-${selectedMeeting ? "shown" : "loading"}`);
  /** Switch tabs from the pinned tab bar: if the reader had scrolled down, start
   *  the new tab at its top instead of somewhere in the middle. */
  const showDetailView = (view: "summary" | "transcript" | "speakers") => {
    setDetailView(view);
    const tabs = typeof document !== "undefined" ? document.getElementById?.("meetings-detail-tablist") : null;
    const scroller = tabs?.parentElement;
    if (!tabs || !scroller) return;
    // Where the bar sits unpinned: just below whatever comes before it.
    const before = tabs.previousElementSibling;
    const natural = before ? before.getBoundingClientRect().bottom - scroller.getBoundingClientRect().top + scroller.scrollTop : 0;
    if (scroller.scrollTop > natural) scroller.scrollTop = natural;
  };
  // Action items as shown (ticked here, saved through the review command).
  const [actionItems, setActionItems] = useState<ActionItem[]>([]);
  const [actionError, setActionError] = useState("");
  const actionSaving = useRef(false);
  const [moreOpen, setMoreOpen] = useState(false);
  const moreAnchorRef = useRef<HTMLButtonElement>(null);
  // Set when the menu was opened by right-clicking a meeting in the list.
  const [morePoint, setMorePoint] = useState<{ x: number; y: number } | null>(null);
  const menuMeetingRef = useRef<number | null>(null);
  /** The meeting a right-click menu is for; null for the ⋯ button (the open meeting). */
  const [menuTargetId, setMenuTargetId] = useState<number | null>(null);
  const [menuPage, setMenuPage] = useState<MeetingMenuPage>("main");
  /** The passage right-clicked in the transcript, where, and any text selected then. */
  const [passageMenu, setPassageMenu] = useState<{ index: number; x: number; y: number; wordMs: number | null; selected: string; clipOnly?: boolean } | null>(null);
  const [filtersOpen, setFiltersOpen] = useState(false);
  const filtersPresence = usePresence(filtersOpen, EXIT_MS);
  const [bookmarkMarks, setBookmarkMarks] = useState<number[]>([]);
  useEffect(() => { setActionItems(selectedMeeting?.action_items ?? []); setActionError(""); }, [selectedMeeting?.id, selectedMeeting?.action_items]);
  /** Ticks an action item and saves it; the tick is undone if the save fails. */
  const toggleActionItem = async (index: number) => {
    if (!selectedMeeting || actionSaving.current) return;
    const meeting = selectedMeeting;
    const previous = actionItems;
    const next = previous.map((item, i) => i === index ? { ...item, status: item.status === "done" ? "todo" : "done" } : item);
    actionSaving.current = true;
    setActionItems(next); setActionError("");
    try {
      await invoke("save_meeting_action_items", { meetingId: meeting.id, expectedActionItems: previous, actionItems: next });
      if (selectedMeetingIdRef.current === meeting.id) setSelectedMeeting(current => current?.id === meeting.id ? {...current, action_items:next} : current);
    } catch (error) {
      if (selectedMeetingIdRef.current === meeting.id) { setActionItems(previous); setActionError(`Could not save: ${String(error)}`); }
    } finally {
      actionSaving.current = false;
    }
  };
  const [speakerBusy, setSpeakerBusy] = useState(false);
  const [confirmRerun, setConfirmRerun] = useState<RerunCommand | null>(null);
  const speakerMutation = useRef(false);
  const [excerptMode,setExcerptMode]=useState(false);
  const [excerptRange,setExcerptRange]=useState<[number,number]|null>(null);
  const [exportingExcerpt,setExportingExcerpt]=useState(false);
  const excerptBusy=useRef(false);
  /** A passage clip being saved, then the last one saved (for "Show in folder"). */
  const [clipJob,setClipJob]=useState<{kind:"audio"|"video";progress:number;name:string}|null>(null);
  const [clipSaved,setClipSaved]=useState<{path:string;name:string}|null>(null);
  const clipAbort=useRef<AbortController|null>(null);
  const focusHandled=useRef<number|null>(null);
  const blocks = useMemo(() => conversationBlocks(selectedMeeting?.turns ?? []), [selectedMeeting?.turns]);
  const myName = useMyName();
  const who = (speaker: string) => shownName(speaker, myName);
  const blocksRef = useRef(blocks);
  blocksRef.current = blocks;
  const meetingSpeakers = useMemo(() => Array.from(new Map((selectedMeeting?.turns ?? []).map(turn => [turn.speaker_id, turn])).values()), [selectedMeeting?.turns]);
  const [transcriptQuery, setTranscriptQuery] = useState("");
  // Colour and talk time per speaker, in order of first appearance.
  const speakerStats = useMemo(() => {
    const stats = new Map<string, { tone: number; talkMs: number; share: number }>();
    let next = 0, total = 0;
    for (const turn of selectedMeeting?.turns ?? []) {
      let entry = stats.get(turn.speaker_id);
      if (!entry) {
        // Tone 0 is the local mic's; everyone else cycles through 1..5.
        entry = { tone: turn.channel === 0 ? 0 : 1 + (next++ % (SPEAKER_TONE_COUNT - 1)), talkMs: 0, share: 0 };
        stats.set(turn.speaker_id, entry);
      }
      const ms = Math.max(0, turn.end_ms - turn.start_ms);
      entry.talkMs += ms;
      total += ms;
    }
    for (const entry of stats.values()) entry.share = total > 0 ? entry.talkMs / total : 0;
    return stats;
  }, [selectedMeeting?.turns]);
  const toneOf = (speakerId: string) => speakerStats.get(speakerId)?.tone ?? 0;
  // Lines filed under Background (a shared office, someone not in the
  // meeting) can be left out of the transcript; the choice is remembered.
  // The default meeting model is set in Settings → Meetings; picking another
  // here applies until that default changes.
  const [defaultMeetingModel, setDefaultMeetingModel] = useState<string | null>(null);
  const [pickedMeetingModel, setPickedMeetingModel] = useState<string | null>(null);
  useEffect(() => {
    invoke<string | null>("get_meeting_transcription_model").then(id => setDefaultMeetingModel(id ?? null)).catch(() => {});
    return onMeetingModelChange(id => { setDefaultMeetingModel(id); setPickedMeetingModel(null); });
  }, []);
  const meetingModelId = meetingModelFor(speechModels, pickedMeetingModel ?? defaultMeetingModel, modelId);
  const recommendedModelId = recommendedMeetingModel(speechModels, modelId);
  const chooseMeetingModel = (id: string) => setPickedMeetingModel(id);
  const [hideBackground, setHideBackground] = useState(() => { try { return localStorage.getItem(HIDE_BACKGROUND_KEY) !== "0"; } catch { return true; } });
  const toggleHideBackground = () => setHideBackground(hide => {
    try { localStorage.setItem(HIDE_BACKGROUND_KEY, hide ? "0" : "1"); } catch { /* preference only */ }
    return !hide;
  });
  const backgroundBlockCount = useMemo(() => blocks.filter(block => block.speaker_id === "background").length, [blocks]);
  const visibleBlocks = useMemo(() => {
    const q = transcriptQuery.trim().toLowerCase();
    const all = blocks.map((block, index) => ({ block, index })).filter(({ block }) => !hideBackground || block.speaker_id !== "background");
    return q ? all.filter(({ block }) => block.text.toLowerCase().includes(q) || block.speaker_name.toLowerCase().includes(q)) : all;
  }, [blocks, transcriptQuery, hideBackground]);
  useEffect(() => { setTranscriptQuery(""); }, [selectedMeetingId]);
  const activeBlock = blocks.findIndex(t => spokenAt(t.intervals, audioCurrentTime));
  const activeSilenceBefore = !transcriptQuery.trim() ? blocks.findIndex((block, index) => index > 0
    && block.start_ms - blocks[index - 1].end_ms >= 1400
    && audioCurrentTime * 1000 >= blocks[index - 1].end_ms
    && audioCurrentTime * 1000 < block.start_ms) : -1;
  const turnsOfMeeting = selectedMeeting?.turns;
  // Reuse valid saved Align spans; otherwise show proportional estimates.
  const blockWords = useMemo(
    () => detailView === "transcript" ? blocks.map(b => b.sourceIndices.flatMap(i => {
      const turn = turnsOfMeeting?.[i];
      const turnId = selectedMeeting?.turn_ids?.[i];
      const measured = selectedMeeting?.word_timings?.find(t => t.turn_id === turnId)?.words;
      return turn ? wordsForTurn(turn, measured) : [];
    })) : [],
    [blocks, turnsOfMeeting, selectedMeeting?.word_timings, selectedMeeting?.turn_ids, detailView],
  );
  const blockLabels = useMemo(() => blockWords.map(words => {
    const text = words.map(w => w.text).join(" ");
    let at = 0;
    return words.map(word => {
      const label = highlightMatches(text, transcriptQuery, at, at + word.text.length);
      at += word.text.length + 1;
      return label;
    });
  }), [blockWords, transcriptQuery]);
  const activeWord = (() => {
    if (activeBlock < 0) return -1;
    const words = blockWords[activeBlock] ?? [];
    const ms = audioCurrentTime * 1000;
    return wordAt(words, ms);
  })();
  useEffect(() => {
    if (isPlayingAudio && activeBlock >= 0 && scrolledBlock.current !== activeBlock && Date.now() >= manualScrollUntil.current) {
      scrolledBlock.current = activeBlock;
      scrollToPassage(activeBlock);
    }
  }, [activeBlock, isPlayingAudio, audioCurrentTime]);

  useEffect(() => {
    if (activeSilenceBefore < 0) { scrolledSilence.current = -1; return; }
    if (!isPlayingAudio || scrolledSilence.current === activeSilenceBefore || Date.now() < manualScrollUntil.current) return;
    const pane = transcriptScroll.current, marker = silenceRefs.current.get(activeSilenceBefore);
    if (!pane || !marker) return;
    scrolledSilence.current = activeSilenceBefore;
    const p = pane.getBoundingClientRect(), m = marker.getBoundingClientRect();
    pane.scrollTo({ top: pane.scrollTop + m.top - (p.top + p.height * .55), behavior: "smooth" });
  }, [activeSilenceBefore, isPlayingAudio]);

  // A passage can be taller than the pane. While it plays, keep the word being
  // spoken in a comfortable band instead of centring the whole passage.
  useEffect(() => {
    if (!isPlayingAudio || activeWord < 0 || Date.now() < manualScrollUntil.current) return;
    const pane = transcriptScroll.current;
    const word = pane?.querySelector<HTMLElement>("[data-word-active=\"true\"]");
    if (!pane || !word) return;
    const p = pane.getBoundingClientRect(), w = word.getBoundingClientRect();
    const videoBottom = pane.querySelector(".meeting-video")?.getBoundingClientRect().bottom ?? p.top;
    const top = Math.min(p.bottom - 40, Math.max(p.top, videoBottom + 8));
    const height = Math.max(40, p.bottom - top);
    const from = top + height * .15, to = top + height * .8;
    if (w.top < from || w.bottom > to) {
      pane.scrollTo({ top: pane.scrollTop + w.top - (top + height * .3), behavior: "smooth" });
    }
  }, [activeWord, activeBlock, isPlayingAudio]);

  // Speaker Snippet Preview Playback
  const [previewSpeaker, setPreviewSpeaker] = useState<{ id: string; name: string; path?: string | null } | null>(null);
  // The step-by-step "who is speaking?" dialog: only the unnamed speakers (from
  // action items) or every speaker, unnamed first (from the Speakers tab).
  const [speakerNaming, setSpeakerNaming] = useState<{ onlyUnnamed: boolean } | null>(null);

  // Modals & Renaming
  const [isVaultOpen, setIsVaultOpen] = useState(false);
  const [reviewMeetingId, setReviewMeetingId] = useState<number | null>(null);
  // A stopped call being transcribed + diarized (between the backend's
  // meeting-processing-started and meeting-processing-finished events).
  const [queuedRecordings, setQueuedRecordings] = useState<{ job_id: string; title: string }[]>([]);
  const processingJobRef = useRef<string | undefined>(undefined);
  const [processing, setProcessing] = useState<{ title: string; platform: string; startedAt: number; stage?: string; job_id?: string } | null>(null);
  const [importPreview, setImportPreview] = useState<{ title: string; model_id?: string; paragraphs: { start_ms: number; end_ms: number; text: string }[]; completed_ms: number; total_ms: number } | null>(null);
  const [showImportPreview, setShowImportPreview] = useState(false);
  const previewOpenRef = useRef(false);
  const openImportPreview = () => { stopFullAudio(); stopSnippetAudio(); previewOpenRef.current = true; setShowImportPreview(true); };
  const [processingError, setProcessingError] = useState<string | null>(null);
  const [processingStopped, setProcessingStopped] = useState(false);
  const [stoppingProcessing, setStoppingProcessing] = useState(false);
  const stopProcessing = async () => {
    setStoppingProcessing(true);
    requestImportStop();
    try { if (!await invoke<boolean>("cancel_meeting_processing", {jobId:processing?.job_id ?? null})) setStoppingProcessing(false); }
    catch (error) { setStoppingProcessing(false); setProcessingError(String(error)); }
  };
  const [processingElapsed, setProcessingElapsed] = useState(0);
  const importBatch = useImportBatch();
  // A single import shows in the processing card while it runs; a failed one
  // stays in the import card, which says why and offers Retry.
  const batchItems = importBatch && (importBatch.items.length > 1 || (!importBatch.running && importBatch.items.some(item => item.status === "failed"))) ? importBatch.items : null;
  const importPercent = importPreview && importPreview.total_ms > 0 ? Math.min(100, Math.round(importPreview.completed_ms / importPreview.total_ms * 100)) : null;
  const openImportedMeeting = (id: number) => { setSelectedPlatform("All"); setSearchQuery(""); selectMeeting(id); };
  const [editingTitle, setEditingTitle] = useState("");
  const titleSuggestion = useMeetingTitleSuggestion(selectedMeetingId, useGpu);
  const summarySuggestion = useNuExtractSuggestion<string[]>("summarize_meeting", selectedMeetingId, useGpu);
  const summaryShown = summarySuggestion.suggestion.status !== "idle";
  const summaryPresence = usePresence(summaryShown, 220);
  const lastSummary = useRef<Suggestion<string[]>>(summarySuggestion.suggestion);
  if (summaryShown) lastSummary.current = summarySuggestion.suggestion;
  const shownSummary = summaryShown ? summarySuggestion.suggestion : lastSummary.current;
  const [summarySaving, setSummarySaving] = useState(false);
  const applySummary = async (points: string[]) => {
    if (!selectedMeeting || summarySaving) return;
    const meetingId = selectedMeeting.id;
    setSummarySaving(true);
    try {
      await invoke("save_meeting_summary", { meetingId, summary: points });
      setSelectedMeeting(prev => prev?.id === meetingId ? { ...prev, summary: points } : prev);
      summarySuggestion.dismiss();
    } catch (e) {
      setToolbarError(`Couldn't save the summary: ${e}`);
    } finally { setSummarySaving(false); }
  };
  const [bulkNaming, setBulkNaming] = useState<{ id: number; title: string }[] | null>(null);
  const [fileNamesHidden, setFileNamesHidden] = useState(false);
  const [myTasksOpen, setMyTasksOpen] = useState(false);
  /** Open a meeting and play from a moment once its detail has loaded. */
  const pendingSeek = useRef<{ id: number; ms: number } | null>(null);
  const fileNamedMeetings = useMemo(() => meetings.filter(m => looksLikeFileName(m.title)), [meetings]);
  // The suggestion row slides open and closed; while closing it keeps showing what it last said.
  const suggestionShown = titleSuggestion.suggestion.status !== "idle";
  const suggestionPresence = usePresence(suggestionShown, 220);
  const lastSuggestion = useRef<TitleSuggestion>(titleSuggestion.suggestion);
  if (suggestionShown) lastSuggestion.current = titleSuggestion.suggestion;
  const shownSuggestion = suggestionShown ? titleSuggestion.suggestion : lastSuggestion.current;
  const [titleJustSet, setTitleJustSet] = useState(false);
  useEffect(() => {
    if (!titleJustSet) return;
    const timer = setTimeout(() => setTitleJustSet(false), 900);
    return () => clearTimeout(timer);
  }, [titleJustSet]);
  const titleDraft = useRef<string | null>(null);
  const titleWrites = useRef(serialTasks());
  const titleRequests = useRef(new Map<number, { revision: number; title: string }>());
  const savedTitles = useRef(new Map<number, { revision: number; title: string }>());
  const titleRevision = useRef(0);
  const [renamingSpeakerId, setRenamingSpeakerId] = useState<string | null>(null);
  // Speaker ids like "speaker_remote_1" repeat across meetings: close any open
  // rename field when another meeting is opened.
  useEffect(() => {
    setAssignBlock(null); setRenamingSpeakerId(null); setSpeakerHint(""); setConfirmRerun(null); setDetailView("summary"); setPassageMenu(null);
    // A menu opened by right-clicking this very meeting stays open.
    if (menuMeetingRef.current !== selectedMeetingId) setMoreOpen(false);
  }, [selectedMeetingId, isVisible]);
  const [speakerNewName, setSpeakerNewName] = useState("");
  /** The speaker being renamed joined just this once: don't remember their voice. */
  const [speakerOneOff, setSpeakerOneOff] = useState(false);
  const [copiedTranscript, setCopiedTranscript] = useState(false);
  const [copiedTurn, setCopiedTurn] = useState<number | null>(null);
  const [exportedNotes, setExportedNotes] = useState(false);
  /** The meeting the delete dialog is asking about (the open one, or one right-clicked in the list). */
  const [deleteTarget, setDeleteTarget] = useState<Pick<MeetingSummaryRecord, "id" | "title" | "created_at" | "duration_ms"> | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [deleteError, setDeleteError] = useState("");
  /** A failed copy / export / delete, shown under the toolbar. */
  const [toolbarError, setToolbarError] = useState("");

  /** The user went back to the list; reloads must not open a meeting again. */
  const listChosen = useRef(false);
  /** The live transcript is open. A small window shows the list or one pane,
   *  so this, not "no meeting chosen", is what puts the live view on screen. */
  const [liveOpen, setLiveOpen] = useState(false);
  const selectMeeting = (id: number | null) => {
    if (id !== null) { listChosen.current = false; setLiveOpen(false); }
    previewOpenRef.current = false; setShowImportPreview(false);
    if (selectedMeetingIdRef.current !== id) {
      detailRequestRef.current += 1;
      selectedMeetingIdRef.current = id;
      setSelectedMeeting(null);
      titleDraft.current = null;
      setEditingTitle("");
      setLoadingDetail(false);
      setDeleteTarget(null);
      setDeleteError("");
      setToolbarError("");
      stopFullAudio();
      stopSnippetAudio();
      setPreviewSpeaker(null);
      manualScrollUntil.current = 0; scrolledBlock.current = -1;
      setAudioCurrentTime(0);
      setAudioDuration(0);
      selectedAudioPathRef.current = null;
    }
    setSelectedMeetingId(id);
  };

  // Fetch list of meetings and platform counts
  const [historyPages, setHistoryPages] = useState(1);
  const historyPagesRef = useRef(historyPages);
  historyPagesRef.current = historyPages;
  const loadMeetings = async () => {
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
        }),
        invoke<PlatformCount[]>("get_meeting_platform_counts").catch(() => []),
      ]);
      if (request !== listRequestRef.current) return;
      setMeetings(list);
      setPlatformCounts(counts || []);

      // Auto-select first meeting on wider screens if none selected or if previously selected was deleted.
      // Not after the user went back to the list: the list and a meeting take turns
      // on screen, so a search typed there would jump into its first result.
      if (list.length > 0) {
        if (!selectedMeetingIdRef.current || ((searchQueryRef.current.trim() || selectedPlatformRef.current !== "All") && !list.some(m => m.id === selectedMeetingIdRef.current))) {
          if (listChosen.current) { if (selectedMeetingIdRef.current) selectMeeting(null); }
          else if (window.innerWidth >= 768) selectMeeting(list[0].id);
        }
      } else {
        selectMeeting(null);
      }
    } catch (err) {
      log.error("Failed to load meetings list:", err);
    } finally {
      if (request === listRequestRef.current) setLoadingList(false);
    }
  };

  // Dynamic available platforms list
  // Filter values are the stored platform keys (the backend filters on them);
  // labels come from getPlatformMeta. Mixing in display names used to add a
  // second "Zoom" chip next to "zoom" that matched nothing.
  const availablePlatforms = useMemo(() => {
    const standard = ["Google Meet", "Zoom", "Microsoft Teams", "Slack", "Webex", "Discord", "Direct Audio"];
    if (platformCounts.length === 0) {
      return ["All", ...standard];
    }
    const stored = platformCounts.filter((c) => c.count > 0).map((c) => c.platform);
    return ["All", ...Array.from(new Set(stored))];
  }, [platformCounts]);

  // Grouped meetings by platform
  const groupedMeetings = useMemo(() => {
    const groups: Record<string, MeetingSummaryRecord[]> = {};
    for (const m of meetings) {
      const plat = m.platform || "Direct Audio";
      if (!groups[plat]) {
        groups[plat] = [];
      }
      groups[plat].push(m);
    }
    return groups;
  }, [meetings]);

  const toggleCollapsePlatform = (plat: string) => {
    setCollapsedPlatforms((prev) => ({
      ...prev,
      [plat]: !prev[plat],
    }));
  };

  // Fetch detail for selected meeting
  const loadMeetingDetail = async (id: number) => {
    if (!visibleRef.current || selectedMeetingIdRef.current !== id) return;
    const request = ++detailRequestRef.current;
    const savedBeforeRead = savedTitles.current.get(id);
    // Refresh labels in place. Replacing the detail with a spinner remounts its
    // scroll panes, loses the reading position and restarts their animations.
    const refreshing = selectedMeetingRef.current?.id === id;
    if (!refreshing) {
      setLoadingDetail(true);
      stopFullAudio();
      stopSnippetAudio();
    }
    try {
      const detail = await invoke<MeetingDetailRecord>("get_meeting_detail", {
        meetingId: id,
      });
      if (request !== detailRequestRef.current || selectedMeetingIdRef.current !== id) return;
      // A read may have captured the old row while a title write was pending.
      const savedDuringRead = savedTitles.current.get(id);
      if (savedDuringRead && savedDuringRead !== savedBeforeRead) detail.title = savedDuringRead.title;
      const audioPath = detail.audio_path ?? null;
      if (selectedAudioPathRef.current !== audioPath) resetFullAudio();
      selectedAudioPathRef.current = audioPath;
      setSelectedMeeting(detail);
      if (!refreshing) setAudioFailed(false);
      setEditingTitle(titleDraft.current ?? titleRequests.current.get(id)?.title ?? detail.title);
    } catch (err) {
      if (request === detailRequestRef.current) log.error("Failed to load meeting detail:", err);
    } finally {
      if (request === detailRequestRef.current) setLoadingDetail(false);
    }
  };

  useEffect(() => {
    if (isVisible) {
      loadMeetings();
    } else {
      // Keep the selected ID, but release transcript text and rendered passages.
      // Native processing listeners stay mounted while the library is hidden.
      ++listRequestRef.current;
      ++detailRequestRef.current;
      setMeetings([]);
      setSelectedMeeting(null);
      setActionItems([]);
      setLoadingList(false);
      setLoadingDetail(false);
    }
  // eslint-disable-next-line react-hooks/exhaustive-deps -- these helpers are recreated every render and read current state through refs, so the listed inputs decide when this runs
  }, [searchQuery, selectedPlatform, historyPages, isVisible]);

  useEffect(() => {
    if (selectedMeetingId !== null) {
      loadMeetingDetail(selectedMeetingId);
    }
  // eslint-disable-next-line react-hooks/exhaustive-deps -- these helpers are recreated every render and read current state through refs, so the listed inputs decide when this runs
  }, [selectedMeetingId, isVisible]);

  // Processing indicator lifecycle
  useEffect(() => {
    let disposed = false; let receivedLifecycleEvent = false; let receivedQueueEvent = false;
    let pendingStage: string | undefined;
    let pendingPreview: typeof importPreview | undefined;
    const unlisteners: Promise<() => void>[] = [
      listen<{job_id: string; title: string}>(EVENTS.meetingProcessingQueued, ({payload}) => {
        if (disposed) return;
        receivedQueueEvent = true;
        setQueuedRecordings(current => [...current.filter(job => job.job_id !== payload.job_id), payload]);
      }),
      listen<{ title: string; platform: string; job_id?: string }>(EVENTS.meetingProcessingStarted, (event) => {
        if (disposed) return;
        receivedLifecycleEvent = true; processingJobRef.current = event.payload?.job_id;
        setQueuedRecordings(current => current.filter(job => job.job_id !== event.payload?.job_id));
        setProcessingStopped(false); setStoppingProcessing(false);
        setProcessingError(null);
        setImportPreview(null); previewOpenRef.current = false; setShowImportPreview(false);
        setProcessingElapsed(0);
        setProcessing({
          title: event.payload?.title || "Meeting",
          platform: event.payload?.platform || "",
          startedAt: Date.now(), job_id:event.payload?.job_id,
        });
      }),
      listen<{ stage: string }>(EVENTS.meetingProcessingProgress, event => {
        if (disposed) return;
        pendingStage = event.payload.stage;
        setProcessing(previous => previous ? { ...previous, stage: event.payload.stage } : previous);
      }),
      listen<{ title: string; model_id?: string; paragraphs: { start_ms: number; end_ms: number; text: string }[]; completed_ms: number; total_ms: number }>(EVENTS.meetingProcessingPreview, event => {
        if (disposed) return;
        pendingPreview = event.payload; setImportPreview(event.payload);
      }),
      listen<{ meeting_id: number | null; error: string | null; cancelled?: boolean; job_id?: string }>(EVENTS.meetingProcessingFinished, (event) => {
        if (disposed) return;
        setQueuedRecordings(current => current.filter(job => job.job_id !== event.payload?.job_id));
        if (event.payload?.job_id && processingJobRef.current && event.payload.job_id !== processingJobRef.current) { void loadMeetings(); return; }
        processingJobRef.current = undefined;
        receivedLifecycleEvent = true; setProcessing(null); setStoppingProcessing(false);
        const stopped=!!event.payload?.cancelled || !!event.payload?.error?.includes("Meeting processing stopped");
        const savedWithGap = !!event.payload?.meeting_id && !!event.payload?.error?.startsWith("Meeting saved");
        setProcessingStopped(stopped);
        if (stopped) {setProcessingError(null);} else if (event.payload?.error) {
          setProcessingError(event.payload.error);
        } else if (!event.payload?.meeting_id) {
          setProcessingError("Nothing was saved: no speech was transcribed from the recording.");
        } else {
          setProcessingError(null);
        }
        loadMeetings();
        const savedId = event.payload?.meeting_id;
        if (savedId && (!event.payload?.error || savedWithGap) && previewOpenRef.current) {
          selectMeeting(savedId);
        }
        if (savedId && (!event.payload?.error || savedWithGap) && savedId === selectedMeetingIdRef.current) {
          void loadMeetingDetail(savedId);
        }
      }),
    ];
    void Promise.all(unlisteners).then(() => invoke<MeetingImportStatus | null>("get_meeting_import_status")).then(status => {
      if (disposed || receivedLifecycleEvent || !status) return;
      if (!receivedQueueEvent) setQueuedRecordings(status.queued_recordings ?? []); processingJobRef.current = status.job_id;
      setImportPreview(pendingPreview ?? status.preview ?? null); const stopped=!!status.error?.includes("Meeting processing stopped");setProcessingStopped(stopped);setProcessingError(stopped ? null : status.error ?? null);
      if (status.running) setProcessing({title:status.title,platform:status.platform,startedAt:status.startedAt,stage:pendingStage ?? status.stage,job_id:status.job_id});
    }).catch(() => {});
    return () => {
      disposed = true;
      unlisteners.forEach((u) => u.then((fn) => fn()));
    };
  // eslint-disable-next-line react-hooks/exhaustive-deps -- these helpers are recreated every render and read current state through refs, so the listed inputs decide when this runs
  }, []);

  useEffect(() => {
    if (!processing) return;
    const timer = setInterval(() => {
      setProcessingElapsed(Math.floor((Date.now() - processing.startedAt) / 1000));
    }, 1000);
    return () => clearInterval(timer);
  }, [processing]);

  // Meetings added, changed or removed by the sync folder (meeting_sync.rs).
  useEffect(() => {
    const off = listen<{ changed_ids: number[]; removed_ids: number[] }>(EVENTS.meetingsSynced, (event) => {
      loadMeetings();
      const selected = selectedMeetingIdRef.current;
      if (selected != null && event.payload.changed_ids.includes(selected)) void loadMeetingDetail(selected);
    });
    return () => { off.then(f => f()); };
  // eslint-disable-next-line react-hooks/exhaustive-deps -- the loaders read current state through refs
  }, []);

  // Listen for backend meeting processing completion event
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let disposed = false;
    listen<{ meeting_id: number; imported?: boolean }>(EVENTS.meetingProcessingComplete, (event) => {
      const id = event.payload?.meeting_id;
      if (id) {
        // A just-recorded call opens in the list, ready to read. Nothing asks for
        // details first; "Edit details…" in the meeting menu still offers them.
        if (!event.payload.imported && visibleRef.current && !recordingRef.current) selectMeeting(id);
        loadMeetings();
        if (id === selectedMeetingIdRef.current) void loadMeetingDetail(id);
      }
    }).then((u) => {
      if (disposed) u();
      else unlisten = u;
    });

    return () => {
      disposed = true;
      if (unlisten) unlisten();
      stopFullAudio();
      stopSnippetAudio();
    };
  // eslint-disable-next-line react-hooks/exhaustive-deps -- these helpers are recreated every render and read current state through refs, so the listed inputs decide when this runs
  }, []);

  useEffect(() => {
    if (!isVisible) { stopFullAudio(); stopSnippetAudio(); }
  // eslint-disable-next-line react-hooks/exhaustive-deps -- the stop helpers only touch refs and setters; hiding the panel is what should stop playback
  }, [isVisible]);

  // ── Full Audio Player Controls ──────────────────────────────────
  /** Seeks, and brings the passage at that time into view. */
  const handleScrubAudio = (targetSec: number) => {
    const target = Math.max(0, targetSec);
    setVideoSeekVersion(version => version + 1);
    manualScrollUntil.current = 0;
    const next = blocks.findIndex(t => t.end_ms / 1000 > target);
    const index = next < 0 ? blocks.length - 1 : next;
    scrolledBlock.current = index;
    scrollToPassage(index);
    seekFullAudio(target);
  };

  const handleToggleFullAudio = (seekTo?: number, forcePlay = false) => {
    if (!selectedMeeting?.audio_path) return;
    if (seekTo !== undefined && (!isPlayingAudio || forcePlay)) handleScrubAudio(seekTo);
    toggleFullAudio(seekTo, forcePlay);
  };

  useEffect(()=>{
    if (!focusRequest) return;
    setSearchQuery("");setSelectedPlatform("All");setDetailView("transcript");setTranscriptQuery("");
    selectMeeting(focusRequest.id);
  // eslint-disable-next-line react-hooks/exhaustive-deps -- these helpers are recreated every render and read current state through refs, so the listed inputs decide when this runs
  },[focusRequest]);
  useEffect(()=>{
    setExcerptRange(null);setExcerptMode(false);
  },[selectedMeetingId]);
  useEffect(()=>{
    if (!isVisible || !focusRequest || selectedMeeting?.id!==focusRequest.id || focusHandled.current===focusRequest.request) return;
    focusHandled.current=focusRequest.request;
    if (focusRequest.startMs!==null) {
      handleScrubAudio(focusRequest.startMs/1000);
      if(selectedMeeting.audio_path && !selectedMeeting.audio_missing) handleToggleFullAudio(focusRequest.startMs/1000,true);
      setDetailView("transcript");
      revealPassageAt(focusRequest.startMs);
    }
  // eslint-disable-next-line react-hooks/exhaustive-deps -- these helpers are recreated every render and read current state through refs, so the listed inputs decide when this runs
  },[focusRequest,selectedMeeting,isVisible]);
  const exportSelectedExcerpt=async()=>{
    if(!selectedMeeting||!excerptRange||excerptBusy.current)return;
    const selected=blocks.slice(Math.min(...excerptRange),Math.max(...excerptRange)+1);
    if(!selected.length)return;
    const startMs=Math.min(...selected.map(b=>b.start_ms)),endMs=Math.min(selectedMeeting.duration_ms,Math.max(...selected.map(b=>b.end_ms)));
    const meetingId=selectedMeeting.id;
    excerptBusy.current=true;setExportingExcerpt(true);setToolbarError("");
    try {
      const path=await saveDialog({title:"Export audio and transcript excerpt",defaultPath:"meeting-excerpt.zip",filters:[{name:"Audio and transcript ZIP",extensions:["zip"]}]});
      if(path) await invoke("export_meeting_excerpt",{meetingId,startMs,endMs,path});
    } catch(e) {if(selectedMeetingIdRef.current===meetingId)setToolbarError(String(e));}
    finally {excerptBusy.current=false;setExportingExcerpt(false);}
  };

  /** Saves one passage as a WAV, or as an MP4 with its words lighting up as they're spoken. */
  const saveClip=async(index:number,kind:"audio"|"video")=>{
    const block=blocks[index];
    if(!selectedMeeting||!block||clipAbort.current)return;
    const meetingId=selectedMeeting.id;
    const startMs=Math.max(0,block.start_ms),endMs=Math.min(selectedMeeting.duration_ms,block.end_ms);
    if(endMs<=startMs)return;
    const ext=kind==="audio"?"wav":"mp4";
    setToolbarError("");setClipSaved(null);
    const abort=new AbortController();clipAbort.current=abort;
    try {
      const path=await saveDialog({title:kind==="audio"?"Save audio clip":"Save video clip",defaultPath:clipFileName(block.speaker_name,startMs,ext),
        filters:[{name:kind==="audio"?"WAV audio":"MP4 video",extensions:[ext]}]});
      if(!path)return;
      const name=path.split(/[\\/]/).pop()||path;
      setClipJob({kind,progress:0,name});
      if(kind==="audio") await invoke("export_meeting_clip_audio",{meetingId,startMs,endMs,path});
      else {
        const wav=await invoke<ArrayBuffer>("meeting_clip_audio",{meetingId,startMs,endMs});
        const mp4=await renderClipVideo({speaker:block.speaker_name,title:selectedMeeting.title,startMs,endMs,words:blockWords[index]??[]},wav,
          progress=>setClipJob(job=>job&&{...job,progress}),abort.signal);
        await invoke("save_meeting_clip_video",mp4,{headers:{"x-clip-path":clipPathHeader(path)}});
      }
      if(selectedMeetingIdRef.current===meetingId)setClipSaved({path,name});
    } catch(e) {
      if((e as Error)?.name!=="AbortError"&&selectedMeetingIdRef.current===meetingId)setToolbarError(`Couldn't save the clip: ${e instanceof Error?e.message:String(e)}`);
    } finally {clipAbort.current=null;setClipJob(null);}
  };
  useEffect(()=>{clipAbort.current?.abort();setClipSaved(null);},[selectedMeetingId]);

  const handleCycleSpeed = cycleSpeed;
  const handleVolumeChange = changeVolume;
  const handlePlaySnippet = playSnippet;

  const changeSpeakers = async (command: string, args: Record<string, unknown>) => {
    if (!selectedMeeting || speakerMutation.current) return;
    const id = selectedMeeting.id;
    if (command === "reseparate_meeting_speakers") {
      try { args.expectedSpeakers = speakerCountHint(speakerHint); }
      catch (error) { setToolbarError(String(error)); return; }
    }
    speakerMutation.current = true; setSpeakerBusy(true);
    try {
      const rerun = command === "reseparate_meeting_speakers" || command === "reprocess_meeting";
      if (rerun) { onImportProcessingChange?.(true); stopFullAudio(); }
      try { await invoke(command, { meetingId: id, ...args }); }
      finally { if (rerun) onImportProcessingChange?.(false); }
      if (selectedMeetingIdRef.current === id) await loadMeetingDetail(id);
      void loadMeetings();
      if (selectedMeetingIdRef.current === id) setToolbarError("");
    } catch (error) {
      if (selectedMeetingIdRef.current === id) setToolbarError(String(error));
    } finally { speakerMutation.current = false; setSpeakerBusy(false); }
  };

  const assignPassage = async () => {
    if (!selectedMeeting || assignBlock === null || speakerMutation.current) return;
    const block = blocks[assignBlock];
    if (!block) return;
    const indices = assignAll ? selectedMeeting.turns.flatMap((turn, index) => turn.speaker_id === block.speaker_id ? [index] : []) : block.sourceIndices;
    const ids = indices.map(index => selectedMeeting.turn_ids?.[index]);
    if (ids.some(id => id === undefined)) { setToolbarError("Reopen this meeting before assigning a speaker."); return; }
    const meetingId = selectedMeeting.id;
    speakerMutation.current = true; setSpeakerBusy(true);
    try {
      await invoke("assign_meeting_turns", { meetingId, turnIds: ids, speakerId: assignPerson || null, newName: assignPerson ? null : assignName.trim() });
      if (selectedMeetingIdRef.current === meetingId) { setAssignBlock(null); setToolbarError(""); await loadMeetingDetail(meetingId); }
      void loadMeetings();
    } catch (error) { if (selectedMeetingIdRef.current === meetingId) setToolbarError(String(error)); }
    finally { speakerMutation.current = false; setSpeakerBusy(false); }
  };

  // Bumped on every search-hit click, so a hit in the meeting that's already
  // open still jumps (selecting it again doesn't change the open meeting).
  const [seekRequest, setSeekRequest] = useState(0);
  const openMeetingAt = (id: number, ms?: number) => {
    pendingSeek.current = ms != null ? { id, ms } : null;
    if (selectedMeeting?.id !== id) selectMeeting(id);
    setSeekRequest(n => n + 1);
  };
  /** Scrolls the transcript to the passage spoken at `ms` and marks it, playing or not. */
  const revealPassageAt = (ms: number) => {
    manualScrollUntil.current = 0;
    const tryScroll = (attempt: number) => {
      const index = blocksRef.current.findIndex(b => ms >= b.start_ms && ms < Math.max(b.end_ms, b.start_ms + 1));
      const at = index >= 0 ? index : blocksRef.current.findIndex(b => b.start_ms >= ms);
      const node = at >= 0 ? timelineRefs.current.get(at) : undefined;
      if (!node) {
        // The transcript tab is still rendering.
        if (attempt < 20) setTimeout(() => tryScroll(attempt + 1), 50);
        return;
      }
      node.scrollIntoView({ block: "center", behavior: "smooth" });
      node.classList.remove("turn-bubble--found");
      void node.offsetWidth;
      node.classList.add("turn-bubble--found");
    };
    tryScroll(0);
  };
  useEffect(() => {
    const seek = pendingSeek.current;
    if (!seek || selectedMeeting?.id !== seek.id) return;
    pendingSeek.current = null;
    setDetailView("transcript");
    if (selectedMeeting.audio_path && !selectedMeeting.audio_missing) handleToggleFullAudio(seek.ms / 1000, true);
    revealPassageAt(seek.ms);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- a pending seek applies when the opened meeting or a new search-hit click arrives
  }, [selectedMeeting?.id, seekRequest]);

  // Space/K play-pause, J/L ten seconds back/forward, E rename (while a meeting is open).
  const titleEditCancelled = useRef(false);
  const shortcutHandler = useRef<(e: KeyboardEvent) => void>(() => {});
  const readShortcut = useRef(createMeetingShortcutReader());
  shortcutHandler.current = (e: KeyboardEvent) => {
    const action = readShortcut.current(e);
    if (!isVisible || !selectedMeeting) return;
    if (!action) return;
    const playable = !!selectedMeeting.audio_path && !selectedMeeting.audio_missing && !audioFailed;
    if (action === "rename") {
      e.preventDefault();
      const input = document.getElementById("meetings-detail-title-input") as HTMLInputElement | null;
      input?.focus(); input?.select();
      return;
    }
    if (!playable) return;
    e.preventDefault();
    if (action === "toggle") handleToggleFullAudio();
    else {
      const next = audioCurrentTime + (action === "forward" ? 10 : -10);
      handleScrubAudio(Math.min(Math.max(0, next), audioDuration || next));
    }
  };
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => shortcutHandler.current(e);
    if (typeof window === "undefined" || typeof window.addEventListener !== "function") return;
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  // ── Detail Updates ─────────────────────────────────────────────
  const handleSaveTitle = async (chosen?: string) => {
    const typed = chosen ?? editingTitle;
    if (!selectedMeeting || !typed.trim()) {
      return;
    }
    const meetingId = selectedMeeting.id;
    const newTitle = typed.trim();
    if (chosen !== undefined) { titleDraft.current = newTitle; setEditingTitle(newTitle); }
    const previous = titleRequests.current.get(meetingId);
    if (previous?.title === newTitle) return;
    if (!previous && newTitle === selectedMeeting.title) {
      titleDraft.current = null;
      setEditingTitle(newTitle);
      return;
    }
    const revision = ++titleRevision.current;
    titleRequests.current.set(meetingId, { revision, title: newTitle });
    try {
      await titleWrites.current(() => invoke("update_meeting_title", { meetingId, title: newTitle }));
      savedTitles.current.set(meetingId, { revision, title: newTitle });
      if (titleRequests.current.get(meetingId)?.revision !== revision) return;
      titleRequests.current.delete(meetingId);
      if (selectedMeetingIdRef.current === meetingId) {
        if (titleDraft.current?.trim() === newTitle) {
          titleDraft.current = null;
          setEditingTitle(newTitle);
        }
        setSelectedMeeting((prev) => (prev?.id === meetingId ? { ...prev, title: newTitle } : prev));
        setToolbarError("");
      }
      loadMeetings();
    } catch (err) {
      log.error("Failed to update meeting title:", err);
      if (titleRequests.current.get(meetingId)?.revision === revision) {
        titleRequests.current.delete(meetingId);
        if (selectedMeetingIdRef.current === meetingId) setToolbarError(`Couldn't save the title: ${err}`);
      }
    }
  };

  const handleRenameSpeaker = async (speakerId: string) => {
    if (speakerMutation.current) {
      setToolbarError("Still saving the last speaker change. Try again in a moment.");
      return;
    }
    if (!selectedMeeting || !speakerNewName.trim()) {
      setRenamingSpeakerId(null);
      return;
    }

    const meetingId = selectedMeeting.id;
    speakerMutation.current = true;
    setSpeakerBusy(true);
    try {
      await invoke("rename_speaker", {
        meetingId,
        speakerId,
        newName: speakerNewName.trim(),
        updateVault: !speakerOneOff,
      });
      if (selectedMeetingIdRef.current === meetingId) {
        setRenamingSpeakerId(null);
        setToolbarError("");
        await loadMeetingDetail(meetingId);
      }
      void loadMeetings();
    } catch (err) {
      log.error("Failed to rename speaker:", err);
      if (selectedMeetingIdRef.current === meetingId) setToolbarError(`Couldn't rename the speaker: ${String(err)}`);
    } finally { speakerMutation.current = false; setSpeakerBusy(false); }
  };

  /** Name several speakers at once (the quick "who's who" form). "You" is not added to the Speaker Vault. */
  const renameSpeakers = async (names: { speakerId: string; name: string; oneOff?: boolean }[]) => {
    if (!selectedMeeting) return;
    if (speakerMutation.current) throw new Error("Speakers are still being updated. Try again in a moment.");
    const meetingId = selectedMeeting.id;
    speakerMutation.current = true;
    setSpeakerBusy(true);
    try {
      for (const { speakerId, name, oneOff } of names) {
        // A one-off speaker is named here only: no voice saved to the Speaker Vault.
        await invoke("rename_speaker", { meetingId, speakerId, newName: name, updateVault: !oneOff && name.toLowerCase() !== "you" });
      }
      if (selectedMeetingIdRef.current === meetingId) await loadMeetingDetail(meetingId);
      void loadMeetings();
    } finally {
      speakerMutation.current = false;
      setSpeakerBusy(false);
    }
  };

  /** Keeps only [startMs, endMs] of the selected meeting's recording. */
  const trimMeeting = async (startMs: number, endMs: number): Promise<TrimReport> => {
    if (!selectedMeeting) throw new Error("No meeting is open");
    if (speakerMutation.current) throw new Error("Still saving the last change. Try again in a moment.");
    const meetingId = selectedMeeting.id;
    speakerMutation.current = true;
    setSpeakerBusy(true);
    stopFullAudio();
    try {
      const report = await invoke<TrimReport>("trim_meeting", { meetingId, startMs, endMs });
      if (selectedMeetingIdRef.current === meetingId) await loadMeetingDetail(meetingId);
      void loadMeetings();
      return report;
    } finally {
      speakerMutation.current = false;
      setSpeakerBusy(false);
    }
  };

  /** "Background / not our team": the speaker's lines join Background noise. */
  const fileSpeakerUnderBackground = async (speakerId: string) => {
    if (!selectedMeeting) return;
    if (speakerMutation.current) throw new Error("Speakers are still being updated. Try again in a moment.");
    const meetingId = selectedMeeting.id;
    speakerMutation.current = true;
    setSpeakerBusy(true);
    try {
      await invoke("merge_meeting_speakers", { meetingId, fromSpeakerId: speakerId, intoSpeakerId: "background" });
      if (selectedMeetingIdRef.current === meetingId) await loadMeetingDetail(meetingId);
      void loadMeetings();
    } finally {
      speakerMutation.current = false;
      setSpeakerBusy(false);
    }
  };

  const openDeleteDialog = (target: Pick<MeetingSummaryRecord, "id" | "title" | "created_at" | "duration_ms"> | null = selectedMeeting) => {
    if (!target) return;
    setDeleteError("");
    setDeleteTarget({ id: target.id, title: target.title, created_at: target.created_at, duration_ms: target.duration_ms });
  };
  const closeDeleteDialog = useCallback(() => { setDeleteTarget(null); setDeleteError(""); }, []);

  /** Runs from the dialog's Delete button; the dialog stays open on failure. */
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
      loadMeetings();
    } catch (err) {
      log.error("Failed to delete meeting:", err);
      setDeleteError(String(err));
    } finally {
      setDeleting(false);
    }
  };

  // For a recording imported into Meetings by mistake: becomes a Files entry
  // for the same original file. Recorded calls have no original, so they stay.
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
      setToolbarError(`Couldn't move this meeting to Files: ${err}`);
    }
  };

  /** Saves the notes to a file the user picks (Markdown, text or JSON). */
  const handleExport = async (format: ExportFormat, target: { id: number; title: string } | null = selectedMeeting) => {
    if (!target) return;
    const meetingId = target.id;
    const fileName = exportFileName(target.title, format);
    const extension = fileName.slice(fileName.lastIndexOf(".") + 1);
    try {
      const path = await saveDialog({
        defaultPath: fileName,
        filters: [{ name: format === "markdown" ? "Markdown" : format === "json" ? "JSON" : "Text", extensions: [extension] }],
      });
      if (!path) return; // cancelled
      await invoke("save_meeting_notes", { meetingId, format, path });
      setToolbarError("");
      setExportedNotes(true);
      setTimeout(() => setExportedNotes(false), 2000);
    } catch (err) {
      log.error("Failed to export meeting notes:", err);
      setToolbarError(`Couldn't export the notes: ${err}`);
    }
  };

  const handleCopyTranscript = async (meeting: MeetingDetailRecord | null = selectedMeeting) => {
    if (!meeting) return;
    const text =
      meeting.turns && meeting.turns.length > 0
        ? meeting.turns
            .map(
              (t) =>
                `[${formatSeconds(Math.round(t.start_ms / 1000))}] ${who(t.speaker_name)}:\n${t.text}`
            )
            .join("\n\n")
        : meeting.transcript_raw;
    try {
      await copyToClipboard(text);
    } catch (err) {
      setToolbarError(`Couldn't copy the transcript: ${err}`);
      return;
    }
    setToolbarError("");
    setCopiedTranscript(true);
    setTimeout(() => setCopiedTranscript(false), 2000);
  };

  /** Copies a menu action's text, reporting a refused clipboard in the toolbar. */
  const copyText = async (text: string, what: string) => {
    try { await copyToClipboard(text); setToolbarError(""); }
    catch (err) { setToolbarError(`Couldn't copy the ${what}: ${err}`); }
  };
  // Handlers for the transcript passages. The object stays the same for the
  // panel's lifetime and calls the current handlers, so passages can skip
  // re-rendering while playback moves.
  const passageHandlers = useRef({ assignPassage: async () => {}, copyTurn: async (_s: string, _t: string, _i: number) => {}, play: (_s: number) => {} });
  const passageActions = useMemo<PassageActions>(() => ({
    play: seconds => passageHandlers.current.play(seconds),
    showSpeakers: () => setDetailView("speakers"),
    copy: (speaker, text, index) => void passageHandlers.current.copyTurn(speaker, text, index),
    startAssign: index => { setAssignBlock(index); setAssignPerson(""); setAssignName(""); setAssignAll(false); },
    setAssignPerson, setAssignName, setAssignAll,
    submitAssign: () => void passageHandlers.current.assignPassage(),
    cancelAssign: () => setAssignBlock(null),
    toggleExcerpt: index => setExcerptRange(range => range && range[0] === index && range[1] === index ? null : range ? [range[0], index] : [index, index]),
    registerPassage: (index, node) => { if (node) timelineRefs.current.set(index, node); else timelineRefs.current.delete(index); },
    registerSilence: (index, node) => { if (node) silenceRefs.current.set(index, node); else silenceRefs.current.delete(index); },
    openMenu: (index, x, y, wordMs) => {
      // Text selected inside the transcript is offered as "Copy selection".
      const selection = typeof window !== "undefined" ? window.getSelection?.() : null;
      const inTranscript = !!selection?.anchorNode && !!document.getElementById("meetings-panel-transcript")?.contains(selection.anchorNode);
      setPassageMenu({ index, x, y, wordMs, selected: inTranscript ? selection!.toString().trim() : "" });
    },
    openClipMenu: (index, x, y) => setPassageMenu({ index, x, y, wordMs: null, selected: "", clipOnly: true }),
  }), []);
  const assignPeople = useMemo(() => meetingSpeakers.filter(person => person.speaker_id !== "background"), [meetingSpeakers]);
  const hasMerges = !!selectedMeeting?.merges?.length;
  const assignForm = useMemo<AssignForm>(() => ({ person: assignPerson, name: assignName, all: assignAll, people: assignPeople, hasMerges }),
    [assignPerson, assignName, assignAll, assignPeople, hasMerges]);
  const passageAudio = !!selectedMeeting?.audio_path && !selectedMeeting.audio_missing && !audioFailed;
  const copyTurn = async (speaker: string, text: string, index: number) => {
    let includeSpeaker = true;
    try {
      const store = await settingsStore();
      includeSpeaker = (await store.get<boolean>(MEETING_KEYS.copySpeakerLabel)) ?? true;
    } catch { /* Keep the default speaker-labeled format if preferences are unavailable. */ }
    const copied = includeSpeaker ? `${speaker} : ${JSON.stringify(text)}` : text;
    try {
      await copyToClipboard(copied);
      setToolbarError("");
      setCopiedTurn(index);
      window.setTimeout(() => setCopiedTurn(current => current === index ? null : current), 1800);
    } catch (err) {
      setToolbarError(`Couldn't copy this passage: ${err}`);
    }
  };
  /** The open meeting's action items include unsaved edits; another meeting's come from its record. */
  const summaryText = (meeting: MeetingDetailRecord) => {
    const items = meeting.id === selectedMeeting?.id ? actionItems : meeting.action_items ?? [];
    return [
    meeting.title,
    ...(meeting.summary.length ? ["", "Summary", ...meeting.summary.map(point => `- ${point}`)] : []),
    ...(items.length ? ["", "Action items", ...items.map(item =>
      `- [${item.status === "done" ? "x" : " "}] ${item.assignee && item.assignee !== "Unassigned" ? `${item.assignee}: ` : ""}${item.task}`)] : []),
  ].join("\n");
  };
  /** A meeting's full record: the open one as shown, any other read for this action. */
  const meetingRecord = async (id: number): Promise<MeetingDetailRecord | null> => {
    if (selectedMeeting?.id === id) return selectedMeeting;
    try {
      return await invoke<MeetingDetailRecord>("get_meeting_detail", { meetingId: id });
    } catch (err) {
      setToolbarError(`Couldn't read that meeting: ${err}`);
      return null;
    }
  };
  /** Puts the cursor in the title once that meeting is open (it may still be loading). */
  const focusTitleWhenReady = (id: number, tries = 40) => {
    if (selectedMeetingIdRef.current !== id || tries <= 0 || typeof requestAnimationFrame !== "function") return;
    const input = document.getElementById("meetings-detail-title-input") as HTMLInputElement | null;
    if (input) { input.focus(); input.select(); return; }
    requestAnimationFrame(() => focusTitleWhenReady(id, tries - 1));
  };
  /**
   * Opens the menu at the pointer for a meeting right-clicked in the list. It
   * acts on that meeting without opening it, so playback and the open meeting
   * stay as they are.
   */
  const openMeetingMenuAt = (event: React.MouseEvent, meetingId: number) => {
    event.preventDefault();
    menuMeetingRef.current = meetingId;
    setMenuTargetId(meetingId);
    setMenuPage("main");
    setMorePoint({ x: event.clientX, y: event.clientY });
    setMoreOpen(true);
  };
  const runMenu = (action: () => void) => () => { setMoreOpen(false); action(); };


  const isRecordingCall = isRecording && isDualChannelRecording;
  /** Shows the call being recorded in the detail pane; list reloads leave it there. */
  const openLive = () => { listChosen.current = true; selectMeeting(null); setLiveOpen(true); };
  const closeLive = () => { listChosen.current = true; setLiveOpen(false); };
  // A call that starts recording opens on its live transcript, not on the last meeting you read.
  const wasRecordingCall = useRef(false);
  useEffect(() => {
    if (isRecordingCall && !wasRecordingCall.current) openLive();
    if (!isRecordingCall) setLiveOpen(false);
    wasRecordingCall.current = isRecordingCall;
  // eslint-disable-next-line react-hooks/exhaustive-deps -- openLive is recreated every render; only the start of a call should run this
  }, [isRecordingCall]);
  const waitingForOthers = useMeetingWaiting(isRecordingCall) && isRecordingCall;
  /** The live transcript is what the detail pane shows (beside the list when wide). */
  const liveInPane = isRecordingCall && !selectedMeetingId && !showImportPreview;


  /** "31 min", "1 h 4 min", "40 s": short enough for a list row. */
  const shortDuration = (ms: number) => {
    const minutes = Math.round(ms / 60000);
    if (ms < 60000) return `${Math.max(1, Math.round(ms / 1000))} s`;
    return minutes < 60 ? `${minutes} min` : `${Math.floor(minutes / 60)} h${minutes % 60 ? ` ${minutes % 60} min` : ""}`;
  };
  /** One meeting in the list: its title, then where, when, how long, and who. */
  /** The searched words in bold inside a search excerpt. */
  const highlightMatch = (text: string, query: string) => {
    const q = query.trim();
    const at = q ? text.toLowerCase().indexOf(q.toLowerCase()) : -1;
    return at < 0 ? text : <>{text.slice(0, at)}<mark>{text.slice(at, at + q.length)}</mark>{text.slice(at + q.length)}</>;
  };

  const renderCard = (m: MeetingSummaryRecord) => {
    const meta = getPlatformMeta(m.platform);
    const d = new Date(m.created_at);
    const today = new Date();
    const sameDay = d.toDateString() === today.toDateString();
    const when = sameDay || Date.now() - d.getTime() < 2 * 86_400_000
      ? d.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" })
      : d.toLocaleDateString(undefined, { weekday: "short", month: "short", day: "numeric" });
    return (
      <div id={`meetings-card-${m.id}`} data-testid={`meetings-card-${m.id}`}
        key={m.id}
        className={`meeting-list-card meeting-list-row ${selectedMeetingId === m.id ? "selected" : ""}${arrivals.has(m.id) ? ` synced-${arrivals.get(m.id)}` : ""}`}
        style={arrivals.has(m.id) ? { "--dot": deviceColorVar(deviceOrigin(m.origin_device, syncDeviceState)?.color ?? "blue") } as React.CSSProperties : undefined}
        role="button" tabIndex={0} aria-label={`Open meeting ${m.title}`}
        onKeyDown={e => {
          if (e.key === "Enter" || e.key === " ") { e.preventDefault(); selectMeeting(m.id); }
          // The context-menu key (or Shift+F10) opens the same menu as right-click.
          if (e.key === "ContextMenu" || (e.shiftKey && e.key === "F10")) {
            const box = e.currentTarget.getBoundingClientRect();
            openMeetingMenuAt({ preventDefault: () => e.preventDefault(), clientX: box.left + 24, clientY: box.bottom - 6 } as React.MouseEvent, m.id);
          }
        }}
        onClick={() => selectMeeting(m.id)}
        onContextMenu={e => openMeetingMenuAt(e, m.id)}
      >
        <h3 className="meeting-card-title">{m.title}</h3>
        <div className="meeting-row-meta">
          <span className="meeting-row-platform" style={{ "--platform": meta.color } as React.CSSProperties}><i aria-hidden="true" />{meta.label}</span>
          <span>{when}</span>
          <span>{shortDuration(m.duration_ms)}</span>
          <span>{m.speaker_count} {m.speaker_count === 1 ? "person" : "people"}</span>
          {m.audio_missing && <span className="meeting-card-audio-missing" title="The recording file is gone; the transcript is still here">No audio</span>}
        </div>
        <DeviceChip origin={m.origin_device} className="meeting-row-device" />
        {m.match_text && m.match_ms != null && (
          <button type="button" className="meeting-card-match" id={`meetings-card-match-${m.id}`} data-testid={`meetings-card-match-${m.id}`}
            onClick={e => { e.stopPropagation(); openMeetingAt(m.id, m.match_ms); }} onKeyDown={e => e.stopPropagation()}
            title={m.has_audio ? "Open and play from here" : "Open the transcript here"}>
            <span className="meeting-card-match-time">▶ {Math.floor(m.match_ms / 60000)}:{String(Math.floor(m.match_ms / 1000) % 60).padStart(2, "0")}</span>
            {m.match_speaker && <span className="meeting-card-match-speaker">{m.match_speaker}</span>}
            <span className="meeting-card-match-text">{highlightMatch(m.match_text, searchQuery)}</span>
          </button>
        )}
      </div>
    );
  };

  useEffect(() => {
    passageHandlers.current = { assignPassage, copyTurn, play: seconds => handleToggleFullAudio(seconds, true) };
  });

  return (
    <div ref={meetingDropTargetRef} className="meetings-panel meetings-panel--workspace" data-testid="meetings-panel">
      {inPerson}
      <div className="meeting-workspace-header">
        <div className="meeting-workspace-title">
          <h1>Meetings</h1>
          <p>{platformCounts.reduce((sum, platform) => sum + platform.count, 0) || meetings.length} saved · {formatDurationMs(meetings.reduce((sum, m) => sum + m.duration_ms, 0))} listed</p>
        </div>
        <div className="meeting-workspace-actions">
          {isRecording && onBookmarkRecording && (
            <button
              id="meeting-bookmark-live"
              data-testid="meeting-bookmark-live"
              type="button"
              className="meeting-vault-btn meeting-bookmark-live"
              onClick={onBookmarkRecording}
              title="Bookmark this moment (Ctrl+Shift+B)"
              aria-keyshortcuts="Control+Shift+B"
            >
              <IconBookmark size={13} />
              <span className="vault-btn-text">Bookmark moment</span>
              <kbd aria-hidden="true">Ctrl ⇧ B</kbd>
            </button>
          )}
          {onRecordInPerson && !inPerson && !isRecording && (
            <button
              id="meetings-record-in-person-btn"
              data-testid="meetings-record-in-person-btn"
              type="button"
              className="meeting-vault-btn meeting-record-in-person-btn"
              onClick={onRecordInPerson}
              title="Record a meeting in the room on this computer's microphone"
            >
              <IconRecord size={12} />
              <span className="vault-btn-text">Record in person</span>
            </button>
          )}

          <button
            id="meetings-my-tasks-btn"
            data-testid="meetings-my-tasks-btn"
            type="button"
            className="meeting-vault-btn"
            aria-pressed={myTasksOpen}
            onClick={() => { setMyTasksOpen(open => !open); listChosen.current = true; selectMeeting(null); }}
            title="Action items assigned to you, across all meetings"
          >
            <IconCheck size={12} />
            <span className="vault-btn-text">My tasks</span>
          </button>
          <button
            id="meetings-vault-btn"
            data-testid="meetings-vault-btn"
            type="button"
            className="meeting-vault-btn"
            onClick={() => setIsVaultOpen(true)}
            title="Manage identified speakers & voiceprints"
          >
            <IconUsers size={13} />
            <span className="vault-btn-text">Speaker Vault</span>
          </button>
      <MeetingRecordingImport
        compact isVisible={isVisible} modelId={meetingModelId} useGpu={useGpu}
        dropTargetRef={meetingDropTargetRef}
        blocked={speechModelMissing || isRecording || !!processing || importBlocked || isVaultOpen || reviewMeetingId !== null}
        blockedReason={speechModelMissing ? "Download a speech model in Settings → Models to import meetings"
          : isRecording ? "Finish the current recording to import"
          : processing ? "Wait for this meeting to finish processing"
          : importBlocked ? "Wait for the current transcription or model load to finish"
          : undefined}
        hasDiarizationModel={hasDiarizationModel}
        onProcessingChange={onImportProcessingChange}
        onComplete={id => { setSelectedPlatform("All"); setSearchQuery(""); selectMeeting(id); void loadMeetings(); }}
        request={importRequest}
      />
        </div>
      </div>

      {/* Above the list and the meeting alike, so it shows at every window size. */}
      {speechModelMissing && (
        <div id="meetings-no-model" data-testid="meetings-no-model" className="meeting-processing-card meeting-no-model-card" role="status">
          <div className="meeting-processing-body">
            <span className="meeting-processing-label">No speech model downloaded</span>
            <span className="meeting-processing-detail">Meetings need one to transcribe imports and recordings. Granite Speech is the fastest. This goes away once one is installed.</span>
          </div>
          {onOpenModelSettings && <button id="meetings-no-model-open" data-testid="meetings-no-model-open" className="detail-tool-btn" type="button" onClick={onOpenModelSettings}>Get a model</button>}
        </div>
      )}

      {/* ── Active Live Call Banner (If call is detected or recording) ─ */}
      {(activeMeeting || isRecordingCall) && (
        <div className={`meeting-live-banner ${isRecordingCall ? "recording" : ""} ${selectedMeetingId ? "meeting-live-banner--has-selection" : ""}`}>
          <div className="meeting-live-left">
            <div className="meeting-live-pulse-dot" />
            <div className="meeting-live-meta">
              <div className="meeting-live-title-row">
                <span className="meeting-live-title">
                  {activeMeeting?.title.trim() || (activeMeeting ? `${activeMeeting.platform} Call` : "Call recording")}
                </span>
                <span className="meeting-card-platform-badge">
                  {activeMeeting?.platform.toUpperCase() || "CALL"}
                </span>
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
              <button
                id="meetings-stop-recording-btn"
                data-testid="meetings-stop-recording-btn"
                type="button"
                className="meeting-live-btn meeting-live-btn--stop"
                onClick={onStopRecording}
              >
                <IconStop size={14} />
                <span>Stop & Transcribe Call</span>
              </button>
            ) : (
              <button
                id="meetings-record-call-btn"
                data-testid="meetings-record-call-btn"
                type="button"
                className="meeting-live-btn meeting-live-btn--record"
                onClick={onStartDualRecording}
              >
                <IconRecord size={14} />
                <span>Record Call (Mic + Audio)</span>
              </button>
            )}
          </div>
        </div>
      )}
      {/* A wide window shows the live pane beside the list whenever no meeting is
          open, so the bar there would repeat it; a small window shows it once opened. */}
      {isRecordingCall && <LiveMeetingTranscript variant="bar"
        className={liveInPane ? (liveOpen ? "live-transcript--hidden" : "live-transcript--redundant") : ""}
        onOpen={liveInPane && liveOpen ? undefined : openLive} />}



      {/* ── Search & Filter Controls ─────────────────────────── */}
      <Presence show={!!(previewSpeaker && selectedMeeting)}>{previewSpeaker && selectedMeeting && <SpeakerPreviewModal key={`${selectedMeeting.id}-${previewSpeaker.id}`} meetingId={selectedMeeting.id}
        speakerId={previewSpeaker.id} speakerName={previewSpeaker.name} initialPath={previewSpeaker.path} onClose={() => setPreviewSpeaker(null)} />}</Presence>
      <Presence show={!!(speakerNaming && selectedMeeting)}>{speakerNaming && selectedMeeting && (() => {
        const queue = namingCandidates(selectedMeeting.turns, speakerNaming.onlyUnnamed);
        if (!queue.length) return null;
        const playable = !!selectedMeeting.audio_path && !selectedMeeting.audio_missing && !audioFailed;
        return <SpeakerNamingDialog key={`naming-${selectedMeeting.id}`} meetingId={selectedMeeting.id} speakers={queue} turns={selectedMeeting.turns}
          audioUrl={playable ? convertFileSrc(selectedMeeting.audio_path!) : null}
          knownNames={meetingSpeakers.map(person => person.speaker_name)}
          people={meetingSpeakers.map(person => ({ speaker_id: person.speaker_id, name: person.speaker_name }))}
          onRename={(speakerId, name, oneOff) => renameSpeakers([{ speakerId, name, oneOff }])}
          onMerge={(fromSpeakerId, intoSpeakerId) => changeSpeakers("merge_meeting_speakers", { fromSpeakerId, intoSpeakerId })}
          onBackground={fileSpeakerUnderBackground}
          onClose={() => { setSpeakerNaming(null); }} />;
      })()}</Presence>



      {/* ── 2-Column Master-Detail Catalog Layout ─────────────── */}
      <div className={`meeting-catalog-layout ${selectedMeetingId || showImportPreview || (liveInPane && liveOpen) ? "has-selected-meeting" : ""}`}>
        <aside className="meeting-library" aria-label="Meeting library">
<div className="meeting-filter-bar">
          <div className="meeting-search-input-wrap">
            <IconSearch size={15} className="meeting-search-icon" />
            <input
              aria-label="Search meetings"
              id="meetings-search-input"
              data-testid="meetings-search-input"
              type="text"
              className="meeting-search-input"
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
              placeholder="Search meetings..."
            />
            {searchQuery && (
              <button
                id="meetings-search-clear-btn"
                data-testid="meetings-search-clear-btn"
                type="button"
                className="meeting-search-clear"
                onClick={() => setSearchQuery("")}
                aria-label="Clear search"
              >
                <IconX size={14} />
              </button>
            )}
          </div>
          <button id="meetings-filter-btn" data-testid="meetings-filter-btn" type="button"
            className={`meeting-filter-toggle${selectedPlatform !== "All" || groupByPlatform ? " is-active" : ""}`}
            aria-expanded={filtersOpen} aria-controls="meetings-filter-popover" aria-label="Filter and sort meetings"
            onClick={() => setFiltersOpen(open => !open)}><IconFilter size={14} /></button>
          <div id="meetings-filter-popover" className={`meeting-library-filters${filtersPresence.leaving ? " is-collapsing" : ""}`} hidden={!filtersPresence.render}>
            <select id="meetings-platform-filter" data-testid="meetings-platform-filter" aria-label="Filter meetings by platform" value={selectedPlatform} onChange={e => setSelectedPlatform(e.target.value)}>
              {availablePlatforms.map(platform => <option key={platform} value={platform}>{platform === "All" ? "All sources" : getPlatformMeta(platform).label}</option>)}
            </select>
            <select id="meetings-list-order" data-testid="meetings-list-order" aria-label="Meeting list order" value={groupByPlatform ? "platform" : "recent"} onChange={e => setGroupByPlatform(e.target.value === "platform")}>
              <option value="recent">Recent first</option><option value="platform">By source</option>
            </select>
          </div>
        </div>
        <div className="meeting-cards-list">
          {/* The call being recorded, first in the list, so its transcript is always one click away. */}
          {isRecordingCall && (
            <button type="button" id="meetings-live-row" data-testid="meetings-live-row"
              className={`meeting-list-card meeting-list-row meeting-live-row${!selectedMeetingId && !showImportPreview ? " selected" : ""}`}
              aria-current={!selectedMeetingId && !showImportPreview ? "true" : undefined}
              aria-label="Open the live transcript of the call being recorded"
              onClick={openLive}>
              <h3 className="meeting-card-title">
                {activeMeeting?.title.trim() || (activeMeeting ? `${activeMeeting.platform} Call` : "Call recording")}
              </h3>
              <div className="meeting-row-meta">
                <span className="meeting-live-row-now"><i aria-hidden="true" />Recording now</span>
                <span>{recordingClock}</span>
                <span>Live transcript</span>
              </div>
            </button>
          )}
          {queuedRecordings.map(job => (
            <div id={`meetings-panel-div-2-${job.job_id}`} key={job.job_id} className="meeting-processing-card" role="status" data-testid="meeting-recording-queued">
              <div className="meeting-processing-body">
                <span className="meeting-processing-label">{job.title || "Meeting recording"}</span>
                <span className="meeting-processing-detail">Audio saved · waiting to transcribe</span>
              </div>
            </div>
          ))}
          {processing && (
            <div
              id="meetings-processing-status"
              data-testid="meetings-processing-status"
              className="meeting-processing-card"
              role="status"
              aria-live="polite"
              aria-label={`Processing meeting: ${processing.title}`}
            >
              <span className="meeting-processing-dot" aria-hidden="true" />
              <div className="meeting-processing-body">
                <div className="meeting-processing-top-row">
                  <span className="meeting-processing-label">Processing meeting…</span>
                  <span className="meeting-processing-elapsed">{processingElapsed}s</span>
                </div>
                <h3 className="meeting-card-title">{processing.title}</h3>
                <span className="meeting-processing-detail">{processing.stage || "Preparing meeting processing"}</span>
                {!!importPreview && importPreview.total_ms > 0 && (
                  <div id="meetings-processing-progress" data-testid="meetings-processing-progress" className="meeting-processing-progress" role="progressbar" aria-label="Transcription progress"
                    aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.min(100, Math.round(importPreview.completed_ms / importPreview.total_ms * 100))}>
                    <span style={{ width: `${Math.min(100, importPreview.completed_ms / importPreview.total_ms * 100)}%` }} />
                  </div>
                )}
                {batchItems && <ImportBatchList items={batchItems} percent={importPercent} stage={processing.stage} onOpen={openImportedMeeting} />}
                {!!importPreview?.paragraphs.length && <button id="meetings-processing-read-transcript-btn" data-testid="meetings-processing-read-transcript-btn" className="detail-tool-btn" type="button" onClick={openImportPreview}>Read transcript · speaker labels pending</button>}
                <button id="meeting-processing-stop" data-testid="meeting-processing-stop" className="detail-tool-btn" type="button" disabled={stoppingProcessing || processing.stage?.startsWith("Saving")} onClick={() => void stopProcessing()}>{stoppingProcessing ? "Stopping…" : "Stop processing"}</button>
              </div>
            </div>
          )}
          {myTasksOpen && <MyTasks onOpen={(id, ms) => { setMyTasksOpen(false); openMeetingAt(id, ms); }} onClose={() => setMyTasksOpen(false)} />}
          {bulkNaming && <BulkNameSuggestions meetings={bulkNaming} useGpu={useGpu} onRenamed={() => void loadMeetings()} onOpen={id => selectMeeting(id)} onClose={() => setBulkNaming(null)} />}
          {!processing && !batchItems && !bulkNaming && !fileNamesHidden && titleSuggestion.available && fileNamedMeetings.length > 0 && (
            <div id="file-named-meetings" data-testid="file-named-meetings" className="meeting-processing-card bulk-names-nudge" role="status">
              <span>{fileNamedMeetings.length === 1 ? "1 meeting is" : `${fileNamedMeetings.length} meetings are`} still named after {fileNamedMeetings.length === 1 ? "its file" : "their files"}.</span>
              <button id="file-named-suggest-btn" data-testid="file-named-suggest-btn" className="detail-tool-btn" type="button" onClick={() => setBulkNaming(fileNamedMeetings.map(m => ({ id: m.id, title: m.title })))}>✦ Suggest names</button>
              <button id="file-named-hide-btn" data-testid="file-named-hide-btn" className="accessibility-banner-dismiss" type="button" aria-label="Hide" onClick={() => setFileNamesHidden(true)}>✕</button>
            </div>
          )}
          {!processing && batchItems && (() => {
            const counts = importBatchCounts(batchItems);
            return <div id="import-batch-card" data-testid="import-batch-card" className="meeting-processing-card" role="status" aria-live="polite">
              <div className="meeting-processing-body">
                <div className="meeting-processing-top-row">
                  <span className="meeting-processing-label">{importBatch?.running ? "Importing meetings…" : "Import finished"}</span>
                  <span className="meeting-processing-elapsed">{counts.done}/{counts.total}</span>
                  {importBatch?.running && <button id="import-batch-stop-btn" data-testid="import-batch-stop-btn" className="detail-tool-btn" type="button" onClick={requestImportStop}>Stop</button>}
                </div>
                {!importBatch?.running && <span className="meeting-processing-detail">
                  {[`${counts.done} imported`, counts.failed && `${counts.failed} failed`, counts.stopped && `${counts.stopped} not imported`].filter(Boolean).join(" · ")}
                </span>}
                {/* Each distinct reason once, not repeated under every row. */}
                {!importBatch?.running && counts.failed > 0 && (() => {
                  const reasons = importFailureReasons(batchItems);
                  return <ul className="import-batch-reasons" id="import-batch-reasons" data-testid="import-batch-reasons" role="alert">
                    {reasons.slice(0, 3).map(({ reason, count }) => <li key={reason} title={reason}>
                      {reasons.length > 1 || count < counts.failed ? <strong>{count} failed: </strong> : null}{reason}
                    </li>)}
                    {reasons.length > 3 && <li>…and {reasons.length - 3} other problems (hover a failed meeting to see why)</li>}
                  </ul>;
                })()}
                <ImportBatchList items={batchItems} percent={null} onOpen={openImportedMeeting} />
                {!importBatch?.running && <div className="bulk-names-footer">
                  {titleSuggestion.available && counts.done > 0 && <button id="import-batch-suggest-names-btn" data-testid="import-batch-suggest-names-btn" className="detail-tool-btn" type="button"
                    onClick={() => { setBulkNaming(batchItems.filter(i => i.status === "done" && i.meetingId != null).map(i => ({ id: i.meetingId!, title: meetings.find(m => m.id === i.meetingId)?.title ?? i.title }))); clearImportBatch(); }}>Suggest names</button>}
                  {counts.failed > 0 && <button id="import-batch-retry-btn" data-testid="import-batch-retry-btn" className="detail-tool-btn" type="button"
                    disabled={speechModelMissing} title={speechModelMissing ? "Download a speech model first" : "Open the import with the recordings that failed"}
                    onClick={retryFailedImports}>Retry {counts.failed} failed</button>}
                  <button id="import-batch-dismiss-btn" data-testid="import-batch-dismiss-btn" className="detail-tool-btn" type="button" onClick={() => { setProcessingError(null); dismissImportBatch(); }}
                    title={counts.failed ? "Close this and forget the recordings that failed (the files themselves are untouched)" : undefined}>Dismiss</button>
                </div>}
              </div>
            </div>;
          })()}
          {!processing && processingStopped && <div id="meeting-processing-stopped" data-testid="meeting-processing-stopped" className="meeting-processing-card" role="status">
            <div className="meeting-processing-body"><span>Meeting processing stopped</span><span className="meeting-processing-detail">Saved meetings and original recordings are unchanged.</span>
              {!!importPreview?.paragraphs.length && <button id="meetings-stopped-read-transcript-btn" data-testid="meetings-stopped-read-transcript-btn" className="detail-tool-btn" type="button" onClick={openImportPreview}>Read partial transcript</button>}
              <button id="meetings-stopped-dismiss-btn" data-testid="meetings-stopped-dismiss-btn" className="detail-tool-btn" type="button" onClick={() => setProcessingStopped(false)}>Dismiss</button>
            </div>
          </div>}
          {!processing && processingError && !batchItems && (
            <div id="meetings-processing-error" data-testid="meetings-processing-error" className="meeting-processing-card meeting-processing-card--error" role="alert">
              <span className="meeting-processing-dot meeting-processing-dot--error" aria-hidden="true" />
              <div className="meeting-processing-body">
                <span className="meeting-processing-label">{processingError.startsWith("Meeting saved") ? "Meeting saved" : "Meeting processing failed"}</span>
                <span className="meeting-processing-detail" title={processingError}>{processingError}</span>
                {!!importPreview?.paragraphs.length && <button id="meetings-error-read-transcript-btn" data-testid="meetings-error-read-transcript-btn" className="detail-tool-btn" type="button" onClick={openImportPreview}>Read partial transcript</button>}
              </div>
              <button
                id="meetings-dismiss-processing-error-btn"
                data-testid="meetings-dismiss-processing-error-btn"
                type="button"
                className="meeting-processing-dismiss"
                aria-label="Dismiss processing error"
                onClick={() => setProcessingError(null)}
              >
                <IconX size={12} />
              </button>
            </div>
          )}
          {loadingList && meetings.length === 0 ? (
            <div className="meeting-list-empty">Loading recorded meetings...</div>
          ) : meetings.length === 0 && processing ? null : meetings.length === 0 ? (
            <div className="meeting-list-empty">
              <IconVideo size={28} style={{ opacity: 0.3 }} />
              <p>{selectedPlatform !== "All" || searchQuery ? "No meetings match." : "No meetings yet."}</p>
              <span style={{ fontSize: "11px" }}>
                {selectedPlatform !== "All" || searchQuery
                  ? "Try clearing search or platform filters to see other calls."
                  : "When you record or finish calls, they will appear here with the full diarized transcript."}
              </span>
            </div>
          ) : groupByPlatform ? (
            Object.entries(groupedMeetings).map(([plat, groupList]) => {
              const meta = getPlatformMeta(plat);
              const isCollapsed = !!collapsedPlatforms[plat];

              return (
                <div key={plat} className="meeting-platform-group">
                  <div
                    className="meeting-platform-group-header"
                    onClick={() => toggleCollapsePlatform(plat)}
                  >
                    <div className="platform-group-title-wrap">
                      <span className="platform-group-chevron">
                        <IconChevronRight size={13} className={`platform-group-chevron-icon${isCollapsed ? "" : " platform-group-chevron-icon--open"}`} />
                      </span>
                      <span
                        className="platform-group-badge"
                        style={{
                          backgroundColor: meta.bg,
                          color: meta.color,
                          borderColor: meta.border,
                        }}
                      >
                        {meta.label}
                      </span>
                    </div>
                    <span className="platform-group-count">
                      {groupList.length} {groupList.length === 1 ? "call" : "calls"}
                    </span>
                  </div>

                  {!isCollapsed && (
                    <div className="platform-group-cards">
                      {groupList.map((m) => renderCard(m))}
                    </div>
                  )}
                </div>
              );
            })
          ) : (
            meetings.flatMap((m, position) => {
              const bucket = dayBucket(m.created_at);
              const showBucket = position === 0 || dayBucket(meetings[position - 1].created_at) !== bucket;
              return [
                showBucket ? <div key={`bucket-${bucket}-${m.id}`} className="meeting-date-header">{bucket}</div> : null,
                renderCard(m),
              ];
            })
          )}
          {meetings.length >= historyPages * 100 && <button id="meetings-load-more-btn" data-testid="meetings-load-more-btn" type="button" className="meeting-load-more" disabled={loadingList} onClick={() => setHistoryPages(pages => pages + 1)}>{loadingList ? "Loading…" : "Load more meetings"}</button>}
        </div>

        <MeetingHistoryControls count={platformCounts.reduce((sum, platform) => sum + platform.count, 0)} onSelect={selectMeeting} />
        </aside>

        {/* Right Column: Selected Meeting Deep-Dive Detail View */}
        <div className="meeting-detail-card"
          onPointerDown={() => { manualScrollUntil.current = Date.now() + 5000; scrolledBlock.current = -1; }}
          onWheel={() => { manualScrollUntil.current = Date.now() + 5000; scrolledBlock.current = -1; }}
          onTouchMove={() => { manualScrollUntil.current = Date.now() + 5000; scrolledBlock.current = -1; }}
          onKeyDown={e => { if (["PageUp", "PageDown", "ArrowUp", "ArrowDown", "Home", "End"].includes(e.key)) { manualScrollUntil.current = Date.now() + 5000; scrolledBlock.current = -1; } }} key={selectedMeeting?.id ?? "none"}>
          {showImportPreview && importPreview ? (
            <>
              <div className="detail-header meeting-draft-header">
                <button id="meetings-draft-back-btn" data-testid="meetings-draft-back-btn" className="detail-tool-btn" type="button" onClick={() => { previewOpenRef.current = false; setShowImportPreview(false); }}>Back to meetings</button>
                <h3>{importPreview.title}</h3>
                <div className="meeting-transcription-model">Transcribed with <strong>{MODELS.find(model => model.id === importPreview.model_id)?.name || importPreview.model_id || "Selected speech model"}</strong></div>
                <p id="meetings-draft-status" data-testid="meetings-draft-status" role="status">{processingStopped ? "Partial draft · stopped · not saved" : processingError?.startsWith("Meeting saved") ? "Saved · some recorded audio is missing" : processingError ? "Partial draft · processing failed · not saved" : "Draft transcript · speaker labels pending"}</p>
                <p>{Math.round(importPreview.completed_ms / 1000)} / {Math.round(importPreview.total_ms / 1000)} seconds transcribed</p>
              </div>
              <div className="meeting-detail-scroll" data-testid="meeting-import-preview">
                {importPreview.paragraphs.map((paragraph, index) => <div className="meeting-draft-passage" key={`${paragraph.start_ms}-${index}`}>
                  <span>{Math.floor(paragraph.start_ms / 60000)}:{String(Math.floor(paragraph.start_ms / 1000) % 60).padStart(2, "0")}</span>
                  <p>{paragraph.text}</p>
                </div>)}
              </div>
            </>
          ) : loadingDetail ? (
            <div className="meeting-detail-empty">Loading meeting transcript...</div>
          ) : !selectedMeeting && isRecordingCall ? (
            <>
              <div className="detail-top-row">
                <button id="meetings-live-back-btn" data-testid="meetings-live-back-btn" type="button" className="detail-back-btn"
                  onClick={closeLive} title="Back to all meetings">
                  <IconChevronDown style={{ transform: "rotate(90deg)" }} size={13} />
                  <span>Meetings</span>
                </button>
              </div>
              <LiveMeetingTranscript variant="pane" />
            </>
          ) : !selectedMeeting ? (
            <div className="meeting-detail-empty">
              <IconVideo size={36} style={{ opacity: 0.2 }} />
              <h4>Select a meeting to view transcript</h4>
              <p style={{ fontSize: "12px", maxWidth: "260px" }}>
                Review the full speaker-diarized transcript, listen to call audio, and compare speaker previews.
              </p>
            </div>
          ) : (
            <>
              {/* Outside the scroller so a small window always shows the way back. */}
              <div className="detail-top-row">
                <button
                  id="meetings-detail-back-btn"
                  data-testid="meetings-detail-back-btn"
                  type="button"
                  className="detail-back-btn"
                  onClick={() => {
                    listChosen.current = true;
                    selectMeeting(null);
                  }}
                  title="Back to all meetings"
                >
                  <IconChevronDown style={{ transform: "rotate(90deg)" }} size={13} />
                  <span>Meetings</span>
                </button>
              </div>
              <div className="meeting-detail-scroll" ref={transcriptScroll}>
              {/* Header */}
              <div className="detail-header">
                <div className="detail-title-row">
                  <input
                    aria-label="Meeting title"
                    id="meetings-detail-title-input"
                    data-testid="meetings-detail-title-input"
                    type="text"
                    className={`detail-title-input${titleJustSet ? " detail-title-input--updated" : ""}`}
                    value={editingTitle}
                    onChange={(e) => { titleDraft.current = e.target.value; setEditingTitle(e.target.value); }}
                    onBlur={() => { if (titleEditCancelled.current) { titleEditCancelled.current = false; return; } void handleSaveTitle(); }}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") void handleSaveTitle();
                      // Escape puts the saved title back instead of saving what was typed.
                      if (e.key === "Escape") {
                        e.preventDefault();
                        titleDraft.current = null;
                        setEditingTitle(selectedMeeting.title);
                        titleEditCancelled.current = true;
                        e.currentTarget.blur();
                      }
                    }}
                    title="Click to rename meeting title"
                  />

                  <div className="detail-actions-toolbar">
                    {titleSuggestion.available && (
                      <button
                        id="meetings-suggest-title-btn"
                        data-testid="meetings-suggest-title-btn"
                        type="button"
                        className="detail-tool-btn"
                        disabled={titleSuggestion.suggestion.status === "busy" || isRecording || importBlocked}
                        onClick={() => void titleSuggestion.suggest()}
                        title="Let NuExtract suggest a name from the transcript"
                      >
                        <IconEdit size={13} aria-hidden="true" />
                        <span>{titleSuggestion.suggestion.status === "busy" ? "Naming…" : "Suggest name"}</span>
                      </button>
                    )}
                    <button
                      id="meetings-copy-transcript-btn"
                      data-testid="meetings-copy-transcript-btn"
                      type="button"
                      className="detail-tool-btn"
                      onClick={() => void handleCopyTranscript()}
                      title="Copy full meeting transcript to clipboard"
                    >
                      <span className="copy-swap-icon" key={copiedTranscript ? "done" : "copy"}>{copiedTranscript ? <IconCheck size={12} /> : <IconCopy size={12} />}</span>
                      <span>{copiedTranscript ? "Copied" : "Copy Transcript"}</span>
                    </button>

                    <button
                      id="meetings-export-markdown-btn"
                      data-testid="meetings-export-markdown-btn"
                      type="button"
                      className="detail-tool-btn"
                      onClick={() => handleExport("markdown")}
                      title="Export transcript as Markdown"
                    >
                      {exportedNotes ? <IconCheck size={12} /> : <IconDownloadFile size={13} />}
                      <span>{exportedNotes ? "Exported" : "Export"}</span>
                    </button>
                    <div className="meeting-more">
                      <button ref={moreAnchorRef} id="meetings-more-btn" data-testid="meetings-more-btn" type="button" className="detail-tool-btn meeting-more-btn"
                        aria-haspopup="menu" aria-expanded={moreOpen} aria-label="More meeting actions" onClick={() => { setMorePoint(null); setMenuTargetId(null); setMenuPage("main"); menuMeetingRef.current = selectedMeetingId; setMoreOpen(open => !open); }}>⋯</button>
                    </div>
                  </div>
                </div>
                {suggestionPresence.render && (
                  <div className={`meeting-title-suggestion-wrap${suggestionPresence.leaving ? " is-leaving" : ""}`}>
                  <div className="meeting-title-suggestion" id="meeting-title-suggestion" data-testid="meeting-title-suggestion" role="status">
                    <div className="meeting-title-suggestion-body" key={shownSuggestion.status}>
                    {shownSuggestion.status === "busy" ? <>
                      <span className="meeting-title-suggestion-label is-busy">Reading the transcript for a name…</span>
                      <button type="button" className="meeting-title-suggestion-link" id="meeting-title-suggestion-cancel" data-testid="meeting-title-suggestion-cancel" onClick={titleSuggestion.cancel}>Cancel</button>
                    </> : shownSuggestion.status === "ready" ? <>
                      <span className="meeting-title-suggestion-label">Suggested</span>
                      <strong className="meeting-title-suggestion-name">{shownSuggestion.status === "ready" ? shownSuggestion.title : ""}</strong>
                      <button type="button" className="meeting-title-suggestion-use" id="meeting-title-suggestion-use" data-testid="meeting-title-suggestion-use"
                        onClick={() => { const s = titleSuggestion.suggestion; if (s.status === "ready") { void handleSaveTitle(s.title); setTitleJustSet(true); titleSuggestion.dismiss(); } }}>Use</button>
                      <button type="button" className="meeting-title-suggestion-link" id="meeting-title-suggestion-retry" data-testid="meeting-title-suggestion-retry" onClick={() => void titleSuggestion.suggest()}>Try again</button>
                      <button type="button" className="meeting-title-suggestion-link" id="meeting-title-suggestion-dismiss" data-testid="meeting-title-suggestion-dismiss" onClick={titleSuggestion.dismiss}>Dismiss</button>
                    </> : <>
                      <span className="meeting-title-suggestion-error">{shownSuggestion.status === "error" ? shownSuggestion.message : ""}</span>
                      <button type="button" className="meeting-title-suggestion-link" id="meeting-title-suggestion-close" data-testid="meeting-title-suggestion-close" onClick={titleSuggestion.dismiss}>Dismiss</button>
                    </>}
                    </div>
                  </div>
                  </div>
                )}
                {toolbarError && (
                  <p id="meetings-toolbar-error" data-testid="meetings-toolbar-error" className="detail-toolbar-error" role="alert">
                    {toolbarError}
                  </p>
                )}

                {/* One line of facts: where, when, how long, who, and with which model. */}
                <div className="detail-meta-row">
                  <span className="detail-meta-item detail-meta-platform" style={{ "--platform": getPlatformMeta(selectedMeeting.platform).color } as React.CSSProperties}>
                    <i aria-hidden="true" />
                    {selectedMeeting.url ? (
                      <a
                        href={selectedMeeting.url}
                        target="_blank"
                        rel="noopener noreferrer"
                        className="detail-platform-url-link"
                        title={selectedMeeting.url}
                      >
                        {getPlatformMeta(selectedMeeting.platform).label}
                        <IconExternalLink size={11} />
                      </a>
                    ) : getPlatformMeta(selectedMeeting.platform).label}
                  </span>
                  <span className="detail-meta-item">{new Date(selectedMeeting.created_at).toLocaleDateString(undefined, { month: "short", day: "numeric" })}, {new Date(selectedMeeting.created_at).toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" })}</span>
                  <span className="detail-meta-item">{formatDurationMs(selectedMeeting.duration_ms)}</span>
                  <DeviceChip origin={selectedMeeting.origin_device} className="detail-meta-item" />
                  <span className="detail-meta-item">
                    {selectedMeeting.speaker_count} {selectedMeeting.speaker_count === 1 ? "speaker" : "speakers"}
                  </span>
                  {(() => {
                    // The family name is enough here; the full model name is in the tooltip.
                    const full = MODELS.find(model => model.id === selectedMeeting.transcription_model)?.name || selectedMeeting.transcription_model;
                    return full ? (
                      <span className="detail-meta-item meeting-transcription-model" data-testid="meeting-transcription-model" title={`Transcribed with ${full}`}>
                        {engineShortName(selectedMeeting.transcription_model) ?? full}
                      </span>
                    ) : null;
                  })()}
                  <MeetingTags key={`tags-${selectedMeeting.id}`} meetingId={selectedMeeting.id} onChanged={() => { void loadMeetings(); }} />
                </div>
                {meetingSpeakers.filter(person => person.speaker_id !== "background").length > 1 && speakerStats.size > 0 && (
                  <button id="meeting-talkshare" data-testid="meeting-talkshare" type="button" className="meeting-talkshare" onClick={() => setDetailView("speakers")}
                    aria-label="Talk time by speaker. Open speakers.">
                    <span className="meeting-talkshare-bar" aria-hidden="true">
                      {meetingSpeakers.filter(person => person.speaker_id !== "background").map(person => {
                        const stat = speakerStats.get(person.speaker_id);
                        return stat && stat.share > 0 ? <span key={person.speaker_id} data-tone={stat.tone} style={{ flexGrow: stat.share }} title={`${who(person.speaker_name)} · ${Math.round(stat.share * 100)}%`} /> : null;
                      })}
                    </span>
                    <span className="meeting-talkshare-legend">
                      {meetingSpeakers.filter(person => person.speaker_id !== "background").slice(0, 4).map(person => {
                        const stat = speakerStats.get(person.speaker_id);
                        return <span key={person.speaker_id} data-tone={stat?.tone ?? 0}><i />{who(person.speaker_name)} {Math.round((stat?.share ?? 0) * 100)}%</span>;
                      })}
                    </span>
                  </button>
                )}
              </div>

              {/* Recording file gone: say so; the transcript below is complete. */}
              {(selectedMeeting.audio_missing || audioFailed || (selectedMeeting.clips_missing ?? 0) > 0) && (
                <div id="meeting-audio-missing" data-testid="meeting-audio-missing" className="meeting-audio-missing" role="status">
                  {(selectedMeeting.audio_missing || audioFailed)
                    ? "Audio file missing — the recording was deleted or moved. The transcript is complete."
                    : `${selectedMeeting.clips_missing} speaker clip${selectedMeeting.clips_missing === 1 ? " is" : "s are"} missing — the transcript is complete.`}
                </div>
              )}

              <div ref={detailTabsRef} id="meetings-detail-tablist" data-testid="meetings-detail-tablist" className={`meeting-detail-tabs${tabIndicator.ready ? " meeting-detail-tabs--sliding" : ""}`} role="tablist" aria-label="Meeting view" onKeyDown={e => {
                if (!["ArrowLeft", "ArrowRight", "Home", "End"].includes(e.key)) return;
                e.preventDefault();
                const views = ["summary", "transcript", "speakers"] as const;
                const current = Math.max(0, views.indexOf(detailView as typeof views[number]));
                const next = e.key === "Home" ? 0 : e.key === "End" ? 2 : (current + (e.key === "ArrowRight" ? 1 : 2)) % 3;
                showDetailView(views[next]);
                if (typeof document !== "undefined") document.getElementById(`meetings-tab-${views[next]}`)?.focus();
              }}>
                <span className="meeting-tab-indicator" aria-hidden="true" style={{ transform: `translateX(${tabIndicator.left}px)`, width: tabIndicator.width, opacity: tabIndicator.ready && detailView !== "tools" ? 1 : 0 }} />
                {(["summary", "transcript", "speakers"] as const).map(view => <button type="button" role="tab" key={view} id={`meetings-tab-${view}`} data-testid={`meetings-tab-${view}`} aria-controls={`meetings-panel-${view}`} aria-selected={detailView === view} tabIndex={detailView === view || (detailView === "tools" && view === "summary") ? 0 : -1} onClick={() => showDetailView(view)}>
                  {view === "summary" ? "Summary" : view === "transcript" ? "Transcript" : `Speakers · ${meetingSpeakers.filter(person => person.speaker_id !== "background").length}`}
                </button>)}
                {detailView === "transcript" && blocks.length > 0 && (
                  <label className="meeting-transcript-search">
                    <IconSearch size={13} />
                    <input id="meetings-transcript-search" data-testid="meetings-transcript-search" type="search" aria-label="Search this transcript" placeholder="Search transcript"
                      value={transcriptQuery} onChange={e => setTranscriptQuery(e.target.value)}
                      onKeyDown={e => { if (e.key === "Escape") setTranscriptQuery(""); }} />
                    {transcriptQuery.trim() && <span aria-live="polite">{visibleBlocks.length} of {blocks.length}</span>}
                  </label>
                )}
                {detailView === "transcript" && backgroundBlockCount > 0 && (
                  <button id="meetings-toggle-background" data-testid="meetings-toggle-background" type="button" className="meeting-background-toggle"
                    aria-pressed={hideBackground} onClick={toggleHideBackground}
                    title={hideBackground ? "Show what was filed under Background noise" : "Hide what was filed under Background noise"}>
                    {hideBackground ? `${backgroundBlockCount} background ${backgroundBlockCount === 1 ? "passage" : "passages"} hidden · Show` : "Hide background"}
                  </button>
                )}
              </div>
              {/* Diarized Conversation Turns */}
              <section id="meetings-panel-summary" data-testid="meetings-panel-summary" className="meeting-summary-panel" role="tabpanel" aria-labelledby="meetings-tab-summary" hidden={detailView !== "summary"}>
                <div className="meeting-summary-heading-row">
                  <h3 className="meeting-summary-heading">Summary</h3>
                  {summarySuggestion.available && (
                    <button type="button" className="meeting-action-draft-link meeting-summary-write" id="meetings-write-summary-btn" data-testid="meetings-write-summary-btn"
                      disabled={summarySuggestion.suggestion.status === "busy" || isRecording || importBlocked} onClick={() => void summarySuggestion.suggest()}>
                      {summarySuggestion.suggestion.status === "busy" ? "Writing…" : selectedMeeting.summary.length ? "Rewrite with NuExtract" : "Write with NuExtract"}
                    </button>
                  )}
                </div>
                {summaryPresence.render && (
                  <div className={`meeting-title-suggestion-wrap${summaryPresence.leaving ? " is-leaving" : ""}`}>
                    <div className="meeting-title-suggestion meeting-summary-suggestion" id="meeting-summary-suggestion" data-testid="meeting-summary-suggestion" role="status">
                      <div className="meeting-title-suggestion-body meeting-summary-suggestion-body" key={shownSummary.status}>
                        {shownSummary.status === "busy" ? <>
                          <span className="meeting-title-suggestion-label is-busy">Reading the whole meeting…</span>
                          <button type="button" className="meeting-title-suggestion-link" id="meeting-summary-cancel" data-testid="meeting-summary-cancel" onClick={summarySuggestion.cancel}>Cancel</button>
                        </> : shownSummary.status === "ready" ? <>
                          <ul className="meeting-summary-list meeting-summary-proposed">{shownSummary.value.map((point, i) => <li key={i}>{point}</li>)}</ul>
                          <div className="meeting-summary-suggestion-actions">
                            <button type="button" className="meeting-title-suggestion-use" id="meeting-summary-use" data-testid="meeting-summary-use" disabled={summarySaving}
                              onClick={() => void applySummary(shownSummary.value)}>{summarySaving ? "Saving…" : selectedMeeting.summary.length ? "Replace summary" : "Use summary"}</button>
                            <button type="button" className="meeting-title-suggestion-link" id="meeting-summary-retry" data-testid="meeting-summary-retry" onClick={() => void summarySuggestion.suggest()}>Try again</button>
                            <button type="button" className="meeting-title-suggestion-link" id="meeting-summary-dismiss" data-testid="meeting-summary-dismiss" onClick={summarySuggestion.dismiss}>Dismiss</button>
                          </div>
                        </> : shownSummary.status === "error" ? <>
                          <div className="meeting-suggestion-error-row" role="alert">
                            <span className="meeting-title-suggestion-error" title={shownSummary.message}>{shownSummary.message}</span>
                            <button type="button" className="meeting-title-suggestion-link" id="meeting-summary-close" data-testid="meeting-summary-close" onClick={summarySuggestion.dismiss}>Dismiss</button>
                          </div>
                        </> : null}
                      </div>
                    </div>
                  </div>
                )}
                {selectedMeeting.summary.length > 0 ? (
                  <ul className="meeting-summary-list">{selectedMeeting.summary.map((point, i) => <li key={i}>{point}</li>)}</ul>
                ) : <p className="meeting-summary-empty">No summary was made for this meeting. The full conversation is in Transcript.</p>}
                <MeetingActionDrafts key={`action-drafts-${selectedMeeting.id}`} meetingId={selectedMeeting.id} useGpu={useGpu}
                  heading={<>Action items{actionItems.length > 0 && <span> · {actionItems.filter(item => item.status === "done").length} of {actionItems.length} done</span>}</>}
                  blocked={isRecording || importBlocked || speakerBusy} onOpenModels={onOpenActionModelSettings ?? onOpenModelSettings}
                  canPlay={!!selectedMeeting.audio_path && !selectedMeeting.audio_missing && !audioFailed}
                  unnamed={unnamedSpeakers(selectedMeeting.turns)} onNameSpeakers={renameSpeakers}
                  onOpenSpeakerNaming={() => setSpeakerNaming({ onlyUnnamed: true })}
                  onSeek={ms => {setDetailView("transcript"); handleToggleFullAudio(ms/1000, true);}}
                  onAccept={async drafts => {
                    const meetingId = selectedMeeting.id;
                    if (actionSaving.current) throw new Error("An action item is still being saved. Try again in a moment.");
                    actionSaving.current = true;
                    try {
                      const next = mergeActionDrafts(actionItems, drafts);
                      await invoke("save_meeting_action_items", {meetingId, expectedActionItems:actionItems, actionItems:next});
                      if (selectedMeetingIdRef.current === meetingId) {
                        setActionItems(next);
                        setSelectedMeeting(current => current?.id === meetingId ? {...current,action_items:next} : current);
                      }
                    } finally {actionSaving.current = false;}
                  }}/>
                {actionError && <p id="meetings-panel-p-3" data-testid="meetings-panel-p-3" className="detail-toolbar-error" role="alert">{actionError}</p>}
                {actionItems.length > 0 ? (
                  <ul className="meeting-action-list">
                    {actionItems.map((item, i) => (
                      <li key={item.id || i} className={item.status === "done" ? "is-done" : undefined}>
                        <label>
                          <input aria-label={`Mark action item complete: ${item.task}`} type="checkbox" id={`meetings-action-${item.id || i}`} data-testid={`meetings-action-${item.id || i}`}
                            checked={item.status === "done"} onChange={() => void toggleActionItem(i)} />
                          <span>{item.assignee && item.assignee !== "Unassigned" && <strong>{who(item.assignee)} — </strong>}{item.task}
                            {item.evidence?.deadline && <small className="meeting-action-timing"> · {item.evidence.deadline}</small>}
                          </span>
                        </label>
                        {item.evidence && <details className="meeting-action-source"><summary>{item.evidence.needs_review ? "Previous source · Needs review" : `Source · ${item.evidence.kind}`}</summary><blockquote>{item.evidence.quote}</blockquote>
                          <button id={`meetings-panel-button-4-${item.id}`} data-testid={`meetings-panel-button-4-${item.id}`} type="button" className="turn-clip-btn" disabled={item.evidence.needs_review || !selectedMeeting.audio_path || !!selectedMeeting.audio_missing || audioFailed}
                            onClick={() => {setDetailView("transcript");handleToggleFullAudio(item.evidence!.start_ms/1000,true);}}>Listen to source</button></details>}
                      </li>
                    ))}
                  </ul>
                ) : <p className="meeting-summary-empty">No action items yet.</p>}
                <MeetingBookmarks key={`bookmarks-${selectedMeeting.id}`} meetingId={selectedMeeting.id} currentMs={audioCurrentTime*1000} canPlay={!!selectedMeeting.audio_path && !selectedMeeting.audio_missing && !audioFailed} onSeek={ms=>handleToggleFullAudio(ms/1000,true)} onMarksChange={setBookmarkMarks}/>
              </section>
              <section id="meetings-panel-transcript" data-testid="meetings-panel-transcript" className="detail-turns-section" role="tabpanel" aria-labelledby="meetings-tab-transcript" hidden={detailView !== "transcript"}>
                <AlignMeetingTiming key={`align-${selectedMeeting.id}`} meetingId={selectedMeeting.id}
                  blocked={isRecording || importBlocked || speakerBusy || !selectedMeeting.audio_path || !!selectedMeeting.audio_missing}
                  hasTimings={!!selectedMeeting.word_timings?.length}
                  onComplete={() => { if (selectedMeetingIdRef.current === selectedMeeting.id) void loadMeetingDetail(selectedMeeting.id); }} />
                {detailView === "transcript" && <>
                <MeetingVideo key={`video-${selectedMeeting.id}`} meetingId={selectedMeeting.id}
                  sources={selectedMeeting.recording_sources ?? []} currentMs={audioCurrentTime * 1000}
                  playing={isPlayingAudio && isVisible && detailView === "transcript"} playbackRate={playbackSpeed} seekVersion={videoSeekVersion} />

                {blocks.length>0 && (() => {
                  const audioUnavailable = !selectedMeeting.audio_path || !!selectedMeeting.audio_missing || audioFailed;
                  const lo = excerptRange ? Math.min(...excerptRange) : -1, hi = excerptRange ? Math.max(...excerptRange) : -1;
                  const count = excerptRange ? hi - lo + 1 : 0;
                  const status = !excerptRange
                    ? "Pick the first passage, then the last."
                    : count === 1
                      ? `1 passage · ${formatSeconds(blocks[lo].start_ms/1000)} — pick the last one to extend`
                      : `${count} passages · ${formatSeconds(blocks[lo].start_ms/1000)}–${formatSeconds(blocks[hi].end_ms/1000)}`;
                  return (
                    <div className={`excerpt-toolbar${excerptMode ? " excerpt-toolbar--active" : ""}`}>
                      <button id="excerpt-select" data-testid="excerpt-select" type="button" className="excerpt-toggle" aria-pressed={excerptMode} onClick={()=>{setExcerptMode(!excerptMode);setExcerptRange(null);}}>
                        {excerptMode ? <><IconX size={11} /> Cancel</> : <><IconDownloadFile size={12} /> Select excerpt</>}
                      </button>
                      {excerptMode && <span id="meetings-panel-span-5" data-testid="meetings-panel-span-5" className="excerpt-status" role="status">{status}{audioUnavailable && <span className="excerpt-note"> · Export needs this meeting's recording, which is unavailable.</span>}</span>}
                      {(clipJob||clipSaved) && <span className="clip-status" role="status" id="clip-status" data-testid="clip-status">
                        {clipJob ? <>
                          <span className="clip-status-text">{clipJob.kind==="video" ? `Making video clip… ${Math.round(clipJob.progress*100)}%` : "Saving audio clip…"}</span>
                          {clipJob.kind==="video" && <span className="clip-status-bar" aria-hidden="true"><span style={{width:`${Math.round(clipJob.progress*100)}%`}} /></span>}
                          {clipJob.kind==="video" && <button type="button" id="clip-cancel" data-testid="clip-cancel" onClick={()=>clipAbort.current?.abort()}>Cancel</button>}
                        </> : clipSaved && <>
                          <IconCheck size={12} aria-hidden="true" /><span className="clip-status-text">Saved {clipSaved.name}</span>
                          <button type="button" id="clip-reveal" data-testid="clip-reveal" onClick={()=>void invoke("reveal_file_source",{path:clipSaved.path}).catch(err=>setToolbarError(`Couldn't show the clip: ${err}`))}>Show in folder</button>
                          <button type="button" id="clip-dismiss" data-testid="clip-dismiss" aria-label="Dismiss" onClick={()=>setClipSaved(null)}><IconX size={11} /></button>
                        </>}
                      </span>}
                      {excerptMode && <button id="excerpt-export" data-testid="excerpt-export" type="button" className="excerpt-export" disabled={!excerptRange||exportingExcerpt||audioUnavailable} onClick={()=>void exportSelectedExcerpt()}>{exportingExcerpt ? "Exporting…" : "Export .zip"}</button>}
                    </div>
                  );
                })()}
                <div className="turns-conversation-flow">
                  {transcriptQuery.trim() && visibleBlocks.length === 0 && (
                    <p id="meetings-transcript-nomatch" data-testid="meetings-transcript-nomatch" className="meeting-transcript-nomatch" role="status">No passage mentions “{transcriptQuery.trim()}”.</p>
                  )}
                  {visibleBlocks.map(({ block: t, index: idx }, visibleIndex) => {
                    const previousBlock = visibleBlocks[visibleIndex - 1]?.block;
                    const silenceBefore = !transcriptQuery.trim() && !!previousBlock && t.start_ms - previousBlock.end_ms >= 1400;
                    const inSilence = silenceBefore && audioCurrentTime * 1000 >= previousBlock.end_ms && audioCurrentTime * 1000 < t.start_ms;
                    return <TranscriptPassage key={idx} block={t} index={idx} youName={myName}
                      words={blockWords[idx] ?? NO_WORDS} labels={blockLabels[idx]}
                      activeWord={idx === activeBlock ? activeWord : null}
                      spoken={spokenAt(t.intervals, audioCurrentTime)} tone={toneOf(t.speaker_id)}
                      silenceBefore={silenceBefore}
                      silenceCountdown={inSilence ? Math.max(0, Math.ceil(t.start_ms / 1000 - audioCurrentTime)) : null}
                      canPlay={passageAudio} copied={copiedTurn === idx}
                      excerptMode={excerptMode} excerptSelected={!!excerptRange && idx >= Math.min(...excerptRange) && idx <= Math.max(...excerptRange)}
                      speakerBusy={speakerBusy} assign={assignBlock === idx ? assignForm : null} actions={passageActions} />;
                  })}
                </div>
                </>}
              </section>
              <section id="meetings-panel-speakers" data-testid="meetings-panel-speakers" className="meeting-speakers-panel" role="tabpanel" aria-labelledby="meetings-tab-speakers" hidden={detailView !== "speakers"}>
                <div className="meeting-panel-intro"><p>Play a sample, rename a speaker, or merge voices that belong to the same person.</p>
                  {namingCandidates(selectedMeeting.turns, false).length > 0 && (
                    <button id="meetings-name-speakers-btn" data-testid="meetings-name-speakers-btn" type="button" className="turn-clip-btn" disabled={speakerBusy}
                      onClick={() => setSpeakerNaming({ onlyUnnamed: false })}>Name speakers</button>
                  )}
                </div>
              {/* "Speaker 2 sounds like Dana — is it?" */}
              <SpeakerSuggestions
                meetingId={selectedMeeting.id}
                onLabelled={() => { loadMeetingDetail(selectedMeeting.id); loadMeetings(); }}
              />

                {selectedMeeting.merges?.[0] && (
                  <button id="meetings-undo-merge-btn" data-testid="meetings-undo-merge-btn" type="button" className="turn-clip-btn" disabled={speakerBusy}
                    onClick={() => changeSpeakers("undo_meeting_speaker_merge", { mergeId: selectedMeeting.merges![0].id })}>
                    Undo merge: {selectedMeeting.merges[0].from_speaker_name} → {selectedMeeting.merges[0].into_speaker_name}
                  </button>
                )}

                <div className="meeting-speaker-cards">
                  {meetingSpeakers.map((person, idx) => {
                    const t = selectedMeeting.turns.find(turn => turn.speaker_id === person.speaker_id && turn.snippet_path) ?? person;
                    const isYou = t.channel === 0;
                    const isSnippetPlaying = playingSnippetSpeakerId === `${t.speaker_id}:${t.snippet_path ?? ""}`;
                    const isRenaming = renamingSpeakerId === t.speaker_id;
                    const stat = speakerStats.get(t.speaker_id);
                    const isBackground = t.speaker_id === "background";
                    return <article className={`meeting-speaker-card${isBackground ? " meeting-speaker-card--background" : ""}`} key={t.speaker_id} data-tone={stat?.tone ?? 0}>
                      {isBackground && <p className="meeting-speaker-background-note" data-testid="speaker-background-note">Background noise: not a person in the meeting. These lines are hidden from the transcript by default and left out of action items.</p>}
                      <div className="meeting-speaker-card-heading"><div className="turn-speaker-avatar">{isYou && !myName ? "YOU" : speakerInitials(who(t.speaker_name))}</div>
                            {isRenaming ? (
                              <input
                                id={`meetings-speaker-rename-input-${idx}`}
                                data-testid={`meetings-speaker-rename-input-${idx}`}
                                type="text"

                                aria-label="Speaker name (Enter to save, Escape to cancel)"
                                value={speakerNewName}
                                onChange={(e) => setSpeakerNewName(e.target.value)}
                                onKeyDown={(e) => {
                                  if (e.key === "Enter") handleRenameSpeaker(t.speaker_id);
                                  if (e.key === "Escape") setRenamingSpeakerId(null);
                                }}
                                autoFocus
                              />
                            ) : (
                              <strong className="turn-speaker-name">{who(t.speaker_name)}</strong>
                            )}


                        {isRenaming && (
                          <label className="meeting-speaker-oneoff" htmlFor={`meetings-speaker-oneoff-${idx}`}>
                            <input type="checkbox" id={`meetings-speaker-oneoff-${idx}`} data-testid={`meetings-speaker-oneoff-${idx}`}
                              checked={speakerOneOff} onChange={e => setSpeakerOneOff(e.target.checked)} />
                            <span>One-off: this meeting only, don't remember their voice</span>
                          </label>
                        )}
                        <span>{selectedMeeting.turns.filter(turn => turn.speaker_id === t.speaker_id).length} segments{stat ? ` · ${formatDurationMs(stat.talkMs)}` : ""}</span>
                      </div>
                      {stat && <div className="meeting-speaker-share" aria-label={`${Math.round(stat.share * 100)}% of talk time`}><span style={{ width: `${Math.max(2, stat.share * 100)}%` }} /></div>}
                          <div className="meeting-speaker-card-actions">
                            {!isYou && t.snippet_path && (
                              <button
                                id={`meetings-play-snippet-btn-${idx}`}
                                data-testid={`meetings-play-snippet-btn-${idx}`}
                                type="button"
                                className={`turn-clip-btn ${
                                  isSnippetPlaying ? "playing" : ""
                                }`}
                                onClick={() => handlePlaySnippet(t.speaker_id, t.snippet_path)}
                                title="Play a 3-second speaker preview; overlapping voices may also be audible"
                              >
                                {isSnippetPlaying ? (
                                  <IconStop size={11} />
                                ) : (
                                  <IconPlay size={11} />
                                )}
                                <span>{isSnippetPlaying ? "Stop sample" : "Play sample"}</span>
                              </button>
                            )}


                            {!isYou && t.speaker_id !== "background" && <button id={`meetings-compare-samples-${t.speaker_id}`} data-testid={`meetings-compare-samples-${t.speaker_id}`} type="button" className="turn-clip-btn" aria-label={`Compare voice samples for ${t.speaker_name}`}
                              onClick={() => { stopSnippetAudio(); stopFullAudio(); setPreviewSpeaker({ id: t.speaker_id, name: t.speaker_name, path: t.snippet_path }); }}>Compare samples</button>}

                            <select id={`meetings-merge-select-${t.speaker_id}`} data-testid={`meetings-merge-select-${t.speaker_id}`} aria-label={`Merge ${t.speaker_name} into`} className="turn-merge-select"
                              value="" disabled={speakerBusy}
                              onChange={e => { if (e.target.value) void changeSpeakers("merge_meeting_speakers", { fromSpeakerId: t.speaker_id, intoSpeakerId: e.target.value }); }}>
                              <option value="">Merge into…</option>
                              {t.speaker_id !== "background" && <option value="background">Background noise</option>}
                              {meetingSpeakers
                                .filter(other => other.speaker_id !== t.speaker_id && other.speaker_id !== "background")
                                .map(other => <option key={other.speaker_id} value={other.speaker_id}>{other.speaker_name}</option>)}
                            </select>

                            {!isYou && t.speaker_id !== "background" && (
                              <button
                                id={`meetings-rename-speaker-btn-${idx}`}
                                data-testid={`meetings-rename-speaker-btn-${idx}`}
                                type="button"
                                className="turn-clip-btn"
                                onClick={() => {
                                  if (isRenaming) {
                                    handleRenameSpeaker(t.speaker_id);
                                  } else {
                                    setRenamingSpeakerId(t.speaker_id);
                                    setSpeakerNewName(t.speaker_name);
                                    setSpeakerOneOff(false);
                                  }
                                }}
                                title="Rename speaker"
                              >
                                {isRenaming ? <IconCheck size={11} /> : <IconEdit size={11} />}<span>{isRenaming ? "Save name" : "Rename"}</span>
                              </button>
                            )}

                          </div>
                    </article>;
                  })}
                </div>
              </section>
              <MeetingToolsTab meeting={selectedMeeting} hidden={detailView !== "tools"}
                onBack={() => setDetailView("summary")}
                onDelete={() => openDeleteDialog()}
                speechModels={speechModels} meetingModelId={meetingModelId} recommendedModelId={recommendedModelId} onChooseModel={chooseMeetingModel}
                busy={speakerBusy} blocked={importBlocked || isRecording} speakerHint={speakerHint} onSpeakerHint={setSpeakerHint}
                confirmRerun={confirmRerun} onConfirmRerun={setConfirmRerun}
                onRerun={command => void changeSpeakers(command, { expectedSpeakers: speakerHint ? Number(speakerHint) : null, modelId: meetingModelId, useGpu })}
                canPlay={!audioFailed} onPlayFrom={seconds => handleToggleFullAudio(seconds, true)}
                positionMs={Math.round(audioCurrentTime * 1000)} onTrim={trimMeeting} />
              </div>
              {/* Audio Scrubber Bar (if recording audio exists) */}
              {selectedMeeting.audio_path && !selectedMeeting.audio_missing && !audioFailed && (
                <MeetingAudioDock playing={isPlayingAudio} currentTime={audioCurrentTime} duration={audioDuration}
                  meetingDurationMs={selectedMeeting.duration_ms} bookmarkMarks={bookmarkMarks} volume={playbackVolume} speed={playbackSpeed}
                  onToggle={() => handleToggleFullAudio()} onScrub={handleScrubAudio} onVolume={handleVolumeChange} onCycleSpeed={handleCycleSpeed} />
              )}

            </>
          )}
        </div>
      </div>

      {/* One meeting menu for the ⋯ button (the open meeting) and right-click on a list row (that meeting). */}
      <Menu anchorRef={menuTargetId === null ? moreAnchorRef : undefined} anchorPoint={morePoint} open={moreOpen} onClose={() => setMoreOpen(false)}
        label="Meeting actions" page={menuPage} onBack={menuPage === "main" ? undefined : () => setMenuPage("main")}>
        {(() => {
          const fileManager = navigator.userAgent.includes("Windows") ? "Explorer" : "Finder";
          const reveal = (path: string | null | undefined) => {
            if (path) void invoke("reveal_file_source", { path }).catch(err => setToolbarError(`Couldn't show the recording: ${err}`));
          };
          const row = menuTargetId === null ? null : meetings.find(m => m.id === menuTargetId) ?? null;
          if (row) {
            const withRecord = (act: (meeting: MeetingDetailRecord) => void) => () => { void meetingRecord(row.id).then(m => { if (m) act(m); }); };
            return <MeetingMenu variant="row" page={menuPage} onPage={setMenuPage} isOpen={row.id === selectedMeetingId}
              hasAudio={row.has_audio && !row.audio_missing} hasLink={!!row.url} hasSummary fileManager={fileManager} run={runMenu}
              on={{
                open: () => selectMeeting(row.id),
                rename: () => {
                  if (selectedMeetingId !== row.id) selectMeeting(row.id);
                  focusTitleWhenReady(row.id);
                },
                copyTranscript: withRecord(m => void handleCopyTranscript(m)),
                copySummary: withRecord(m => void copyText(summaryText(m), "summary")),
                copyLink: () => void copyText(row.url, "meeting link"),
                exportAs: format => void handleExport(format, row),
                reveal: withRecord(m => reveal(m.audio_path)),
                remove: () => openDeleteDialog(row),
              }} />;
          }
          const meeting = selectedMeeting;
          return <MeetingMenu variant="detail" page={menuPage} onPage={setMenuPage} disabled={!meeting}
            hasAudio={!!meeting?.audio_path && !meeting.audio_missing && !audioFailed} hasLink={!!meeting?.url}
            hasSummary={!!meeting && (meeting.summary.length > 0 || actionItems.length > 0)}
            canMoveToFiles={meeting?.recording_sources?.length === 1} fileManager={fileManager} run={runMenu}
            on={{
              copyTranscript: () => void handleCopyTranscript(),
              copySummary: () => meeting && void copyText(summaryText(meeting), "summary"),
              copyLink: () => meeting && void copyText(meeting.url, "meeting link"),
              exportAs: format => void handleExport(format),
              rename: () => meeting && focusTitleWhenReady(meeting.id),
              editDetails: () => { if (meeting) setReviewMeetingId(meeting.id); },
              search: () => { setDetailView("transcript"); requestAnimationFrame(() => document.getElementById("meetings-transcript-search")?.focus()); },
              reveal: () => reveal(meeting?.audio_path),
              moveToFiles: () => meeting && void moveMeetingToFiles(meeting),
              retranscribe: () => setDetailView("tools"),
              trim: meeting?.audio_path && !meeting.audio_missing ? () => {
                setDetailView("tools");
                requestAnimationFrame(() => document.getElementById("meeting-trim-card")?.scrollIntoView({ block: "center", behavior: "smooth" }));
              } : undefined,
              remove: () => openDeleteDialog(),
            }} />;
        })()}
      </Menu>

      {/* Right-click on a transcript passage or one of its words. */}
      <Menu anchorPoint={passageMenu} open={!!passageMenu && !!blocks[passageMenu.index]} onClose={() => setPassageMenu(null)} label="Passage actions">
        {passageMenu && blocks[passageMenu.index] && (() => {
          const block = blocks[passageMenu.index];
          const at = passageMenu.wordMs ?? block.start_ms;
          const run = (action: () => void) => () => { setPassageMenu(null); action(); };
          const glyph = (Glyph: typeof IconCopy) => <Glyph size={13} className="app-menu-icon" aria-hidden="true" />;
          const clipItems = <>
            <button type="button" role="menuitem" id="passage-menu-clip-video" data-testid="passage-menu-clip-video" disabled={!passageAudio || !!clipJob}
              title={passageAudio ? undefined : "This meeting has no recording to clip"}
              onClick={run(() => void saveClip(passageMenu.index, "video"))}>{glyph(IconVideo)}<span>Save video clip…</span><span className="app-menu-hint">MP4</span></button>
            <button type="button" role="menuitem" id="passage-menu-clip-audio" data-testid="passage-menu-clip-audio" disabled={!passageAudio || !!clipJob}
              title={passageAudio ? undefined : "This meeting has no recording to clip"}
              onClick={run(() => void saveClip(passageMenu.index, "audio"))}>{glyph(IconDownloadFile)}<span>Save audio clip…</span><span className="app-menu-hint">WAV</span></button>
          </>;
          if (passageMenu.clipOnly) return clipItems;
          return <>
            <button type="button" role="menuitem" id="passage-menu-play" data-testid="passage-menu-play" disabled={!passageAudio}
              title={passageAudio ? undefined : "This meeting has no recording to play"}
              onClick={run(() => handleToggleFullAudio(at / 1000, true))}>
              {glyph(IconPlay)}<span>{passageMenu.wordMs !== null ? "Play from this word" : "Play from here"}</span><span className="app-menu-hint">{formatSeconds(Math.round(at / 1000))}</span>
            </button>
            <div className="app-menu-separator" role="separator" />
            {passageMenu.selected && <button type="button" role="menuitem" id="passage-menu-copy-selection" data-testid="passage-menu-copy-selection"
              onClick={run(() => void copyText(passageMenu.selected, "selection"))}>{glyph(IconCopy)}<span>Copy selection</span></button>}
            <button type="button" role="menuitem" id="passage-menu-copy" data-testid="passage-menu-copy"
              onClick={run(() => void copyTurn(block.speaker_name, block.text, passageMenu.index))}>{glyph(IconCopy)}<span>Copy passage</span></button>
            <div className="app-menu-separator" role="separator" />
            {clipItems}
            <div className="app-menu-separator" role="separator" />
            <button type="button" role="menuitem" id="passage-menu-assign" data-testid="passage-menu-assign" disabled={speakerBusy}
              onClick={run(() => passageActions.startAssign(passageMenu.index))}>{glyph(IconUser)}<span>Assign speaker…</span></button>
            <button type="button" role="menuitem" id="passage-menu-speakers" data-testid="passage-menu-speakers"
              onClick={run(() => setDetailView("speakers"))}>{glyph(IconUsers)}<span>Manage speakers</span></button>
          </>;
        })()}
      </Menu>

      <Presence show={!!deleteTarget}>{deleteTarget && (
        <DeleteMeetingDialog title={deleteTarget.title} createdAt={deleteTarget.created_at} durationMs={deleteTarget.duration_ms}
          busy={deleting} error={deleteError} onConfirm={() => void handleDeleteMeeting()} onCancel={closeDeleteDialog} />
      )}</Presence>

      {/* ── Speaker Vault Modal ───────────────────────────────── */}
      <SpeakerVaultModal
        isOpen={isVaultOpen}
        onClose={() => setIsVaultOpen(false)}
        onOpenModelSettings={onOpenModelSettings}
        onSpeakerUpdated={() => {
          if (selectedMeetingId) loadMeetingDetail(selectedMeetingId);
        }}
      />

      {/* ── Post-Meeting Review Modal ──────────────────────────── */}
      <Presence show={reviewMeetingId != null}><MeetingReviewModal
        meetingId={reviewMeetingId}
        onClose={() => setReviewMeetingId(null)}
        onViewInCatalog={(id) => {
          setReviewMeetingId(null);
          selectMeeting(id);
          if (selectedMeetingId === id) void loadMeetingDetail(id);
          void loadMeetings();
        }}
      /></Presence>
    </div>
  );
}
