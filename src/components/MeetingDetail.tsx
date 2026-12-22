import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import {
  IconCheck, IconChevronDown, IconCopy, IconDownloadFile, IconEdit, IconExternalLink, IconSearch, IconVideo,
} from "./Icons";
import { MeetingAudioDock } from "./MeetingAudioDock";
import { MeetingDetailSpeakersTab, type SpeakerStat } from "./MeetingDetailSpeakersTab";
import { MeetingDetailSummaryTab } from "./MeetingDetailSummaryTab";
import { MeetingDetailTranscriptTab } from "./MeetingDetailTranscriptTab";
import { MeetingTags } from "./MeetingTags";
import { MeetingToolsTab, type RerunCommand } from "./MeetingToolsTab";
import { Presence } from "./Presence";
import { SpeakerNamingDialog } from "./SpeakerNamingDialog";
import { SpeakerPreviewModal } from "./SpeakerPreviewModal";
import { DeviceChip } from "./DeviceChip";
import { MODELS } from "./settings/types";
import type { ActionItem, MeetingDetailRecord } from "../types/meetings";
import type { TrimReport } from "./MeetingTrimCard";
import type { ExportFormat } from "./MeetingMenu";
import type { SpeechModelChoice } from "../utils/meetingModel";
import { useMeetingAudio } from "../hooks/useMeetingAudio";
import { useMeetingTitleSuggestion } from "../hooks/useMeetingTitleSuggestion";
import { usePresence } from "../hooks/usePresence";
import { useSlidingIndicator } from "../hooks/useSlidingIndicator";
import { conversationBlocks, speakerCountHint } from "../utils/meetingTimeline";
import { shownName, useMyName } from "../utils/myName";
import { formatDurationMs, formatSeconds } from "../utils/formatTime";
import { createMeetingShortcutReader } from "../utils/meetingShortcuts";
import { serialTasks } from "../utils/serialTasks";
import { engineShortName } from "../utils/modelDisplay";
import { log } from "../utils/log";
import { getPlatformMeta, namingCandidates, SPEAKER_TONE_COUNT } from "./MeetingsPanelParts";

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
  meetingId: number;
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
  /** The jump was made: it must not play again if this page is rebuilt. */
  onJumpHandled: (nonce: number) => void;
  moreAnchorRef: React.RefObject<HTMLButtonElement | null>;
  detailMenuOpen: boolean;
  onOpenDetailMenu: () => void;
  onCopyTranscript: (meeting: MeetingDetailRecord) => void;
  onExport: (format: ExportFormat, target: { id: number; title: string }) => void;
  onCopyText: (text: string, what: string) => void;
  snapshotRef: React.MutableRefObject<OpenMeetingSnapshot | null>;
  commandsRef: React.MutableRefObject<DetailCommands | null>;
}

