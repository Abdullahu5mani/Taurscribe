import { memo } from "react";
import { IconCheck, IconCopy, IconDownloadFile } from "./Icons";
import { speakerInitials } from "./MeetingsPanelParts";
import { formatSeconds } from "../utils/formatTime";
import type { conversationBlocks, wordsForTurn } from "../utils/meetingTimeline";
import { shownName } from "../utils/myName";

type Block = ReturnType<typeof conversationBlocks>[number];
type Word = ReturnType<typeof wordsForTurn>[number];

/** The panel's handlers. One object kept for the panel's lifetime, so a
 *  passage re-renders only when its own data changes. */
export interface PassageActions {
  play: (seconds: number) => void;
  showSpeakers: () => void;
  copy: (speaker: string, text: string, index: number) => void;
  startAssign: (index: number) => void;
  setAssignPerson: (id: string) => void;
  setAssignName: (name: string) => void;
  setAssignAll: (all: boolean) => void;
  submitAssign: () => void;
  cancelAssign: () => void;
  toggleExcerpt: (index: number) => void;
  registerPassage: (index: number, node: HTMLDivElement | null) => void;
  registerSilence: (index: number, node: HTMLDivElement | null) => void;
  /** Right-click (or the menu key) on a passage; `wordMs` when on a word. */
  openMenu: (index: number, x: number, y: number, wordMs: number | null) => void;
  /** The passage's "Save clip" button: a menu of just the clip formats. */
  openClipMenu: (index: number, x: number, y: number) => void;
}

/** The assignment form's state, given only to the passage being assigned. */
export interface AssignForm {
  person: string;
  name: string;
  all: boolean;
  people: { speaker_id: string; speaker_name: string }[];
  hasMerges: boolean;
}

interface TranscriptPassageProps {
  block: Block;
  index: number;
  words: Word[];
  labels: React.ReactNode[] | undefined;
  /** The word being spoken, when this passage is playing; else null. */
  activeWord: number | null;
  spoken: boolean;
  tone: number;
  /** A pause of 1.4 s or more before this passage, while not searching. */
  silenceBefore: boolean;
  /** Seconds until this passage starts, while playback is in the pause before it. */
  silenceCountdown: number | null;
  canPlay: boolean;
  copied: boolean;
  excerptMode: boolean;
  excerptSelected: boolean;
  speakerBusy: boolean;
  assign: AssignForm | null;
  actions: PassageActions;
  /** "Your name" from Settings, shown instead of "You"; empty keeps "You". */
  youName?: string;
}

