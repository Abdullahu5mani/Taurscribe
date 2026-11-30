import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import {
  IconCheck, IconChevronDown, IconCopy, IconDownloadFile, IconEdit, IconExternalLink, IconPlay, IconSearch, IconStop, IconUser, IconUsers, IconVideo, IconX,
} from "./Icons";
import { MeetingActionDrafts, mergeActionDrafts, unnamedSpeakers } from "./MeetingActionDrafts";
import { MeetingBookmarks } from "./MeetingBookmarks";
import { MeetingAudioDock } from "./MeetingAudioDock";
import { MeetingTags } from "./MeetingTags";
import { MeetingToolsTab, type RerunCommand } from "./MeetingToolsTab";
import { MeetingVideo } from "./MeetingVideo";
import { AlignMeetingTiming } from "./AlignMeetingTiming";
import { Menu } from "./Menu";
import { Presence } from "./Presence";
import { SpeakerNamingDialog } from "./SpeakerNamingDialog";
import { SpeakerPreviewModal } from "./SpeakerPreviewModal";
import { SpeakerSuggestions } from "./SpeakerSuggestions";
import { TranscriptPassage, type AssignForm, type PassageActions } from "./TranscriptPassage";
import { DeviceChip } from "./DeviceChip";
import { MODELS, MEETING_KEYS } from "./settings/types";
import { settingsStore } from "../settings";
import type { ActionItem, MeetingDetailRecord } from "../types/meetings";
import type { TrimReport } from "./MeetingTrimCard";
import type { ExportFormat } from "./MeetingMenu";
import type { SpeechModelChoice } from "../utils/meetingModel";
import { useMeetingAudio } from "../hooks/useMeetingAudio";
import { useMeetingTitleSuggestion, useNuExtractSuggestion, type Suggestion } from "../hooks/useMeetingTitleSuggestion";
import { usePresence } from "../hooks/usePresence";
import { useSlidingIndicator } from "../hooks/useSlidingIndicator";
import { conversationBlocks, speakerCountHint, spokenAt, wordAt, wordsForTurn } from "../utils/meetingTimeline";
import { shownName, useMyName } from "../utils/myName";
import { clipFileName, clipPathHeader, renderClipVideo } from "../utils/clipVideo";
import { formatDurationMs, formatSeconds } from "../utils/formatTime";
import { copyText as copyToClipboard } from "../utils/clipboard";
import { createMeetingShortcutReader } from "../utils/meetingShortcuts";
import { serialTasks } from "../utils/serialTasks";
import { engineShortName } from "../utils/modelDisplay";
import { log } from "../utils/log";
import { getPlatformMeta, highlightMatches, namingCandidates, SPEAKER_TONE_COUNT, speakerInitials } from "./MeetingsPanelParts";

const NO_WORDS: never[] = [];
/** Passages per `.turns-chunk`: off-screen chunks skip style and layout
 *  (content-visibility), so a window resize that crosses a CSS breakpoint
 *  restyles a few dozen chunks instead of every passage of a long meeting. */
const TRANSCRIPT_CHUNK = 40;
const HIDE_BACKGROUND_KEY = "meeting_hide_background";

export interface OpenMeetingSnapshot {
  meeting: MeetingDetailRecord;
  actionItems: ActionItem[];
  audioFailed: boolean;
}

export interface DetailCommands {
  flashCopied: () => void;
  flashExported: () => void;
  showView: (view: "summary" | "transcript" | "speakers" | "tools") => void;
  focusTranscriptSearch: () => void;
  scrollTrim: () => void;
  /** Pause without moving the playhead (hiding the panel, opening a draft). */
  stopAudio: () => void;
  /** Pause and return the playhead to the start (another meeting was opened). */
  resetAudio: () => void;
  /** Read the open meeting again. Called in the same turn as the event that asked. */
  reload: () => void;
}

export interface MeetingJump {
  nonce: number;
  ms: number | null;
  fromFocus: boolean;
}

interface MeetingDetailProps {
  meetingId: number;
  isVisible: boolean;
  refreshKey: number;
  useGpu?: boolean;
  isRecording: boolean;
  importBlocked: boolean;
  speechModels: SpeechModelChoice[];
  meetingModelId: string | null;
  recommendedModelId: string | null;
  onChooseModel: (id: string) => void;
  toolbarError: string;
  onToolbarError: (meetingId: number, message: string) => void;
  onMeetingsChanged: () => void;
  /** Reload the open meeting when a write finishes after this view has gone. */
  onReloadIfCurrent: (meetingId: number) => void;
  onBack: () => void;
  onDelete: (target: Pick<MeetingDetailRecord, "id" | "title" | "created_at" | "duration_ms">) => void;
  onImportProcessingChange?: (busy: boolean) => void;
  onOpenModelSettings?: () => void;
  onOpenActionModelSettings?: () => void;
  jump: MeetingJump | null;
  moreAnchorRef: React.RefObject<HTMLButtonElement | null>;
  detailMenuOpen: boolean;
  onOpenDetailMenu: () => void;
  onCopyTranscript: (meeting: MeetingDetailRecord) => void;
  onExport: (format: ExportFormat, target: { id: number; title: string }) => void;
  onCopyText: (text: string, what: string) => void;
  snapshotRef: React.MutableRefObject<OpenMeetingSnapshot | null>;
  commandsRef: React.MutableRefObject<DetailCommands | null>;
}

export function meetingSummaryText(meeting: MeetingDetailRecord, items: ActionItem[]) {
  return [
    meeting.title,
    ...(meeting.summary.length ? ["", "Summary", ...meeting.summary.map(point => `- ${point}`)] : []),
    ...(items.length ? ["", "Action items", ...items.map(item =>
      `- [${item.status === "done" ? "x" : " "}] ${item.assignee && item.assignee !== "Unassigned" ? `${item.assignee}: ` : ""}${item.task}`)] : []),
  ].join("\n");
}

export function transcriptText(meeting: MeetingDetailRecord, who: (name: string) => string) {
  return meeting.turns && meeting.turns.length > 0
    ? meeting.turns.map(t => `[${formatSeconds(Math.round(t.start_ms / 1000))}] ${who(t.speaker_name)}:\n${t.text}`).join("\n\n")
    : meeting.transcript_raw;
}