export function meetingSummaryText(meeting: MeetingDetailRecord, items: ActionItem[], who: (name: string) => string = name => name) {
  return [
    meeting.title,
    ...(meeting.summary.length ? ["", "Summary", ...meeting.summary.map(point => `- ${point}`)] : []),
    ...(items.length ? ["", "Action items", ...items.map(item =>
      `- [${item.status === "done" ? "x" : " "}] ${item.assignee && item.assignee !== "Unassigned" ? `${who(item.assignee)}: ` : ""}${item.task}`)] : []),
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
    onImportProcessingChange, onOpenModelSettings, onOpenActionModelSettings, jump, onJumpHandled, moreAnchorRef,
    detailMenuOpen, onOpenDetailMenu, onCopyTranscript, onExport, onCopyText, snapshotRef, commandsRef,
  } = props;
  const [selectedMeeting, setSelectedMeeting] = useState<MeetingDetailRecord | null>(null);
  const [loadingDetail, setLoadingDetail] = useState(true);
  const [loadError, setLoadError] = useState("");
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
      setLoadError("");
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
      if (request === detailRequestRef.current) {
        log.error("Failed to load meeting detail:", err);
        setLoadError(String(err));
      }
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
  useEffect(() => { setActionItems(record?.action_items ?? []); }, [record?.id, record?.action_items]);
  const [speakerHint, setSpeakerHint] = useState("");
  const [speakerBusy, setSpeakerBusy] = useState(false);
  const [confirmRerun, setConfirmRerun] = useState<RerunCommand | null>(null);
  const speakerMutation = useRef(false);
  const [transcriptQuery, setTranscriptQuery] = useState("");
  const [previewSpeaker, setPreviewSpeaker] = useState<{ id: string; name: string; path?: string | null } | null>(null);
  const [speakerNaming, setSpeakerNaming] = useState<{ onlyUnnamed: boolean } | null>(null);
  const [titleJustSet, setTitleJustSet] = useState(false);
  const [copiedTranscript, setCopiedTranscript] = useState(false);
  const [exportedNotes, setExportedNotes] = useState(false);
  const [bookmarkMarks, setBookmarkMarks] = useState<number[]>([]);
  const [hideBackground, setHideBackground] = useState(() => { try { return localStorage.getItem(HIDE_BACKGROUND_KEY) !== "0"; } catch { return true; } });
  const titleEditCancelled = useRef(false);
  useEffect(() => {
    setSpeakerHint(""); setConfirmRerun(null); setDetailView("summary");
    setTranscriptQuery(""); setPreviewSpeaker(null); setSpeakerNaming(null);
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
  // Real speakers only, as in the legend and the Speakers tab: "Background noise" is not a speaker.
  // The stored count (until the turns load) still includes it.
  const realSpeakerCount = record?.turns?.length
    ? meetingSpeakers.filter(person => person.speaker_id !== "background").length
    : record?.speaker_count ?? 0;
  const speakerStats = useMemo(() => {
    const stats = new Map<string, SpeakerStat>();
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
    return q ? all.filter(({ block }) => [block.text, block.speaker_name, shownName(block.speaker_name, myName)].some(field => field.toLowerCase().includes(q))) : all;
  }, [blocks, transcriptQuery, hideBackground, myName]);

  const titleSuggestion = useMeetingTitleSuggestion(meetingId, useGpu);
  const suggestionShown = titleSuggestion.suggestion.status !== "idle";
  const suggestionPresence = usePresence(suggestionShown);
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
  const rerunMeeting = (command: RerunCommand, hint: string) => {
    let expectedSpeakers: number | null;
    try { expectedSpeakers = speakerCountHint(hint); }
    catch (error) { onToolbarError(meetingId, String(error)); return; }
    void runSpeakerChange(() => invoke(command, { meetingId, expectedSpeakers, modelId: meetingModelId, useGpu }), true);
  };
  const reseparate = (hint: string) => rerunMeeting("reseparate_meeting_speakers", hint);
  const reprocess = (hint: string) => rerunMeeting("reprocess_meeting", hint);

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
    onJumpHandled(jump.nonce);
  // eslint-disable-next-line react-hooks/exhaustive-deps -- applies each jump once, when its meeting is loaded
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
    // Before the first play the player has no length yet: the meeting's stands in.
    else handleScrubAudio(Math.min(Math.max(0, audioCurrentTime + (action === "forward" ? 10 : -10)), audioDuration || record.duration_ms / 1000));
  };
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => shortcutHandler.current(e);
    if (typeof window === "undefined" || typeof window.addEventListener !== "function") return;
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const handleSaveTitle = async (chosen?: string) => {
    const typed = chosen ?? editingTitle;
    if (!record) return;
    if (!typed.trim()) {
      // A meeting can't be untitled: put the saved (or saving) title back.
      titleDraft.current = null;
      setEditingTitle(titleRequests.current.get(record.id)?.title ?? record.title);
      return;
    }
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

  const handleSummarySaved = (id: number, points: string[]) => {
    if (idRef.current === id) setSelectedMeeting(prev => prev?.id === id ? { ...prev, summary: points } : prev);
  };

  const handleActionItemsChange = (id: number, items: ActionItem[], commitToRecord: boolean) => {
    if (idRef.current !== id) return;
    setActionItems(items);
    if (commitToRecord) setSelectedMeeting(current => current?.id === id ? { ...current, action_items: items } : current);
  };

  const handleAssignTurnIds = async (turnIds: number[], speakerId: string | null, newName: string | null, onSuccess: () => void) => {
    const current = selectedMeetingRef.current;
    if (!current || speakerMutation.current) return;
    const id = current.id;
    speakerMutation.current = true; setSpeakerBusy(true);
    let failed: unknown = null;
    try {
      await invoke("assign_meeting_turns", { meetingId: id, turnIds, speakerId, newName });
      if (alive.current && idRef.current === id) onSuccess();
    } catch (error) { failed = error; }
    finally { speakerMutation.current = false; if (alive.current) setSpeakerBusy(false); }
    await settleSpeakerWrite(id, failed);
  };

  const handleRenameSpeaker = async (speakerId: string, newName: string, oneOff: boolean, onSuccess: () => void) => {
    if (speakerMutation.current) { onToolbarError(meetingId, "Still saving the last speaker change. Try again in a moment."); return; }
    if (!record || !newName.trim()) { onSuccess(); return; }
    const id = record.id;
    speakerMutation.current = true;
    setSpeakerBusy(true);
    let failed: unknown = null;
    try {
      await invoke("rename_speaker", { meetingId: id, speakerId, newName: newName.trim(), updateVault: !oneOff });
      if (alive.current && idRef.current === id) onSuccess();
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

  /** The naming dialog's merges: a failure is thrown, so the dialog stays on that speaker and says why. */
  const mergeFromNaming = async (speakerId: string, intoSpeakerId: string) => {
    if (!record) return;
    if (speakerMutation.current) throw new Error("Speakers are still being updated. Try again in a moment.");
    const id = record.id;
    speakerMutation.current = true;
    setSpeakerBusy(true);
    try {
      await invoke("merge_meeting_speakers", { meetingId: id, fromSpeakerId: speakerId, intoSpeakerId });
      if (alive.current && idRef.current === id) await loadMeetingDetail();
      else onReloadIfCurrent(id);
      onMeetingsChanged();
    } finally { speakerMutation.current = false; if (alive.current) setSpeakerBusy(false); }
  };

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
    const failed = !loadingDetail && !!loadError;
    return (
      <div className="meeting-detail-card" onPointerDown={holdScroll} onWheel={holdScroll} onTouchMove={holdScroll}>
        {failed && <div className="detail-top-row">
          <button id="meetings-detail-back-btn" data-testid="meetings-detail-back-btn" type="button" className="detail-back-btn" onClick={onBack} title="Back to all meetings">
            <IconChevronDown style={{ transform: "rotate(90deg)" }} size={13} /><span>Meetings</span>
          </button>
        </div>}
        {toolbarError && <p id="meetings-toolbar-error" data-testid="meetings-toolbar-error" className="detail-toolbar-error" role="alert">{toolbarError}</p>}
        <div className="meeting-detail-empty">
          {loadingDetail && isVisible ? "Loading meeting transcript..." : failed ? <>
            <IconVideo size={36} style={{ opacity: 0.2 }} />
            <h4>Couldn't open this meeting</h4>
            <p id="meeting-detail-load-error" data-testid="meeting-detail-load-error" role="alert" style={{ fontSize: "12px", maxWidth: "260px" }}>{loadError}</p>
            <button id="meetings-detail-retry" data-testid="meetings-detail-retry" type="button" className="turn-clip-btn" onClick={() => void loadMeetingDetail()}>Try again</button>
          </> : <>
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
        onMerge={mergeFromNaming}
        onBackground={speakerId => mergeFromNaming(speakerId, "background")}
        onClose={() => setSpeakerNaming(null)} />}</Presence>
      <div className="detail-top-row">
        <button id="meetings-detail-open-back-btn" data-testid="meetings-detail-back-btn" type="button" className="detail-back-btn" onClick={onBack} title="Back to all meetings">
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
                  title="Let Taurscribe Actions suggest a name from the transcript">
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
          {toolbarError && <p id="meetings-detail-toolbar-error" data-testid="meetings-toolbar-error" className="detail-toolbar-error" role="alert">{toolbarError}</p>}
          <div className="detail-meta-row">
            <span className="detail-meta-item detail-meta-platform" style={{ "--platform": getPlatformColor(selected.platform) } as React.CSSProperties}>
              <i aria-hidden="true" />
              {isWebUrl(selected.url) ? (
                <a href={selected.url} target="_blank" rel="noopener noreferrer" className="detail-platform-url-link" title={selected.url}>
                  {platformLabel(selected.platform)}
                  <IconExternalLink size={11} />
                </a>
              ) : platformLabel(selected.platform)}
            </span>
            <span className="detail-meta-item">{new Date(selected.created_at).toLocaleDateString(undefined, { month: "short", day: "numeric" })}, {new Date(selected.created_at).toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" })}</span>
            <span className="detail-meta-item">{formatDurationMs(selected.duration_ms)}</span>
            <DeviceChip origin={selected.origin_device} className="detail-meta-item" />
            <span className="detail-meta-item">{realSpeakerCount} {realSpeakerCount === 1 ? "speaker" : "speakers"}</span>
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
          // Not from a field inside (the transcript search): there these keys move the caret.
          const target = e.target as HTMLElement | null;
          if (target && (["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName) || target.isContentEditable)) return;
          e.preventDefault();
          const views = ["summary", "transcript", "speakers"] as const;
          const current = Math.max(0, views.indexOf(detailView as typeof views[number]));
          const next = e.key === "Home" ? 0 : e.key === "End" ? 2 : (current + (e.key === "ArrowRight" ? 1 : 2)) % 3;
          showDetailView(views[next]);
          if (typeof document !== "undefined") document.getElementById(`meetings-tab-${views[next]}`)?.focus();
        }}>
          <span className="meeting-tab-indicator" aria-hidden="true" style={{ transform: `translate(${tabIndicator.left}px, ${tabIndicator.bottom - 1}px) scaleX(${tabIndicator.width / 100})`, opacity: tabIndicator.ready && detailView !== "tools" ? 1 : 0 }} />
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
        <MeetingDetailSummaryTab
          meeting={selected} hidden={detailView !== "summary"} useGpu={useGpu} actionItems={actionItems}
          isRecording={isRecording} importBlocked={importBlocked} speakerBusy={speakerBusy} playable={playable}
          audioCurrentTime={audioCurrentTime} who={who} onOpenModels={onOpenActionModelSettings ?? onOpenModelSettings}
          onSummarySaved={handleSummarySaved} onActionItemsChange={handleActionItemsChange} onNameSpeakers={renameSpeakers}
          onOpenSpeakerNaming={() => setSpeakerNaming({ onlyUnnamed: true })}
          onSeekTranscript={ms => { setDetailView("transcript"); handleToggleFullAudio(ms / 1000, true); }}
          onSeekBookmark={ms => handleToggleFullAudio(ms / 1000, true)}
          onBookmarkMarksChange={setBookmarkMarks} onToolbarError={onToolbarError} />
        <MeetingDetailTranscriptTab
          meeting={selected} active={detailView === "transcript"} isVisible={isVisible}
          blocks={blocks} visibleBlocks={visibleBlocks} meetingSpeakers={meetingSpeakers} transcriptQuery={transcriptQuery}
          myName={myName} toneOf={toneOf} isRecording={isRecording} importBlocked={importBlocked} speakerBusy={speakerBusy}
          playable={playable} isPlayingAudio={isPlayingAudio} audioCurrentTime={audioCurrentTime}
          playbackSpeed={playbackSpeed} videoSeekVersion={videoSeekVersion}
          transcriptScrollRef={transcriptScroll} timelineRefs={timelineRefs} manualScrollUntilRef={manualScrollUntil}
          scrolledBlockRef={scrolledBlock} scrollToPassage={scrollToPassage}
          onPlayFrom={seconds => handleToggleFullAudio(seconds, true)} onShowSpeakers={() => setDetailView("speakers")}
          onAssignTurnIds={handleAssignTurnIds}
          onAligned={() => { if (idRef.current === selected.id) void loadMeetingDetail(); }}
          onCopyText={onCopyText} onToolbarError={onToolbarError} />
        <MeetingDetailSpeakersTab
          meeting={selected} hidden={detailView !== "speakers"} isVisible={isVisible}
          meetingSpeakers={meetingSpeakers} speakerStats={speakerStats} myName={myName} who={who}
          speakerBusy={speakerBusy} playingSnippetSpeakerId={playingSnippetSpeakerId}
          onPlaySnippet={playSnippet}
          onCompareSamples={speaker => { stopSnippetAudio(); stopFullAudio(); setPreviewSpeaker(speaker); }}
          onMergeSpeakers={mergeSpeakers} onUndoMerge={undoSpeakerMerge}
          onRenameSpeaker={handleRenameSpeaker}
          onOpenSpeakerNaming={() => setSpeakerNaming({ onlyUnnamed: false })}
          onSuggestionLabelled={() => { void loadMeetingDetail(); onMeetingsChanged(); }} />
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
    </div>
  );
}

function getPlatformColor(platform: string) {
  return getPlatformMeta(platform).color;
}
function platformLabel(platform: string) {
  return getPlatformMeta(platform).label;
}
/** Only http(s) meeting links are clickable: a synced or imported URL could
 *  carry `javascript:`, `file:` or an OS protocol handler. */
function isWebUrl(url: string | null | undefined): url is string {
  if (!url) return false;
  try {
    const { protocol } = new URL(url);
    return protocol === "https:" || protocol === "http:";
  } catch {
    return false;
  }
}

function transcriptionLabel(selected: MeetingDetailRecord) {
  const full = MODELS.find(model => model.id === selected.transcription_model)?.name || selected.transcription_model;
  return full ? (
    <span className="detail-meta-item meeting-transcription-model" data-testid="meeting-transcription-model" title={`Transcribed with ${full}`}>
      {engineShortName(selected.transcription_model) ?? full}
    </span>
  ) : null;
}