/** One passage of a meeting transcript, with its speaker, time and words. */
function TranscriptPassageView({
  block: t, index: idx, words, labels, activeWord, spoken, tone, silenceBefore, silenceCountdown,
  canPlay, copied, excerptMode, excerptSelected, speakerBusy, assign, actions, youName = "",
}: TranscriptPassageProps) {
  const speaker = shownName(t.speaker_name, youName);
  const isYou = t.channel === 0;
  const inSilence = silenceCountdown !== null;
  const at = formatSeconds(t.start_ms / 1000);
  return (
    <>
      {silenceBefore && <div ref={node => actions.registerSilence(idx, node)} className={`transcript-silence${inSilence ? " transcript-silence--active" : ""}`} aria-live={inSilence ? "polite" : undefined} aria-label={inSilence ? `Silence, next line in ${silenceCountdown} seconds` : "Silence"} data-testid={`transcript-silence-${idx}`}>
        <span className="transcript-silence-dots" aria-hidden="true"><i /><i /><i /></span>
        {inSilence && <span className="transcript-silence-countdown">Next line in {silenceCountdown}s</span>}
      </div>}
      <div
        ref={node => actions.registerPassage(idx, node)}
        data-testid={`meetings-turn-${idx}`}
        aria-current={spoken ? "true" : undefined}
        data-tone={tone}
        onContextMenu={e => {
          // Form fields keep their own editing menu.
          if ((e.target as HTMLElement).closest("input, select, textarea")) return;
          e.preventDefault();
          const word = (e.target as HTMLElement).closest<HTMLElement>("[data-word-ms]");
          actions.openMenu(idx, e.clientX, e.clientY, word ? Number(word.dataset.wordMs) : null);
        }}
        onKeyDown={e => {
          if (e.key !== "ContextMenu" && !(e.shiftKey && e.key === "F10")) return;
          if ((e.target as HTMLElement).closest("input, select, textarea")) return;
          e.preventDefault();
          const box = (e.target as HTMLElement).getBoundingClientRect();
          const word = (e.target as HTMLElement).closest<HTMLElement>("[data-word-ms]");
          actions.openMenu(idx, box.left + 12, box.bottom - 4, word ? Number(word.dataset.wordMs) : null);
        }}
        className={`turn-bubble ${excerptMode ? "turn-bubble--selectable " : ""}${excerptMode && excerptSelected ? "turn-excerpt-selected " : ""}${spoken ? "turn-bubble--spoken " : ""}${
          isYou ? "turn-bubble--you" : "turn-bubble--remote"
        }`}
      >
        {excerptMode && <label className="excerpt-check" title={`Select passage at ${at}`}><input aria-label={`Select passage at ${at}`} id={`excerpt-passage-${idx}`} data-testid={`excerpt-passage-${idx}`} type="checkbox" checked={excerptSelected} onChange={() => actions.toggleExcerpt(idx)}/></label>}
        <div className="turn-header">
          <div className="turn-speaker-badge-wrap">
            <div className="turn-speaker-avatar">
              {isYou && !youName ? "YOU" : speakerInitials(speaker)}
            </div>

            <button id={`meetings-turn-speaker-${idx}`} data-testid={`meetings-turn-speaker-${idx}`} type="button" className="turn-speaker-link" onClick={actions.showSpeakers} aria-label={`Manage speaker ${speaker}`}>{speaker}</button>
            <button id={`meetings-turn-play-${idx}`} data-testid={`meetings-turn-play-${idx}`} type="button" className="turn-time-stamp" aria-label={`Play from ${at}`} disabled={!canPlay} onClick={() => actions.play(t.start_ms / 1000)}>{formatSeconds(Math.round(t.start_ms / 1000))}</button>
            <button id={`meetings-turn-copy-${idx}`} type="button" className={`turn-copy-btn${copied ? " turn-copy-btn--done" : ""}`} data-testid={`meetings-turn-copy-${idx}`} aria-label={copied ? "Copied passage" : `Copy passage spoken by ${speaker}`} title={copied ? "Copied" : "Copy passage"}
              onClick={() => actions.copy(speaker, t.text, idx)}><span className="copy-swap-icon" key={copied ? "done" : "copy"}>{copied ? <IconCheck size={13} /> : <IconCopy size={13} />}</span></button>
            {/* No recording, nothing to clip: the button is left out rather than shown disabled. */}
            {canPlay && <button id={`meetings-turn-clip-${idx}`} type="button" className="turn-copy-btn" data-testid={`meetings-turn-clip-${idx}`} aria-label={`Save a clip of the passage spoken by ${speaker}`} aria-haspopup="menu" title="Save clip"
              onClick={e => { const box = e.currentTarget.getBoundingClientRect(); actions.openClipMenu(idx, box.left, box.bottom + 4); }}><IconDownloadFile size={13} /></button>}
          </div>
        </div>

        <button id={`meetings-turn-assign-${idx}`} data-testid={`meetings-turn-assign-${idx}`} type="button" className="turn-clip-btn turn-assign-btn" aria-label={`Assign speaker for passage at ${at}`} disabled={speakerBusy} onClick={() => actions.startAssign(idx)}>Assign speaker</button>
        {assign && <form className="turn-assignment" aria-label="Assign passage speaker" onSubmit={e => { e.preventDefault(); actions.submitAssign(); }}>
          <label>Person<select id={`meetings-assign-person-${idx}`} data-testid={`meetings-assign-person-${idx}`} aria-label="Person" value={assign.person} onChange={e => actions.setAssignPerson(e.target.value)} disabled={speakerBusy}>
            <option value="">New person…</option>
            {assign.people.map(person => <option key={person.speaker_id} value={person.speaker_id}>{shownName(person.speaker_name, youName)}</option>)}
          </select></label>
          {!assign.person && <label>Name<input id={`meetings-assign-name-${idx}`} data-testid={`meetings-assign-name-${idx}`} aria-label="Name" autoFocus value={assign.name} maxLength={200} onChange={e => actions.setAssignName(e.target.value)} placeholder="Person’s name" disabled={speakerBusy} /></label>}
          <label><input id={`meetings-assign-all-${idx}`} data-testid={`meetings-assign-all-${idx}`} aria-label={`Apply to every passage labeled ${speaker}`} type="checkbox" checked={assign.all} onChange={e => actions.setAssignAll(e.target.checked)} disabled={speakerBusy} />Apply to every passage currently labeled {speaker}</label>
          <p>Otherwise, only this passage changes. Voice samples can be added in Speaker Vault.</p>
          {assign.hasMerges && <p>Saving a correction clears earlier merge undo history.</p>}
          <button id={`meetings-assign-save-${idx}`} data-testid={`meetings-assign-save-${idx}`} className="turn-clip-btn" type="submit" disabled={speakerBusy || (!assign.person && !assign.name.trim())}>{speakerBusy ? "Saving…" : "Save speaker"}</button>
          <button id={`meetings-assign-cancel-${idx}`} data-testid={`meetings-assign-cancel-${idx}`} className="turn-clip-btn" type="button" disabled={speakerBusy} onClick={actions.cancelAssign}>Cancel</button>
        </form>}
        <p id={`meetings-turn-text-${idx}`} data-testid={`meetings-turn-text-${idx}`} className="turn-text">{
          words.map((w, wi) => {
            const active = activeWord !== null;
            // Not Tab stops: a long meeting has thousands of words, and the passage's time plays from its start.
            return <span key={wi}><button id={`meetings-word-${idx}-${wi}`} type="button" tabIndex={-1}
              className={`turn-word${active && wi < activeWord ? " turn-word--past" : ""}${active && wi === activeWord ? " turn-word--active" : ""}`}
              data-testid={`meetings-word-${idx}-${wi}`}
              data-word-active={active && wi === activeWord ? "true" : undefined}
              data-word-ms={w.start_ms}
              aria-label={`Play from ${formatSeconds(w.start_ms / 1000)}: ${w.text}`}
              disabled={!canPlay}
              onClick={() => actions.play(w.start_ms / 1000)}>{labels?.[wi] ?? w.text}</button>{" "}</span>;
          })
        }</p>
      </div>
    </>
  );
}

/**
 * Re-renders only when this passage's own props change: while a meeting plays,
 * the clock updates many times a second, but only the passage being spoken
 * (and the pause before it) has anything new to show.
 */
export const TranscriptPassage = memo(TranscriptPassageView);
