import { useEffect, useMemo, useRef, useState, type MutableRefObject, type RefObject } from "react";
import { invoke } from "@tauri-apps/api/core";
import { IconCheck, IconCopy, IconDownloadFile, IconPlay, IconUser, IconUsers, IconVideo, IconX } from "../shared/Icons";
import { AlignMeetingTiming } from "./AlignMeetingTiming";
import { MeetingVideo } from "./MeetingVideo";
import { Menu } from "../shared/Menu";
import { TranscriptPassage, type AssignForm, type PassageActions } from "./TranscriptPassage";
import { highlightMatches } from "./MeetingsPanelParts";
import { MEETING_KEYS } from "../settings/types";
import { settingsStore } from "../settings/store";
import { useHoldViews } from "../shared/useWindowParked";
import type { DiarizedTurn, MeetingDetailRecord } from "../shared/types/meetings";
import { conversationBlocks, spokenAt, wordAt, wordsForTurn } from "./meetingTimeline";

type ConversationBlock = ReturnType<typeof conversationBlocks>[number];
import { clipFileName, clipPathHeader, renderClipVideo } from "./clipVideo";
import { formatSeconds } from "../shared/formatTime";
import { copyText as copyToClipboard } from "../shared/clipboard";
import { shownName } from "./myName";

const NO_WORDS: never[] = [];
/** Passages per `.turns-chunk`: off-screen chunks skip style and layout
 *  (content-visibility), so a window resize that crosses a CSS breakpoint
 *  restyles a few dozen chunks instead of every passage of a long meeting. */
const TRANSCRIPT_CHUNK = 40;

interface MeetingDetailTranscriptTabProps {
  meeting: MeetingDetailRecord;
  active: boolean;
  isVisible: boolean;
  blocks: ConversationBlock[];
  visibleBlocks: { block: ConversationBlock; index: number }[];
  meetingSpeakers: DiarizedTurn[];
  transcriptQuery: string;
  myName: string;
  toneOf: (speakerId: string) => number;
  isRecording: boolean;
  importBlocked: boolean;
  speakerBusy: boolean;
  playable: boolean;
  isPlayingAudio: boolean;
  audioCurrentTime: number;
  playbackSpeed: number;
  videoSeekVersion: number;
  transcriptScrollRef: RefObject<HTMLDivElement | null>;
  timelineRefs: MutableRefObject<Map<number, HTMLDivElement>>;
  manualScrollUntilRef: MutableRefObject<number>;
  scrolledBlockRef: MutableRefObject<number>;
  scrollToPassage: (index: number) => void;
  onPlayFrom: (seconds: number) => void;
  onShowSpeakers: () => void;
  onAssignTurnIds: (turnIds: number[], speakerId: string | null, newName: string | null, onSuccess: () => void) => Promise<void>;
  onAligned: () => void;
  onCopyText: (text: string, what: string) => void;
  onToolbarError: (meetingId: number, message: string) => void;
}