/** One open meeting. Keyed by id so a different meeting starts clean. */
export function MeetingDetail(props: MeetingDetailProps) {
  const {
    meetingId, isVisible, refreshKey, useGpu, isRecording, importBlocked, speechModels, meetingModelId, recommendedModelId, onChooseModel,
    toolbarError, onToolbarError, onMeetingsChanged, onReloadIfCurrent, onBack, onDelete,
    onImportProcessingChange, onOpenModelSettings, onOpenActionModelSettings, jump, moreAnchorRef,
    detailMenuOpen, onOpenDetailMenu, onCopyTranscript, onExport, onCopyText, snapshotRef, commandsRef,
  } = props;
  const [selectedMeeting, setSelectedMeeting] = useState<MeetingDetailRecord | null>(null);
  const [loadingDetail, setLoadingDetail] = useState(true);
  const [boundId, setBoundId] = useState(meetingId);
  const [actionItems, setActionItems] = useState<ActionItem[]>([]);
  const [editingTitle, setEditingTitle] = useState("");
  const titleDraft = useRef<string | null>(null);
  const titleWrites = useRef(serialTasks());
  const titleRequests = useRef(new Map<number, { revision: number; title: string }>());
  const savedTitles = useRef(new Map<number, { revision: number; title: string }>());
  const titleRevision = useRef(0);
  if (boundId !== meetingId) {
    setBoundId(meetingId);
    titleDraft.current = null;
    setSelectedMeeting(null);
    setLoadingDetail(true);
  }
  const record = selectedMeeting?.id === meetingId ? selectedMeeting : null;
  const selectedMeetingRef = useRef(record);
  selectedMeetingRef.current = record;
  const idRef = useRef(meetingId);
  idRef.current = meetingId;
  const isVisibleRef = useRef(isVisible);
  isVisibleRef.current = isVisible;
  const alive = useRef(true);
  const detailRequestRef = useRef(0);
  const selectedAudioPathRef = useRef<string | null>(null);
  const audio = useMeetingAudio(record);
  const {
    isPlayingAudio, audioFailed, setAudioFailed, audioCurrentTime, setAudioCurrentTime, audioDuration, setAudioDuration,
    playbackSpeed, playbackVolume, stopFullAudio, seekFullAudio, toggleFullAudio, cycleSpeed, changeVolume,
    playingSnippetSpeakerId, stopSnippetAudio, playSnippet, resetFullAudio,
  } = audio;
  const audioRef = useRef({
    stopPair: () => {},
    reset: () => {},
    clearFailed: () => {},
    stopAndZero: () => {},
  });
  audioRef.current = {
    stopPair: () => { stopFullAudio(); stopSnippetAudio(); },
    reset: resetFullAudio,
    clearFailed: () => setAudioFailed(false),
    stopAndZero: () => {
      stopFullAudio();
      stopSnippetAudio();
      setAudioCurrentTime(0);
      setAudioDuration(0);
      selectedAudioPathRef.current = null;
    },
  };

  const loadMeetingDetail = useCallback(async () => {
    if (!isVisibleRef.current) return;
    const id = meetingId;
    const request = ++detailRequestRef.current;
    const savedBeforeRead = savedTitles.current.get(id);
    const refreshing = selectedMeetingRef.current?.id === id;
    if (!refreshing) {
      setLoadingDetail(true);
      audioRef.current.stopPair();
    }
    try {
      const detail = await invoke<MeetingDetailRecord>("get_meeting_detail", { meetingId: id });
      if (request !== detailRequestRef.current || idRef.current !== id) return;
      const savedDuringRead = savedTitles.current.get(id);
      if (savedDuringRead && savedDuringRead !== savedBeforeRead) detail.title = savedDuringRead.title;
      const audioPath = detail.audio_path ?? null;
      if (selectedAudioPathRef.current !== audioPath) audioRef.current.reset();
      selectedAudioPathRef.current = audioPath;
      setSelectedMeeting(detail);
      if (!refreshing) audioRef.current.clearFailed();
      setEditingTitle(titleDraft.current ?? titleRequests.current.get(id)?.title ?? detail.title);
    } catch (err) {
      if (request === detailRequestRef.current) log.error("Failed to load meeting detail:", err);
    } finally {
      if (request === detailRequestRef.current) setLoadingDetail(false);
    }
  }, [meetingId]);

  useEffect(() => {
    if (!isVisible) {
      detailRequestRef.current += 1;
      setSelectedMeeting(null);
      setActionItems([]);
      setLoadingDetail(false);
      return;
    }
    void loadMeetingDetail();
  }, [isVisible, meetingId, refreshKey, loadMeetingDetail]);

  useEffect(() => { audioRef.current.stopAndZero(); }, [meetingId]);
  useEffect(() => () => { alive.current = false; snapshotRef.current = null; commandsRef.current = null; audioRef.current.stopPair(); }, [snapshotRef, commandsRef]);
  useEffect(() => { if (!isVisible) audioRef.current.stopPair(); }, [isVisible]);

  const [videoSeekVersion, setVideoSeekVersion] = useState(0);
  const timelineRefs = useRef<Map<number, HTMLDivElement>>(new Map());
  const silenceRefs = useRef<Map<number, HTMLDivElement>>(new Map());
  const scrolledSilence = useRef(-1);
  const manualScrollUntil = useRef(0);
  const scrolledBlock = useRef(-1);
  const transcriptScroll = useRef<HTMLDivElement>(null);
  const scrollToPassage = useCallback((index: number) => {
    const pane = transcriptScroll.current, node = timelineRefs.current.get(index);
    if (!pane || !node) return;
    const p = pane.getBoundingClientRect();
    const videoBottom = pane.querySelector(".meeting-video")?.getBoundingClientRect().bottom ?? p.top;
    const top = Math.min(p.top + pane.clientHeight - 40, Math.max(p.top, videoBottom + 8));
    const target = top + Math.max(40, p.top + pane.clientHeight - top) * .2;
    pane.scrollTo({ top: pane.scrollTop + node.getBoundingClientRect().top - target, behavior: "smooth" });
  }, []);
  const [detailView, setDetailView] = useState<"summary" | "transcript" | "speakers" | "tools">("summary");
  const detailTabsRef = useRef<HTMLDivElement | null>(null);
  const tabIndicator = useSlidingIndicator(detailTabsRef, '[role="tab"][aria-selected="true"]', `${detailView}-${meetingId}-${record ? "shown" : "loading"}`);
  const showDetailView = (view: "summary" | "transcript" | "speakers") => {
    setDetailView(view);
    const tabs = typeof document !== "undefined" ? document.getElementById?.("meetings-detail-tablist") : null;
    const scroller = tabs?.parentElement;
    if (!tabs || !scroller) return;
    const before = tabs.previousElementSibling;
    const natural = before ? before.getBoundingClientRect().bottom - scroller.getBoundingClientRect().top + scroller.scrollTop : 0;
    if (scroller.scrollTop > natural) scroller.scrollTop = natural;
  };
  const [actionError, setActionError] = useState("");
  const actionSaving = useRef(false);
  useEffect(() => { setActionItems(record?.action_items ?? []); setActionError(""); }, [record?.id, record?.action_items]);
  const [speakerHint, setSpeakerHint] = useState("");
  const [assignBlock, setAssignBlock] = useState<number | null>(null);
  const [assignPerson, setAssignPerson] = useState("");
  const [assignName, setAssignName] = useState("");
  const [assignAll, setAssignAll] = useState(false);
  const [speakerBusy, setSpeakerBusy] = useState(false);
  const [confirmRerun, setConfirmRerun] = useState<RerunCommand | null>(null);
  const speakerMutation = useRef(false);
  const [excerptMode, setExcerptMode] = useState(false);
  const [excerptRange, setExcerptRange] = useState<[number, number] | null>(null);
  const [exportingExcerpt, setExportingExcerpt] = useState(false);
  const excerptBusy = useRef(false);
  const [clipJob, setClipJob] = useState<{ kind: "audio" | "video"; progress: number; name: string } | null>(null);
  const [clipSaved, setClipSaved] = useState<{ path: string; name: string } | null>(null);
  const clipAbort = useRef<AbortController | null>(null);
  const [transcriptQuery, setTranscriptQuery] = useState("");
  const [renamingSpeakerId, setRenamingSpeakerId] = useState<string | null>(null);
  const [speakerNewName, setSpeakerNewName] = useState("");
  const [speakerOneOff, setSpeakerOneOff] = useState(false);
  const [previewSpeaker, setPreviewSpeaker] = useState<{ id: string; name: string; path?: string | null } | null>(null);
  const [speakerNaming, setSpeakerNaming] = useState<{ onlyUnnamed: boolean } | null>(null);
  const [passageMenu, setPassageMenu] = useState<{ index: number; x: number; y: number; wordMs: number | null; selected: string; clipOnly?: boolean } | null>(null);
  const [titleJustSet, setTitleJustSet] = useState(false);
  const [summarySaving, setSummarySaving] = useState(false);
  const [copiedTranscript, setCopiedTranscript] = useState(false);
  const [copiedTurn, setCopiedTurn] = useState<number | null>(null);
  const [exportedNotes, setExportedNotes] = useState(false);
  const [bookmarkMarks, setBookmarkMarks] = useState<number[]>([]);
  const [hideBackground, setHideBackground] = useState(() => { try { return localStorage.getItem(HIDE_BACKGROUND_KEY) !== "0"; } catch { return true; } });
  const titleEditCancelled = useRef(false);
  useEffect(() => {
    setAssignBlock(null); setRenamingSpeakerId(null); setSpeakerHint(""); setConfirmRerun(null); setDetailView("summary"); setPassageMenu(null);
    setExcerptRange(null); setExcerptMode(false); setTranscriptQuery(""); setPreviewSpeaker(null); setSpeakerNaming(null);
    clipAbort.current?.abort(); setClipSaved(null);
  }, [meetingId, isVisible]);
  useEffect(() => {
    if (!titleJustSet) return;
    const timer = setTimeout(() => setTitleJustSet(false), 900);
    return () => clearTimeout(timer);
  }, [titleJustSet]);

  const blocks = useMemo(() => conversationBlocks(record?.turns ?? []), [record?.turns]);
  const blocksRef = useRef(blocks);
  blocksRef.current = blocks;
  const myName = useMyName();
  const who = (speaker: string) => shownName(speaker, myName);
  const meetingSpeakers = useMemo(() => Array.from(new Map((record?.turns ?? []).map(turn => [turn.speaker_id, turn])).values()), [record?.turns]);
  const speakerStats = useMemo(() => {
    const stats = new Map<string, { tone: number; talkMs: number; share: number }>();
    let next = 0, total = 0;
    for (const turn of record?.turns ?? []) {
      let entry = stats.get(turn.speaker_id);
      if (!entry) {
        entry = { tone: turn.channel === 0 ? 0 : 1 + (next++ % (SPEAKER_TONE_COUNT - 1)), talkMs: 0, share: 0 };
        stats.set(turn.speaker_id, entry);
      }
      const ms = Math.max(0, turn.end_ms - turn.start_ms);
      entry.talkMs += ms;
      total += ms;
    }
    for (const entry of stats.values()) entry.share = total > 0 ? entry.talkMs / total : 0;
    return stats;
  }, [record?.turns]);
  const toneOf = (speakerId: string) => speakerStats.get(speakerId)?.tone ?? 0;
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
  const activeBlock = blocks.findIndex(t => spokenAt(t.intervals, audioCurrentTime));
  const activeSilenceBefore = !transcriptQuery.trim() ? blocks.findIndex((block, index) => index > 0
    && block.start_ms - blocks[index - 1].end_ms >= 1400
    && audioCurrentTime * 1000 >= blocks[index - 1].end_ms
    && audioCurrentTime * 1000 < block.start_ms) : -1;
  const turnsOfMeeting = record?.turns;
  const blockWords = useMemo(
    () => detailView === "transcript" ? blocks.map(b => b.sourceIndices.flatMap(i => {
      const turn = turnsOfMeeting?.[i];
      const turnId = record?.turn_ids?.[i];
      const measured = record?.word_timings?.find(t => t.turn_id === turnId)?.words;
      return turn ? wordsForTurn(turn, measured) : [];
    })) : [],
    [blocks, turnsOfMeeting, record?.word_timings, record?.turn_ids, detailView],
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
    return wordAt(words, audioCurrentTime * 1000);
  })();
  useEffect(() => {
    if (isPlayingAudio && activeBlock >= 0 && scrolledBlock.current !== activeBlock && Date.now() >= manualScrollUntil.current) {
      scrolledBlock.current = activeBlock;
      scrollToPassage(activeBlock);
    }
  }, [activeBlock, isPlayingAudio, audioCurrentTime, scrollToPassage]);
  useEffect(() => {
    if (activeSilenceBefore < 0) { scrolledSilence.current = -1; return; }
    if (!isPlayingAudio || scrolledSilence.current === activeSilenceBefore || Date.now() < manualScrollUntil.current) return;
    const pane = transcriptScroll.current, marker = silenceRefs.current.get(activeSilenceBefore);
    if (!pane || !marker) return;
    scrolledSilence.current = activeSilenceBefore;
    const p = pane.getBoundingClientRect(), m = marker.getBoundingClientRect();
    pane.scrollTo({ top: pane.scrollTop + m.top - (p.top + p.height * .55), behavior: "smooth" });
  }, [activeSilenceBefore, isPlayingAudio]);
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
    if (w.top < from || w.bottom > to) pane.scrollTo({ top: pane.scrollTop + w.top - (top + height * .3), behavior: "smooth" });
  }, [activeWord, activeBlock, isPlayingAudio]);

  const titleSuggestion = useMeetingTitleSuggestion(meetingId, useGpu);
  const summarySuggestion = useNuExtractSuggestion<string[]>("summarize_meeting", meetingId, useGpu);
  const summaryShown = summarySuggestion.suggestion.status !== "idle";
  const summaryPresence = usePresence(summaryShown, 220);
  const lastSummary = useRef<Suggestion<string[]>>(summarySuggestion.suggestion);
  if (summaryShown) lastSummary.current = summarySuggestion.suggestion;
  const shownSummary = summaryShown ? summarySuggestion.suggestion : lastSummary.current;
  const suggestionShown = titleSuggestion.suggestion.status !== "idle";
  const suggestionPresence = usePresence(suggestionShown, 220);
  const lastSuggestion = useRef(titleSuggestion.suggestion);
  if (suggestionShown) lastSuggestion.current = titleSuggestion.suggestion;
  const shownSuggestion = suggestionShown ? titleSuggestion.suggestion : lastSuggestion.current;

  const settleSpeakerWrite = async (id: number, failed: unknown) => {
    if (failed == null) {
      if (alive.current && idRef.current === id) await loadMeetingDetail();
      else onReloadIfCurrent(id);
      onMeetingsChanged();
      onToolbarError(id, "");
    } else onToolbarError(id, String(failed));
  };
  const runSpeakerChange = async (work: () => Promise<void>, rerun: boolean) => {
    const current = selectedMeetingRef.current;
    if (!current || speakerMutation.current) return;
    const id = current.id;
    speakerMutation.current = true;
    setSpeakerBusy(true);
    let failed: unknown = null;
    try {
      if (rerun) { onImportProcessingChange?.(true); stopFullAudio(); }
      try { await work(); }
      finally { if (rerun) onImportProcessingChange?.(false); }
    } catch (error) { failed = error; }
    finally {
      speakerMutation.current = false;
      if (alive.current) setSpeakerBusy(false);
    }
    await settleSpeakerWrite(id, failed);
  };
  const mergeSpeakers = (fromSpeakerId: string, intoSpeakerId: string) =>
    runSpeakerChange(() => invoke("merge_meeting_speakers", { meetingId, fromSpeakerId, intoSpeakerId }), false);
  const undoSpeakerMerge = (mergeId: number) => {
    void runSpeakerChange(() => invoke("undo_meeting_speaker_merge", { meetingId, mergeId }), false);
  };
  const reseparate = (hint: string) => {
    let expectedSpeakers: number | null;
    try { expectedSpeakers = speakerCountHint(hint); }
    catch (error) { onToolbarError(meetingId, String(error)); return; }
    void runSpeakerChange(() => invoke("reseparate_meeting_speakers", { meetingId, expectedSpeakers, modelId: meetingModelId, useGpu }), true);
  };
  const reprocess = (hint: string) => {
    const trimmed = hint.trim();
    const expectedSpeakers = trimmed ? Number(trimmed) : null;
    void runSpeakerChange(() => invoke("reprocess_meeting", { meetingId, expectedSpeakers, modelId: meetingModelId, useGpu }), true);
  };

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
    if (!record?.audio_path) return;
    if (seekTo !== undefined && (!isPlayingAudio || forcePlay)) handleScrubAudio(seekTo);
    toggleFullAudio(seekTo, forcePlay);
  };
  const revealPassageAt = (ms: number) => {
    manualScrollUntil.current = 0;
    const tryScroll = (attempt: number) => {
      const index = blocksRef.current.findIndex(b => ms >= b.start_ms && ms < Math.max(b.end_ms, b.start_ms + 1));
      const at = index >= 0 ? index : blocksRef.current.findIndex(b => b.start_ms >= ms);
      const node = at >= 0 ? timelineRefs.current.get(at) : undefined;
      if (!node) {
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
  const jumpHandled = useRef<number | null>(null);
  const applyJump = useRef<(next: MeetingJump) => void>(() => {});
  applyJump.current = next => {
    if (next.fromFocus) setTranscriptQuery("");
    if (next.ms == null) {
      if (next.fromFocus) setDetailView("transcript");
      return;
    }
    setDetailView("transcript");
    if (record?.audio_path && !record.audio_missing) handleToggleFullAudio(next.ms / 1000, true);
    revealPassageAt(next.ms);
  };
  useEffect(() => {
    if (!jump || !record || jumpHandled.current === jump.nonce) return;
    jumpHandled.current = jump.nonce;
    applyJump.current(jump);
  }, [jump, record]);

  const shortcutHandler = useRef<(e: KeyboardEvent) => void>(() => {});
  const readShortcut = useRef(createMeetingShortcutReader());
  shortcutHandler.current = (e: KeyboardEvent) => {
    const action = readShortcut.current(e);
    if (!isVisible || !record) return;
    if (!action) return;
    const playable = !!record.audio_path && !record.audio_missing && !audioFailed;
    if (action === "rename") {
      e.preventDefault();
      const input = document.getElementById("meetings-detail-title-input") as HTMLInputElement | null;
      input?.focus(); input?.select();
      return;
    }
    if (!playable) return;
    e.preventDefault();
    if (action === "toggle") handleToggleFullAudio();
    else handleScrubAudio(Math.min(Math.max(0, audioCurrentTime + (action === "forward" ? 10 : -10)), audioDuration || audioCurrentTime));
  };
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => shortcutHandler.current(e);
    if (typeof window === "undefined" || typeof window.addEventListener !== "function") return;
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const handleSaveTitle = async (chosen?: string) => {
    const typed = chosen ?? editingTitle;
    if (!record || !typed.trim()) return;
    const id = record.id;
    const newTitle = typed.trim();
    if (chosen !== undefined) { titleDraft.current = newTitle; setEditingTitle(newTitle); }
    const previous = titleRequests.current.get(id);
    if (previous?.title === newTitle) return;
    if (!previous && newTitle === record.title) { titleDraft.current = null; setEditingTitle(newTitle); return; }
    const revision = ++titleRevision.current;
    titleRequests.current.set(id, { revision, title: newTitle });
    try {
      await titleWrites.current(() => invoke("update_meeting_title", { meetingId: id, title: newTitle }));
      savedTitles.current.set(id, { revision, title: newTitle });
      if (titleRequests.current.get(id)?.revision !== revision) return;
      titleRequests.current.delete(id);
      if (alive.current && idRef.current === id) {
        if (titleDraft.current?.trim() === newTitle) { titleDraft.current = null; setEditingTitle(newTitle); }
        setSelectedMeeting(prev => prev?.id === id ? { ...prev, title: newTitle } : prev);
        onToolbarError(id, "");
      }
      onMeetingsChanged();
    } catch (err) {
      log.error("Failed to update meeting title:", err);
      if (titleRequests.current.get(id)?.revision === revision) {
        titleRequests.current.delete(id);
        onToolbarError(id, `Couldn't save the title: ${err}`);
      }
    }
  };

  const applySummary = async (points: string[]) => {
    if (!record || summarySaving) return;
    const id = record.id;
    setSummarySaving(true);
    try {
      await invoke("save_meeting_summary", { meetingId: id, summary: points });
      if (idRef.current === id) setSelectedMeeting(prev => prev?.id === id ? { ...prev, summary: points } : prev);
      summarySuggestion.dismiss();
    } catch (e) {
      onToolbarError(id, `Couldn't save the summary: ${e}`);
    } finally { setSummarySaving(false); }
  };

  const toggleActionItem = async (index: number) => {
    if (!record || actionSaving.current) return;
    const id = record.id;
    const previous = actionItems;
    const next = previous.map((item, i) => i === index ? { ...item, status: item.status === "done" ? "todo" : "done" } : item);
    actionSaving.current = true;
    setActionItems(next); setActionError("");
    try {
      await invoke("save_meeting_action_items", { meetingId: id, expectedActionItems: previous, actionItems: next });
      if (idRef.current === id) setSelectedMeeting(current => current?.id === id ? { ...current, action_items: next } : current);
    } catch (error) {
      if (idRef.current === id) { setActionItems(previous); setActionError(`Could not save: ${String(error)}`); }
    } finally { actionSaving.current = false; }
  };

  const assignPassage = async () => {
    const current = selectedMeetingRef.current;
    if (!current || assignBlock === null || speakerMutation.current) return;
    const block = blocks[assignBlock];
    if (!block) return;
    const indices = assignAll ? current.turns.flatMap((turn, index) => turn.speaker_id === block.speaker_id ? [index] : []) : block.sourceIndices;
    const ids = indices.map(index => current.turn_ids?.[index]);
    if (ids.some(id => id === undefined)) { onToolbarError(current.id, "Reopen this meeting before assigning a speaker."); return; }
    const id = current.id;
    speakerMutation.current = true; setSpeakerBusy(true);
    let failed: unknown = null;
    try {
      await invoke("assign_meeting_turns", { meetingId: id, turnIds: ids, speakerId: assignPerson || null, newName: assignPerson ? null : assignName.trim() });
      if (alive.current && idRef.current === id) setAssignBlock(null);
    } catch (error) { failed = error; }
    finally { speakerMutation.current = false; if (alive.current) setSpeakerBusy(false); }
    await settleSpeakerWrite(id, failed);
  };

  const handleRenameSpeaker = async (speakerId: string) => {
    if (speakerMutation.current) { onToolbarError(meetingId, "Still saving the last speaker change. Try again in a moment."); return; }
    if (!record || !speakerNewName.trim()) { setRenamingSpeakerId(null); return; }
    const id = record.id;
    speakerMutation.current = true;
    setSpeakerBusy(true);
    let failed: unknown = null;
    try {
      await invoke("rename_speaker", { meetingId: id, speakerId, newName: speakerNewName.trim(), updateVault: !speakerOneOff });
      if (alive.current && idRef.current === id) setRenamingSpeakerId(null);
    } catch (err) {
      log.error("Failed to rename speaker:", err);
      failed = `Couldn't rename the speaker: ${String(err)}`;
    } finally { speakerMutation.current = false; if (alive.current) setSpeakerBusy(false); }
    await settleSpeakerWrite(id, failed);
  };

  const renameSpeakers = async (names: { speakerId: string; name: string; oneOff?: boolean }[]) => {
    if (!record) return;
    if (speakerMutation.current) throw new Error("Speakers are still being updated. Try again in a moment.");
    const id = record.id;
    speakerMutation.current = true;
    setSpeakerBusy(true);
    try {
      for (const { speakerId, name, oneOff } of names) {
        await invoke("rename_speaker", { meetingId: id, speakerId, newName: name, updateVault: !oneOff && name.toLowerCase() !== "you" });
      }
      if (alive.current && idRef.current === id) await loadMeetingDetail();
      else onReloadIfCurrent(id);
      onMeetingsChanged();
    } finally { speakerMutation.current = false; if (alive.current) setSpeakerBusy(false); }
  };

  const trimMeeting = async (startMs: number, endMs: number): Promise<TrimReport> => {
    if (!record) throw new Error("No meeting is open");
    if (speakerMutation.current) throw new Error("Still saving the last change. Try again in a moment.");
    const id = record.id;
    speakerMutation.current = true;
    setSpeakerBusy(true);
    stopFullAudio();
    try {
      const report = await invoke<TrimReport>("trim_meeting", { meetingId: id, startMs, endMs });
      if (alive.current && idRef.current === id) await loadMeetingDetail();
      else onReloadIfCurrent(id);
      onMeetingsChanged();
      return report;
    } finally { speakerMutation.current = false; if (alive.current) setSpeakerBusy(false); }
  };

  const fileSpeakerUnderBackground = async (speakerId: string) => {
    if (!record) return;
    if (speakerMutation.current) throw new Error("Speakers are still being updated. Try again in a moment.");
    const id = record.id;
    speakerMutation.current = true;
    setSpeakerBusy(true);
    try {
      await invoke("merge_meeting_speakers", { meetingId: id, fromSpeakerId: speakerId, intoSpeakerId: "background" });
      if (alive.current && idRef.current === id) await loadMeetingDetail();
      else onReloadIfCurrent(id);
      onMeetingsChanged();
    } finally { speakerMutation.current = false; if (alive.current) setSpeakerBusy(false); }
  };

  const exportSelectedExcerpt = async () => {
    if (!record || !excerptRange || excerptBusy.current) return;
    const selected = blocks.slice(Math.min(...excerptRange), Math.max(...excerptRange) + 1);
    if (!selected.length) return;
    const startMs = Math.min(...selected.map(b => b.start_ms)), endMs = Math.min(record.duration_ms, Math.max(...selected.map(b => b.end_ms)));
    const id = record.id;
    excerptBusy.current = true; setExportingExcerpt(true); onToolbarError(id, "");
    try {
      const { save } = await import("@tauri-apps/plugin-dialog");
      const path = await save({ title: "Export audio and transcript excerpt", defaultPath: "meeting-excerpt.zip", filters: [{ name: "Audio and transcript ZIP", extensions: ["zip"] }] });
      if (path) await invoke("export_meeting_excerpt", { meetingId: id, startMs, endMs, path });
    } catch (e) { onToolbarError(id, String(e)); }
    finally { excerptBusy.current = false; setExportingExcerpt(false); }
  };

  const saveClip = async (index: number, kind: "audio" | "video") => {
    const block = blocks[index];
    if (!record || !block || clipAbort.current) return;
    const id = record.id;
    const startMs = Math.max(0, block.start_ms), endMs = Math.min(record.duration_ms, block.end_ms);
    if (endMs <= startMs) return;
    const ext = kind === "audio" ? "wav" : "mp4";
    onToolbarError(id, ""); setClipSaved(null);
    const abort = new AbortController(); clipAbort.current = abort;
    try {
      const { save } = await import("@tauri-apps/plugin-dialog");
      const path = await save({
        title: kind === "audio" ? "Save audio clip" : "Save video clip", defaultPath: clipFileName(block.speaker_name, startMs, ext),
        filters: [{ name: kind === "audio" ? "WAV audio" : "MP4 video", extensions: [ext] }],
      });
      if (!path) return;
      const name = path.split(/[\\/]/).pop() || path;
      setClipJob({ kind, progress: 0, name });
      if (kind === "audio") await invoke("export_meeting_clip_audio", { meetingId: id, startMs, endMs, path });
      else {
        const wav = await invoke<ArrayBuffer>("meeting_clip_audio", { meetingId: id, startMs, endMs });
        const mp4 = await renderClipVideo({ speaker: block.speaker_name, title: record.title, startMs, endMs, words: blockWords[index] ?? [] }, wav,
          progress => setClipJob(job => job && { ...job, progress }), abort.signal);
        await invoke("save_meeting_clip_video", mp4, { headers: { "x-clip-path": clipPathHeader(path) } });
      }
      if (idRef.current === id) setClipSaved({ path, name });
    } catch (e) {
      if (!(e instanceof Error && e.name === "AbortError") && idRef.current === id) onToolbarError(id, `Couldn't save the clip: ${e instanceof Error ? e.message : String(e)}`);
    } finally { clipAbort.current = null; setClipJob(null); }
  };

  const copyTurn = async (speaker: string, text: string, index: number) => {
    let includeSpeaker = true;
    try {
      const store = await settingsStore();
      includeSpeaker = (await store.get<boolean>(MEETING_KEYS.copySpeakerLabel)) ?? true;
    } catch { /* Keep the default speaker-labeled format if preferences are unavailable. */ }
    const copied = includeSpeaker ? `${speaker} : ${JSON.stringify(text)}` : text;
    try {
      await copyToClipboard(copied);
      onToolbarError(meetingId, "");
      setCopiedTurn(index);
      setTimeout(() => setCopiedTurn(current => current === index ? null : current), 1800);
    } catch (err) {
      onToolbarError(meetingId, `Couldn't copy this passage: ${err}`);
    }
  };

  const passageLive = useRef({ play: (_seconds: number) => {}, copyTurn, assignPassage });
  passageLive.current = { play: seconds => handleToggleFullAudio(seconds, true), copyTurn, assignPassage };
  const passageActions = useMemo<PassageActions>(() => ({
    play: seconds => passageLive.current.play(seconds),
    showSpeakers: () => setDetailView("speakers"),
    copy: (speaker, text, index) => { void passageLive.current.copyTurn(speaker, text, index); },
    startAssign: index => { setAssignBlock(index); setAssignPerson(""); setAssignName(""); setAssignAll(false); },
    setAssignPerson, setAssignName, setAssignAll,
    submitAssign: () => { void passageLive.current.assignPassage(); },
    cancelAssign: () => setAssignBlock(null),
    toggleExcerpt: index => setExcerptRange(range => range && range[0] === index && range[1] === index ? null : range ? [range[0], index] : [index, index]),
    registerPassage: (index, node) => { if (node) timelineRefs.current.set(index, node); else timelineRefs.current.delete(index); },
    registerSilence: (index, node) => { if (node) silenceRefs.current.set(index, node); else silenceRefs.current.delete(index); },
    openMenu: (index, x, y, wordMs) => {
      const selection = typeof window !== "undefined" ? window.getSelection?.() : null;
      const inTranscript = !!selection?.anchorNode && !!document.getElementById("meetings-panel-transcript")?.contains(selection.anchorNode);
      setPassageMenu({ index, x, y, wordMs, selected: inTranscript ? selection!.toString().trim() : "" });
    },
    openClipMenu: (index, x, y) => setPassageMenu({ index, x, y, wordMs: null, selected: "", clipOnly: true }),
  }), []);
  const assignPeople = useMemo(() => meetingSpeakers.filter(person => person.speaker_id !== "background"), [meetingSpeakers]);
  const hasMerges = !!record?.merges?.length;
  const assignForm = useMemo<AssignForm>(() => ({ person: assignPerson, name: assignName, all: assignAll, people: assignPeople, hasMerges }),
    [assignPerson, assignName, assignAll, assignPeople, hasMerges]);
  const passageAudio = !!record?.audio_path && !record.audio_missing && !audioFailed;

  snapshotRef.current = record ? { meeting: record, actionItems, audioFailed } : null;
  commandsRef.current = {
    flashCopied: () => { setCopiedTranscript(true); setTimeout(() => setCopiedTranscript(false), 2000); },
    flashExported: () => { setExportedNotes(true); setTimeout(() => setExportedNotes(false), 2000); },
    showView: setDetailView,
    focusTranscriptSearch: () => { setDetailView("transcript"); requestAnimationFrame(() => document.getElementById("meetings-transcript-search")?.focus()); },
    scrollTrim: () => { setDetailView("tools"); requestAnimationFrame(() => document.getElementById("meeting-trim-card")?.scrollIntoView({ block: "center", behavior: "smooth" })); },
    stopAudio: () => audioRef.current.stopPair(),
    resetAudio: () => audioRef.current.stopAndZero(),
    reload: () => { void loadMeetingDetail(); },
  };

  const holdScroll = () => { manualScrollUntil.current = Date.now() + 5000; scrolledBlock.current = -1; };
  if (!record) {
    return (
      <div className="meeting-detail-card" onPointerDown={holdScroll} onWheel={holdScroll} onTouchMove={holdScroll}>
        <div className="meeting-detail-empty">
          {loadingDetail && isVisible ? "Loading meeting transcript..." : <>
            <IconVideo size={36} style={{ opacity: 0.2 }} />
            <h4>Select a meeting to view transcript</h4>
            <p style={{ fontSize: "12px", maxWidth: "260px" }}>
              Review the full speaker-diarized transcript, listen to call audio, and compare speaker previews.
            </p>
          </>}
        </div>
      </div>
    );
  }
  const selected = record;
  const playable = !!selected.audio_path && !selected.audio_missing && !audioFailed;
  const namingQueue = speakerNaming ? namingCandidates(selected.turns, speakerNaming.onlyUnnamed) : [];

  return (
    <div className="meeting-detail-card" onPointerDown={holdScroll} onWheel={holdScroll} onTouchMove={holdScroll}
      onKeyDown={e => { if (["PageUp", "PageDown", "ArrowUp", "ArrowDown", "Home", "End"].includes(e.key)) holdScroll(); }}>
      <Presence show={!!previewSpeaker}>{previewSpeaker && <SpeakerPreviewModal key={`${selected.id}-${previewSpeaker.id}`} meetingId={selected.id}
        speakerId={previewSpeaker.id} speakerName={previewSpeaker.name} initialPath={previewSpeaker.path} onClose={() => setPreviewSpeaker(null)} />}</Presence>
      <Presence show={!!speakerNaming}>{namingQueue.length > 0 && speakerNaming && <SpeakerNamingDialog key={`naming-${selected.id}`} meetingId={selected.id} speakers={namingQueue} turns={selected.turns}
        audioUrl={playable ? convertFileSrc(selected.audio_path!) : null}
        knownNames={meetingSpeakers.map(person => person.speaker_name)}
        people={meetingSpeakers.map(person => ({ speaker_id: person.speaker_id, name: person.speaker_name }))}
        onRename={(speakerId, name, oneOff) => renameSpeakers([{ speakerId, name, oneOff }])}
        onMerge={mergeSpeakers}
        onBackground={fileSpeakerUnderBackground}
        onClose={() => setSpeakerNaming(null)} />}</Presence>
      <div className="detail-top-row">
        <button id="meetings-detail-back-btn" data-testid="meetings-detail-back-btn" type="button" className="detail-back-btn" onClick={onBack} title="Back to all meetings">
          <IconChevronDown style={{ transform: "rotate(90deg)" }} size={13} />
          <span>Meetings</span>
        </button>
      </div>
      <div className="meeting-detail-scroll" ref={transcriptScroll}>
        <div className="detail-header">
          <div className="detail-title-row">
            <input aria-label="Meeting title" id="meetings-detail-title-input" data-testid="meetings-detail-title-input" type="text"
              className={`detail-title-input${titleJustSet ? " detail-title-input--updated" : ""}`} value={editingTitle}
              onChange={e => { titleDraft.current = e.target.value; setEditingTitle(e.target.value); }}
              onBlur={() => { if (titleEditCancelled.current) { titleEditCancelled.current = false; return; } void handleSaveTitle(); }}
              onKeyDown={e => {
                if (e.key === "Enter") void handleSaveTitle();
                if (e.key === "Escape") {
                  e.preventDefault();
                  titleDraft.current = null;
                  setEditingTitle(selected.title);
                  titleEditCancelled.current = true;
                  e.currentTarget.blur();
                }
              }}
              title="Click to rename meeting title" />
            <div className="detail-actions-toolbar">
              {titleSuggestion.available && (
                <button id="meetings-suggest-title-btn" data-testid="meetings-suggest-title-btn" type="button" className="detail-tool-btn"
                  disabled={titleSuggestion.suggestion.status === "busy" || isRecording || importBlocked} onClick={() => void titleSuggestion.suggest()}
                  title="Let NuExtract suggest a name from the transcript">
                  <IconEdit size={13} aria-hidden="true" />
                  <span>{titleSuggestion.suggestion.status === "busy" ? "Naming…" : "Suggest name"}</span>
                </button>
              )}
              <button id="meetings-copy-transcript-btn" data-testid="meetings-copy-transcript-btn" type="button" className="detail-tool-btn" onClick={() => onCopyTranscript(selected)} title="Copy full meeting transcript to clipboard">
                <span className="copy-swap-icon" key={copiedTranscript ? "done" : "copy"}>{copiedTranscript ? <IconCheck size={12} /> : <IconCopy size={12} />}</span>
                <span>{copiedTranscript ? "Copied" : "Copy Transcript"}</span>
              </button>
              <button id="meetings-export-markdown-btn" data-testid="meetings-export-markdown-btn" type="button" className="detail-tool-btn" onClick={() => onExport("markdown", selected)} title="Export transcript as Markdown">
                {exportedNotes ? <IconCheck size={12} /> : <IconDownloadFile size={13} />}
                <span>{exportedNotes ? "Exported" : "Export"}</span>
              </button>
              <div className="meeting-more">
                <button ref={moreAnchorRef} id="meetings-more-btn" data-testid="meetings-more-btn" type="button" className="detail-tool-btn meeting-more-btn"
                  aria-haspopup="menu" aria-expanded={detailMenuOpen} aria-label="More meeting actions" onClick={onOpenDetailMenu}>⋯</button>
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
                    <strong className="meeting-title-suggestion-name">{shownSuggestion.title}</strong>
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
          {toolbarError && <p id="meetings-toolbar-error" data-testid="meetings-toolbar-error" className="detail-toolbar-error" role="alert">{toolbarError}</p>}
          <div className="detail-meta-row">
            <span className="detail-meta-item detail-meta-platform" style={{ "--platform": getPlatformColor(selected.platform) } as React.CSSProperties}>
              <i aria-hidden="true" />
              {selected.url ? (
                <a href={selected.url} target="_blank" rel="noopener noreferrer" className="detail-platform-url-link" title={selected.url}>
                  {platformLabel(selected.platform)}
                  <IconExternalLink size={11} />
                </a>
              ) : platformLabel(selected.platform)}
            </span>
            <span className="detail-meta-item">{new Date(selected.created_at).toLocaleDateString(undefined, { month: "short", day: "numeric" })}, {new Date(selected.created_at).toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" })}</span>
            <span className="detail-meta-item">{formatDurationMs(selected.duration_ms)}</span>
            <DeviceChip origin={selected.origin_device} className="detail-meta-item" />
            <span className="detail-meta-item">{selected.speaker_count} {selected.speaker_count === 1 ? "speaker" : "speakers"}</span>
            {transcriptionLabel(selected)}
            <MeetingTags key={`tags-${selected.id}`} meetingId={selected.id} onChanged={() => { void onMeetingsChanged(); }} />
          </div>
          {meetingSpeakers.filter(person => person.speaker_id !== "background").length > 1 && speakerStats.size > 0 && (
            <button id="meeting-talkshare" data-testid="meeting-talkshare" type="button" className="meeting-talkshare" onClick={() => setDetailView("speakers")} aria-label="Talk time by speaker. Open speakers.">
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
        {(selected.audio_missing || audioFailed || (selected.clips_missing ?? 0) > 0) && (
          <div id="meeting-audio-missing" data-testid="meeting-audio-missing" className="meeting-audio-missing" role="status">
            {(selected.audio_missing || audioFailed)
              ? "Audio file missing — the recording was deleted or moved. The transcript is complete."
              : `${selected.clips_missing} speaker clip${selected.clips_missing === 1 ? " is" : "s are"} missing — the transcript is complete.`}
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
        <section id="meetings-panel-summary" data-testid="meetings-panel-summary" className="meeting-summary-panel" role="tabpanel" aria-labelledby="meetings-tab-summary" hidden={detailView !== "summary"}>
          <div className="meeting-summary-heading-row">
            <h3 className="meeting-summary-heading">Summary</h3>
            {summarySuggestion.available && (
              <button type="button" className="meeting-action-draft-link meeting-summary-write" id="meetings-write-summary-btn" data-testid="meetings-write-summary-btn"
                disabled={summarySuggestion.suggestion.status === "busy" || isRecording || importBlocked} onClick={() => void summarySuggestion.suggest()}>
                {summarySuggestion.suggestion.status === "busy" ? "Writing…" : selected.summary.length ? "Rewrite with NuExtract" : "Write with NuExtract"}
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
                        onClick={() => void applySummary(shownSummary.value)}>{summarySaving ? "Saving…" : selected.summary.length ? "Replace summary" : "Use summary"}</button>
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
          {selected.summary.length > 0 ? (
            <ul className="meeting-summary-list">{selected.summary.map((point, i) => <li key={i}>{point}</li>)}</ul>
          ) : <p className="meeting-summary-empty">No summary was made for this meeting. The full conversation is in Transcript.</p>}
          <MeetingActionDrafts key={`action-drafts-${selected.id}`} meetingId={selected.id} useGpu={useGpu}
            heading={<>Action items{actionItems.length > 0 && <span> · {actionItems.filter(item => item.status === "done").length} of {actionItems.length} done</span>}</>}
            blocked={isRecording || importBlocked || speakerBusy} onOpenModels={onOpenActionModelSettings ?? onOpenModelSettings}
            canPlay={playable} unnamed={unnamedSpeakers(selected.turns)} onNameSpeakers={renameSpeakers}
            onOpenSpeakerNaming={() => setSpeakerNaming({ onlyUnnamed: true })}
            onSeek={ms => { setDetailView("transcript"); handleToggleFullAudio(ms / 1000, true); }}
            onAccept={async drafts => {
              const id = selected.id;
              if (actionSaving.current) throw new Error("An action item is still being saved. Try again in a moment.");
              actionSaving.current = true;
              try {
                const next = mergeActionDrafts(actionItems, drafts);
                await invoke("save_meeting_action_items", { meetingId: id, expectedActionItems: actionItems, actionItems: next });
                if (idRef.current === id) {
                  setActionItems(next);
                  setSelectedMeeting(current => current?.id === id ? { ...current, action_items: next } : current);
                }
              } finally { actionSaving.current = false; }
            }} />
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
                    <button id={`meetings-panel-button-4-${item.id}`} data-testid={`meetings-panel-button-4-${item.id}`} type="button" className="turn-clip-btn" disabled={item.evidence.needs_review || !playable}
                      onClick={() => { setDetailView("transcript"); handleToggleFullAudio(item.evidence!.start_ms / 1000, true); }}>Listen to source</button></details>}
                </li>
              ))}
            </ul>
          ) : <p className="meeting-summary-empty">No action items yet.</p>}
          <MeetingBookmarks key={`bookmarks-${selected.id}`} meetingId={selected.id} currentMs={audioCurrentTime * 1000} canPlay={playable} onSeek={ms => handleToggleFullAudio(ms / 1000, true)} onMarksChange={setBookmarkMarks} />
        </section>
        <section id="meetings-panel-transcript" data-testid="meetings-panel-transcript" className="detail-turns-section" role="tabpanel" aria-labelledby="meetings-tab-transcript" hidden={detailView !== "transcript"}>
          <AlignMeetingTiming key={`align-${selected.id}`} meetingId={selected.id}
            blocked={isRecording || importBlocked || speakerBusy || !selected.audio_path || !!selected.audio_missing}
            hasTimings={!!selected.word_timings?.length}
            onComplete={() => { if (idRef.current === selected.id) void loadMeetingDetail(); }} />
          {detailView === "transcript" && <>
            <MeetingVideo key={`video-${selected.id}`} meetingId={selected.id} sources={selected.recording_sources ?? []} currentMs={audioCurrentTime * 1000}
              playing={isPlayingAudio && isVisible && detailView === "transcript"} playbackRate={playbackSpeed} seekVersion={videoSeekVersion} />
            {blocks.length > 0 && ExcerptToolbar({ excerptMode, excerptRange, blocks, audioUnavailable: !playable,
              clipJob, clipSaved, exporting: exportingExcerpt,
              onToggle: () => { setExcerptMode(!excerptMode); setExcerptRange(null); },
              onExport: () => void exportSelectedExcerpt(),
              onCancelClip: () => clipAbort.current?.abort(),
              onReveal: () => { if (clipSaved) void invoke("reveal_file_source", { path: clipSaved.path }).catch(err => onToolbarError(selected.id, `Couldn't show the clip: ${err}`)); },
              onDismissClip: () => setClipSaved(null) })}
            <div className="turns-conversation-flow">
              {transcriptQuery.trim() && visibleBlocks.length === 0 && (
                <p id="meetings-transcript-nomatch" data-testid="meetings-transcript-nomatch" className="meeting-transcript-nomatch" role="status">No passage mentions “{transcriptQuery.trim()}”.</p>
              )}
              {Array.from({ length: Math.ceil(visibleBlocks.length / TRANSCRIPT_CHUNK) }, (_, chunk) => <div className="turns-chunk" key={chunk}>
                {visibleBlocks.slice(chunk * TRANSCRIPT_CHUNK, (chunk + 1) * TRANSCRIPT_CHUNK).map(({ block: t, index: idx }, inChunk) => {
                  const visibleIndex = chunk * TRANSCRIPT_CHUNK + inChunk;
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
              </div>)}
            </div>
          </>}
        </section>
        <section id="meetings-panel-speakers" data-testid="meetings-panel-speakers" className="meeting-speakers-panel" role="tabpanel" aria-labelledby="meetings-tab-speakers" hidden={detailView !== "speakers"}>
          <div className="meeting-panel-intro"><p>Play a sample, rename a speaker, or merge voices that belong to the same person.</p>
            {namingCandidates(selected.turns, false).length > 0 && (
              <button id="meetings-name-speakers-btn" data-testid="meetings-name-speakers-btn" type="button" className="turn-clip-btn" disabled={speakerBusy}
                onClick={() => setSpeakerNaming({ onlyUnnamed: false })}>Name speakers</button>
            )}
          </div>
          <SpeakerSuggestions meetingId={selected.id} onLabelled={() => { void loadMeetingDetail(); onMeetingsChanged(); }} />
          {selected.merges?.[0] && (
            <button id="meetings-undo-merge-btn" data-testid="meetings-undo-merge-btn" type="button" className="turn-clip-btn" disabled={speakerBusy}
              onClick={() => undoSpeakerMerge(selected.merges![0].id)}>
              Undo merge: {selected.merges[0].from_speaker_name} → {selected.merges[0].into_speaker_name}
            </button>
          )}
          <div className="meeting-speaker-cards">
            {meetingSpeakers.map((person, idx) => {
              const t = selected.turns.find(turn => turn.speaker_id === person.speaker_id && turn.snippet_path) ?? person;
              const isYou = t.channel === 0;
              const isSnippetPlaying = playingSnippetSpeakerId === `${t.speaker_id}:${t.snippet_path ?? ""}`;
              const isRenaming = renamingSpeakerId === t.speaker_id;
              const stat = speakerStats.get(t.speaker_id);
              const isBackground = t.speaker_id === "background";
              return <article className={`meeting-speaker-card${isBackground ? " meeting-speaker-card--background" : ""}`} key={t.speaker_id} data-tone={stat?.tone ?? 0}>
                {isBackground && <p className="meeting-speaker-background-note" data-testid="speaker-background-note">Background noise: not a person in the meeting. These lines are hidden from the transcript by default and left out of action items.</p>}
                <div className="meeting-speaker-card-heading"><div className="turn-speaker-avatar">{isYou && !myName ? "YOU" : speakerInitials(who(t.speaker_name))}</div>
                  {isRenaming ? (
                    <input id={`meetings-speaker-rename-input-${idx}`} data-testid={`meetings-speaker-rename-input-${idx}`} type="text"
                      aria-label="Speaker name (Enter to save, Escape to cancel)" value={speakerNewName}
                      onChange={e => setSpeakerNewName(e.target.value)}
                      onKeyDown={e => { if (e.key === "Enter") void handleRenameSpeaker(t.speaker_id); if (e.key === "Escape") setRenamingSpeakerId(null); }}
                      autoFocus />
                  ) : <strong className="turn-speaker-name">{who(t.speaker_name)}</strong>}
                  {isRenaming && (
                    <label className="meeting-speaker-oneoff" htmlFor={`meetings-speaker-oneoff-${idx}`}>
                      <input type="checkbox" id={`meetings-speaker-oneoff-${idx}`} data-testid={`meetings-speaker-oneoff-${idx}`}
                        checked={speakerOneOff} onChange={e => setSpeakerOneOff(e.target.checked)} />
                      <span>One-off: this meeting only, don't remember their voice</span>
                    </label>
                  )}
                  <span>{selected.turns.filter(turn => turn.speaker_id === t.speaker_id).length} segments{stat ? ` · ${formatDurationMs(stat.talkMs)}` : ""}</span>
                </div>
                {stat && <div className="meeting-speaker-share" aria-label={`${Math.round(stat.share * 100)}% of talk time`}><span style={{ width: `${Math.max(2, stat.share * 100)}%` }} /></div>}
                <div className="meeting-speaker-card-actions">
                  {!isYou && t.snippet_path && (
                    <button id={`meetings-play-snippet-btn-${idx}`} data-testid={`meetings-play-snippet-btn-${idx}`} type="button" className={`turn-clip-btn ${isSnippetPlaying ? "playing" : ""}`}
                      onClick={() => playSnippet(t.speaker_id, t.snippet_path)} title="Play a 3-second speaker preview; overlapping voices may also be audible">
                      {isSnippetPlaying ? <IconStop size={11} /> : <IconPlay size={11} />}
                      <span>{isSnippetPlaying ? "Stop sample" : "Play sample"}</span>
                    </button>
                  )}
                  {!isYou && t.speaker_id !== "background" && <button id={`meetings-compare-samples-${t.speaker_id}`} data-testid={`meetings-compare-samples-${t.speaker_id}`} type="button" className="turn-clip-btn" aria-label={`Compare voice samples for ${t.speaker_name}`}
                    onClick={() => { stopSnippetAudio(); stopFullAudio(); setPreviewSpeaker({ id: t.speaker_id, name: t.speaker_name, path: t.snippet_path }); }}>Compare samples</button>}
                  <select id={`meetings-merge-select-${t.speaker_id}`} data-testid={`meetings-merge-select-${t.speaker_id}`} aria-label={`Merge ${t.speaker_name} into`} className="turn-merge-select"
                    value="" disabled={speakerBusy} onChange={e => { if (e.target.value) mergeSpeakers(t.speaker_id, e.target.value); }}>
                    <option value="">Merge into…</option>
                    {t.speaker_id !== "background" && <option value="background">Background noise</option>}
                    {meetingSpeakers.filter(other => other.speaker_id !== t.speaker_id && other.speaker_id !== "background").map(other => <option key={other.speaker_id} value={other.speaker_id}>{other.speaker_name}</option>)}
                  </select>
                  {!isYou && t.speaker_id !== "background" && (
                    <button id={`meetings-rename-speaker-btn-${idx}`} data-testid={`meetings-rename-speaker-btn-${idx}`} type="button" className="turn-clip-btn"
                      onClick={() => { if (isRenaming) void handleRenameSpeaker(t.speaker_id); else { setRenamingSpeakerId(t.speaker_id); setSpeakerNewName(t.speaker_name); setSpeakerOneOff(false); } }}
                      title="Rename speaker">
                      {isRenaming ? <IconCheck size={11} /> : <IconEdit size={11} />}<span>{isRenaming ? "Save name" : "Rename"}</span>
                    </button>
                  )}
                </div>
              </article>;
            })}
          </div>
        </section>
        <MeetingToolsTab meeting={selected} hidden={detailView !== "tools"} onBack={() => setDetailView("summary")} onDelete={() => onDelete(selected)}
          speechModels={speechModels} meetingModelId={meetingModelId} recommendedModelId={recommendedModelId} onChooseModel={onChooseModel}
          busy={speakerBusy} blocked={importBlocked || isRecording} speakerHint={speakerHint} onSpeakerHint={setSpeakerHint}
          confirmRerun={confirmRerun} onConfirmRerun={setConfirmRerun} onReseparate={reseparate} onReprocess={reprocess}
          canPlay={!audioFailed} onPlayFrom={seconds => handleToggleFullAudio(seconds, true)}
          positionMs={Math.round(audioCurrentTime * 1000)} onTrim={trimMeeting} />
      </div>
      {playable && (
        <MeetingAudioDock playing={isPlayingAudio} currentTime={audioCurrentTime} duration={audioDuration}
          meetingDurationMs={selected.duration_ms} bookmarkMarks={bookmarkMarks} volume={playbackVolume} speed={playbackSpeed}
          onToggle={() => handleToggleFullAudio()} onScrub={handleScrubAudio} onVolume={changeVolume} onCycleSpeed={cycleSpeed} />
      )}
      <Menu anchorPoint={passageMenu} open={!!passageMenu && !!blocks[passageMenu.index]} onClose={() => setPassageMenu(null)} label="Passage actions">
        {passageMenu && blocks[passageMenu.index] && PassageMenuItems({
          block: blocks[passageMenu.index], menu: passageMenu, passageAudio, clipJob: !!clipJob, assignBusy: speakerBusy,
          onClose: () => setPassageMenu(null), onPlay: ms => handleToggleFullAudio(ms / 1000, true), onCopyText: text => onCopyText(text, "selection"),
          onCopyPassage: () => { if (passageMenu) void copyTurn(blocks[passageMenu.index].speaker_name, blocks[passageMenu.index].text, passageMenu.index); },
          onClip: kind => { if (passageMenu) void saveClip(passageMenu.index, kind); },
          onAssign: () => { if (passageMenu) { setAssignBlock(passageMenu.index); setAssignPerson(""); setAssignName(""); setAssignAll(false); } },
          onSpeakers: () => setDetailView("speakers"),
        })}
      </Menu>
    </div>
  );
}

function getPlatformColor(platform: string) {
  return getPlatformMeta(platform).color;
}
function platformLabel(platform: string) {
  return getPlatformMeta(platform).label;
}

function transcriptionLabel(selected: MeetingDetailRecord) {
  const full = MODELS.find(model => model.id === selected.transcription_model)?.name || selected.transcription_model;
  return full ? (
    <span className="detail-meta-item meeting-transcription-model" data-testid="meeting-transcription-model" title={`Transcribed with ${full}`}>
      {engineShortName(selected.transcription_model) ?? full}
    </span>
  ) : null;
}

function ExcerptToolbar({ excerptMode, excerptRange, blocks, audioUnavailable, clipJob, clipSaved, exporting, onToggle, onExport, onCancelClip, onReveal, onDismissClip }: {
  excerptMode: boolean;
  excerptRange: [number, number] | null;
  blocks: { start_ms: number; end_ms: number }[];
  audioUnavailable: boolean;
  clipJob: { kind: "audio" | "video"; progress: number; name: string } | null;
  clipSaved: { path: string; name: string } | null;
  exporting: boolean;
  onToggle: () => void;
  onExport: () => void;
  onCancelClip: () => void;
  onReveal: () => void;
  onDismissClip: () => void;
}) {
  const lo = excerptRange ? Math.min(...excerptRange) : -1, hi = excerptRange ? Math.max(...excerptRange) : -1;
  const count = excerptRange ? hi - lo + 1 : 0;
  const status = !excerptRange
    ? "Pick the first passage, then the last."
    : count === 1
      ? `1 passage · ${formatSeconds(blocks[lo].start_ms / 1000)} — pick the last one to extend`
      : `${count} passages · ${formatSeconds(blocks[lo].start_ms / 1000)}–${formatSeconds(blocks[hi].end_ms / 1000)}`;
  return (
    <div className={`excerpt-toolbar${excerptMode ? " excerpt-toolbar--active" : ""}`}>
      <button id="excerpt-select" data-testid="excerpt-select" type="button" className="excerpt-toggle" aria-pressed={excerptMode} onClick={onToggle}>
        {excerptMode ? <><IconX size={11} /> Cancel</> : <><IconDownloadFile size={12} /> Select excerpt</>}
      </button>
      {excerptMode && <span id="meetings-panel-span-5" data-testid="meetings-panel-span-5" className="excerpt-status" role="status">{status}{audioUnavailable && <span className="excerpt-note"> · Export needs this meeting's recording, which is unavailable.</span>}</span>}
      {(clipJob || clipSaved) && <span className="clip-status" role="status" id="clip-status" data-testid="clip-status">
        {clipJob ? <>
          <span className="clip-status-text">{clipJob.kind === "video" ? `Making video clip… ${Math.round(clipJob.progress * 100)}%` : "Saving audio clip…"}</span>
          {clipJob.kind === "video" && <span className="clip-status-bar" aria-hidden="true"><span style={{ width: `${Math.round(clipJob.progress * 100)}%` }} /></span>}
          {clipJob.kind === "video" && <button type="button" id="clip-cancel" data-testid="clip-cancel" onClick={onCancelClip}>Cancel</button>}
        </> : clipSaved && <>
          <IconCheck size={12} aria-hidden="true" /><span className="clip-status-text">Saved {clipSaved.name}</span>
          <button type="button" id="clip-reveal" data-testid="clip-reveal" onClick={onReveal}>Show in folder</button>
          <button type="button" id="clip-dismiss" data-testid="clip-dismiss" aria-label="Dismiss" onClick={onDismissClip}><IconX size={11} /></button>
        </>}
      </span>}
      {excerptMode && <button id="excerpt-export" data-testid="excerpt-export" type="button" className="excerpt-export" disabled={!excerptRange || exporting || audioUnavailable} onClick={onExport}>{exporting ? "Exporting…" : "Export .zip"}</button>}
    </div>
  );
}

function PassageMenuItems({ block, menu, passageAudio, clipJob, assignBusy, onClose, onPlay, onCopyText, onCopyPassage, onClip, onAssign, onSpeakers }: {
  block: { start_ms: number; speaker_name: string; text: string };
  menu: { wordMs: number | null; selected: string; clipOnly?: boolean; index: number };
  passageAudio: boolean;
  clipJob: boolean;
  assignBusy: boolean;
  onClose: () => void;
  onPlay: (ms: number) => void;
  onCopyText: (text: string) => void;
  onCopyPassage: () => void;
  onClip: (kind: "audio" | "video") => void;
  onAssign: () => void;
  onSpeakers: () => void;
}) {
  const at = menu.wordMs ?? block.start_ms;
  const run = (action: () => void) => () => { onClose(); action(); };
  const glyph = (Glyph: typeof IconCopy) => <Glyph size={13} className="app-menu-icon" aria-hidden="true" />;
  const clipItems = <>
    <button type="button" role="menuitem" id="passage-menu-clip-video" data-testid="passage-menu-clip-video" disabled={!passageAudio || clipJob}
      title={passageAudio ? undefined : "This meeting has no recording to clip"}
      onClick={run(() => onClip("video"))}>{glyph(IconVideo)}<span>Save video clip…</span><span className="app-menu-hint">MP4</span></button>
    <button type="button" role="menuitem" id="passage-menu-clip-audio" data-testid="passage-menu-clip-audio" disabled={!passageAudio || clipJob}
      title={passageAudio ? undefined : "This meeting has no recording to clip"}
      onClick={run(() => onClip("audio"))}>{glyph(IconDownloadFile)}<span>Save audio clip…</span><span className="app-menu-hint">WAV</span></button>
  </>;
  if (menu.clipOnly) return clipItems;
  return <>
    <button type="button" role="menuitem" id="passage-menu-play" data-testid="passage-menu-play" disabled={!passageAudio}
      title={passageAudio ? undefined : "This meeting has no recording to play"}
      onClick={run(() => onPlay(at))}>
      {glyph(IconPlay)}<span>{menu.wordMs !== null ? "Play from this word" : "Play from here"}</span><span className="app-menu-hint">{formatSeconds(Math.round(at / 1000))}</span>
    </button>
    <div className="app-menu-separator" role="separator" />
    {menu.selected && <button type="button" role="menuitem" id="passage-menu-copy-selection" data-testid="passage-menu-copy-selection"
      onClick={run(() => onCopyText(menu.selected))}>{glyph(IconCopy)}<span>Copy selection</span></button>}
    <button type="button" role="menuitem" id="passage-menu-copy" data-testid="passage-menu-copy"
      onClick={run(onCopyPassage)}>{glyph(IconCopy)}<span>Copy passage</span></button>
    <div className="app-menu-separator" role="separator" />
    {clipItems}
    <div className="app-menu-separator" role="separator" />
    <button type="button" role="menuitem" id="passage-menu-assign" data-testid="passage-menu-assign" disabled={assignBusy}
      onClick={run(onAssign)}>{glyph(IconUser)}<span>Assign speaker…</span></button>
    <button type="button" role="menuitem" id="passage-menu-speakers" data-testid="passage-menu-speakers"
      onClick={run(onSpeakers)}>{glyph(IconUsers)}<span>Manage speakers</span></button>
  </>;
}