export function MeetingDetailTranscriptTab({
  meeting, active, isVisible, blocks, visibleBlocks, meetingSpeakers, transcriptQuery, myName, toneOf,
  isRecording, importBlocked, speakerBusy, playable, isPlayingAudio, audioCurrentTime, playbackSpeed,
  videoSeekVersion, transcriptScrollRef, timelineRefs, manualScrollUntilRef, scrolledBlockRef, scrollToPassage,
  onPlayFrom, onShowSpeakers, onAssignTurnIds, onAligned, onCopyText, onToolbarError,
}: MeetingDetailTranscriptTabProps) {
  const silenceRefs = useRef<Map<number, HTMLDivElement>>(new Map());
  const scrolledSilence = useRef(-1);
  const [assignBlock, setAssignBlock] = useState<number | null>(null);
  const [assignPerson, setAssignPerson] = useState("");
  const [assignName, setAssignName] = useState("");
  const [assignAll, setAssignAll] = useState(false);
  const [excerptMode, setExcerptMode] = useState(false);
  const [excerptRange, setExcerptRange] = useState<[number, number] | null>(null);
  const [exportingExcerpt, setExportingExcerpt] = useState(false);
  const excerptBusy = useRef(false);
  const [clipJob, setClipJob] = useState<{ kind: "audio" | "video"; progress: number; name: string } | null>(null);
  const [clipSaved, setClipSaved] = useState<{ path: string; name: string } | null>(null);
  const clipAbort = useRef<AbortController | null>(null);
  const [passageMenu, setPassageMenu] = useState<{ index: number; x: number; y: number; wordMs: number | null; selected: string; clipOnly?: boolean } | null>(null);
  const [copiedTurn, setCopiedTurn] = useState<number | null>(null);
  useHoldViews(!!clipJob || exportingExcerpt);
  const meetingIdRef = useRef(meeting.id);
  meetingIdRef.current = meeting.id;

  useEffect(() => {
    setAssignBlock(null);
    setPassageMenu(null);
    setExcerptRange(null);
    setExcerptMode(false);
    clipAbort.current?.abort();
    setClipSaved(null);
  }, [meeting.id, isVisible]);

  useEffect(() => () => { clipAbort.current?.abort(); }, []);

  // The same meeting can come back with fewer passages (speaker merge, trim,
  // sync refresh): drop a selection that now points past the end.
  if (excerptRange && Math.max(...excerptRange) >= blocks.length) setExcerptRange(null);
  if (assignBlock !== null && assignBlock >= blocks.length) setAssignBlock(null);

  const activeBlock = blocks.findIndex(t => spokenAt(t.intervals, audioCurrentTime));
  const activeSilenceBefore = !transcriptQuery.trim() ? blocks.findIndex((block, index) => index > 0
    && block.start_ms - blocks[index - 1].end_ms >= 1400
    && audioCurrentTime * 1000 >= blocks[index - 1].end_ms
    && audioCurrentTime * 1000 < block.start_ms) : -1;

  const turnsOfMeeting = meeting.turns;
  const blockWords = useMemo(
    () => active ? blocks.map(b => b.sourceIndices.flatMap(i => {
      const turn = turnsOfMeeting[i];
      const turnId = meeting.turn_ids?.[i];
      const measured = meeting.word_timings?.find(t => t.turn_id === turnId)?.words;
      return turn ? wordsForTurn(turn, measured) : [];
    })) : [],
    [blocks, turnsOfMeeting, meeting.word_timings, meeting.turn_ids, active],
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
    if (isPlayingAudio && activeBlock >= 0 && scrolledBlockRef.current !== activeBlock && Date.now() >= manualScrollUntilRef.current) {
      scrolledBlockRef.current = activeBlock;
      scrollToPassage(activeBlock);
    }
  }, [activeBlock, isPlayingAudio, audioCurrentTime, scrollToPassage, scrolledBlockRef, manualScrollUntilRef]);

  useEffect(() => {
    if (activeSilenceBefore < 0) { scrolledSilence.current = -1; return; }
    if (!isPlayingAudio || scrolledSilence.current === activeSilenceBefore || Date.now() < manualScrollUntilRef.current) return;
    const pane = transcriptScrollRef.current, marker = silenceRefs.current.get(activeSilenceBefore);
    if (!pane || !marker) return;
    scrolledSilence.current = activeSilenceBefore;
    const p = pane.getBoundingClientRect(), m = marker.getBoundingClientRect();
    pane.scrollTo({ top: pane.scrollTop + m.top - (p.top + p.height * .55), behavior: "smooth" });
  }, [activeSilenceBefore, isPlayingAudio, transcriptScrollRef, manualScrollUntilRef]);

  useEffect(() => {
    if (!isPlayingAudio || activeWord < 0 || Date.now() < manualScrollUntilRef.current) return;
    const pane = transcriptScrollRef.current;
    const word = pane?.querySelector<HTMLElement>("[data-word-active=\"true\"]");
    if (!pane || !word) return;
    const p = pane.getBoundingClientRect(), w = word.getBoundingClientRect();
    const videoBottom = pane.querySelector(".meeting-video")?.getBoundingClientRect().bottom ?? p.top;
    const top = Math.min(p.bottom - 40, Math.max(p.top, videoBottom + 8));
    const height = Math.max(40, p.bottom - top);
    const from = top + height * .15, to = top + height * .8;
    if (w.top < from || w.bottom > to) pane.scrollTo({ top: pane.scrollTop + w.top - (top + height * .3), behavior: "smooth" });
  }, [activeWord, activeBlock, isPlayingAudio, transcriptScrollRef, manualScrollUntilRef]);

  const assignPassage = async () => {
    if (assignBlock === null) return;
    const block = blocks[assignBlock];
    if (!block) return;
    const indices = assignAll
      ? meeting.turns.flatMap((turn, index) => turn.speaker_id === block.speaker_id ? [index] : [])
      : block.sourceIndices;
    const ids = indices.map(index => meeting.turn_ids?.[index]);
    if (ids.some(id => id === undefined)) {
      onToolbarError(meeting.id, "Reopen this meeting before assigning a speaker.");
      return;
    }
    await onAssignTurnIds(ids as number[], assignPerson || null, assignPerson ? null : assignName.trim(), () => setAssignBlock(null));
  };

  const exportSelectedExcerpt = async () => {
    if (!excerptRange || excerptBusy.current) return;
    const selected = blocks.slice(Math.min(...excerptRange), Math.max(...excerptRange) + 1);
    if (!selected.length) return;
    const startMs = Math.min(...selected.map(b => b.start_ms)), endMs = Math.min(meeting.duration_ms, Math.max(...selected.map(b => b.end_ms)));
    const id = meeting.id;
    excerptBusy.current = true; setExportingExcerpt(true); onToolbarError(id, "");
    try {
      const { save } = await import("@tauri-apps/plugin-dialog");
      const path = await save({ title: "Export audio and transcript excerpt", defaultPath: "meeting-excerpt.zip", filters: [{ name: "Audio and transcript ZIP", extensions: ["zip"] }] });
      if (path) await invoke("export_meeting_excerpt", { meetingId: id, startMs, endMs, path, myName: myName || undefined });
    } catch (e) { onToolbarError(id, String(e)); }
    finally { excerptBusy.current = false; setExportingExcerpt(false); }
  };

  const saveClip = async (index: number, kind: "audio" | "video") => {
    const block = blocks[index];
    if (!block || clipAbort.current) return;
    const id = meeting.id;
    const startMs = Math.max(0, block.start_ms), endMs = Math.min(meeting.duration_ms, block.end_ms);
    if (endMs <= startMs) return;
    const ext = kind === "audio" ? "wav" : "mp4";
    const speaker = shownName(block.speaker_name, myName);
    onToolbarError(id, ""); setClipSaved(null);
    const abort = new AbortController(); clipAbort.current = abort;
    try {
      const { save } = await import("@tauri-apps/plugin-dialog");
      const path = await save({
        title: kind === "audio" ? "Save audio clip" : "Save video clip", defaultPath: clipFileName(speaker, startMs, ext),
        filters: [{ name: kind === "audio" ? "WAV audio" : "MP4 video", extensions: [ext] }],
      });
      if (!path) return;
      const name = path.split(/[\\/]/).pop() || path;
      setClipJob({ kind, progress: 0, name });
      if (kind === "audio") await invoke("export_meeting_clip_audio", { meetingId: id, startMs, endMs, path });
      else {
        const wav = await invoke<ArrayBuffer>("meeting_clip_audio", { meetingId: id, startMs, endMs });
        const mp4 = await renderClipVideo({ speaker, title: meeting.title, startMs, endMs, words: blockWords[index] ?? [] }, wav,
          progress => setClipJob(job => job && { ...job, progress }), abort.signal);
        await invoke("save_meeting_clip_video", mp4, { headers: { "x-clip-path": clipPathHeader(path) } });
      }
      if (meetingIdRef.current === id) setClipSaved({ path, name });
    } catch (e) {
      if (!(e instanceof Error && e.name === "AbortError") && meetingIdRef.current === id) onToolbarError(id, `Couldn't save the clip: ${e instanceof Error ? e.message : String(e)}`);
    } finally { clipAbort.current = null; setClipJob(null); }
  };

  const copyTurn = async (speaker: string, text: string, index: number) => {
    let includeSpeaker = true;
    try {
      const store = await settingsStore();
      includeSpeaker = (await store.get<boolean>(MEETING_KEYS.copySpeakerLabel)) ?? true;
    } catch { /* Keep the default speaker-labeled format if preferences are unavailable. */ }
    const copied = includeSpeaker ? `${speaker} : "${text}"` : text;
    try {
      await copyToClipboard(copied);
      onToolbarError(meeting.id, "");
      setCopiedTurn(index);
      setTimeout(() => setCopiedTurn(current => current === index ? null : current), 1800);
    } catch (err) {
      onToolbarError(meeting.id, `Couldn't copy this passage: ${err}`);
    }
  };

  const passageLive = useRef({ play: onPlayFrom, copyTurn, assignPassage, showSpeakers: onShowSpeakers });
  passageLive.current = { play: onPlayFrom, copyTurn, assignPassage, showSpeakers: onShowSpeakers };
  const passageActions = useMemo<PassageActions>(() => ({
    play: seconds => passageLive.current.play(seconds),
    showSpeakers: () => passageLive.current.showSpeakers(),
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
  }), [timelineRefs]);

  const assignPeople = useMemo(() => meetingSpeakers.filter(person => person.speaker_id !== "background"), [meetingSpeakers]);
  const hasMerges = !!meeting.merges?.length;
  const assignForm = useMemo<AssignForm>(() => ({ person: assignPerson, name: assignName, all: assignAll, people: assignPeople, hasMerges }),
    [assignPerson, assignName, assignAll, assignPeople, hasMerges]);

  return <>
    <section id="meetings-panel-transcript" data-testid="meetings-panel-transcript" className="detail-turns-section" role="tabpanel" aria-labelledby="meetings-tab-transcript" hidden={!active}>
      <AlignMeetingTiming key={`align-${meeting.id}`} meetingId={meeting.id}
        blocked={isRecording || importBlocked || speakerBusy || !meeting.audio_path || !!meeting.audio_missing}
        hasTimings={!!meeting.word_timings?.length}
        onComplete={onAligned} />
      {active && <>
        <MeetingVideo key={`video-${meeting.id}`} meetingId={meeting.id} sources={meeting.recording_sources ?? []} currentMs={audioCurrentTime * 1000}
          playing={isPlayingAudio && isVisible && active} playbackRate={playbackSpeed} seekVersion={videoSeekVersion} />
        {blocks.length > 0 && <ExcerptToolbar excerptMode={excerptMode} excerptRange={excerptRange} blocks={blocks} audioUnavailable={!playable}
          clipJob={clipJob} clipSaved={clipSaved} exporting={exportingExcerpt}
          onToggle={() => { setExcerptMode(!excerptMode); setExcerptRange(null); }}
          onExport={() => void exportSelectedExcerpt()}
          onCancelClip={() => clipAbort.current?.abort()}
          onReveal={() => { if (clipSaved) void invoke("reveal_file_source", { path: clipSaved.path }).catch(err => onToolbarError(meeting.id, `Couldn't show the clip: ${err}`)); }}
          onDismissClip={() => setClipSaved(null)} />}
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
                canPlay={playable} copied={copiedTurn === idx}
                excerptMode={excerptMode} excerptSelected={!!excerptRange && idx >= Math.min(...excerptRange) && idx <= Math.max(...excerptRange)}
                speakerBusy={speakerBusy} assign={assignBlock === idx ? assignForm : null} actions={passageActions} />;
            })}
          </div>)}
        </div>
      </>}
    </section>
    <Menu anchorPoint={passageMenu} open={!!passageMenu && !!blocks[passageMenu.index]} onClose={() => setPassageMenu(null)} label="Passage actions">
      {passageMenu && blocks[passageMenu.index] && <PassageMenuItems
        block={blocks[passageMenu.index]} menu={passageMenu} passageAudio={playable} clipJob={!!clipJob} assignBusy={speakerBusy}
        onClose={() => setPassageMenu(null)} onPlay={ms => onPlayFrom(ms / 1000)} onCopyText={text => onCopyText(text, "selection")}
        onCopyPassage={() => { if (passageMenu) void copyTurn(shownName(blocks[passageMenu.index].speaker_name, myName), blocks[passageMenu.index].text, passageMenu.index); }}
        onClip={kind => { if (passageMenu) void saveClip(passageMenu.index, kind); }}
        onAssign={() => { if (passageMenu) { setAssignBlock(passageMenu.index); setAssignPerson(""); setAssignName(""); setAssignAll(false); } }}
        onSpeakers={onShowSpeakers} />}
    </Menu>
  </>;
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
