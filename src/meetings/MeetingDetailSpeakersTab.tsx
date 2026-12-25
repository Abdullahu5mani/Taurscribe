import { useEffect, useState } from "react";
import { IconCheck, IconEdit, IconPlay, IconStop } from "../shared/Icons";
import { SpeakerSuggestions } from "./SpeakerSuggestions";
import { namingCandidates, speakerInitials } from "./MeetingsPanelParts";
import type { DiarizedTurn, MeetingDetailRecord } from "../shared/types/meetings";
import { formatDurationMs } from "../shared/formatTime";

export interface SpeakerStat {
  tone: number;
  talkMs: number;
  share: number;
}

interface MeetingDetailSpeakersTabProps {
  meeting: MeetingDetailRecord;
  hidden: boolean;
  isVisible: boolean;
  meetingSpeakers: DiarizedTurn[];
  speakerStats: Map<string, SpeakerStat>;
  myName: string;
  who: (speaker: string) => string;
  speakerBusy: boolean;
  playingSnippetSpeakerId: string | null;
  onPlaySnippet: (speakerId: string, snippetPath?: string | null) => void;
  onCompareSamples: (speaker: { id: string; name: string; path?: string | null }) => void;
  onMergeSpeakers: (fromSpeakerId: string, intoSpeakerId: string) => void;
  onUndoMerge: (mergeId: number) => void;
  onRenameSpeaker: (speakerId: string, newName: string, oneOff: boolean, onSuccess: () => void) => Promise<void>;
  onOpenSpeakerNaming: () => void;
  onSuggestionLabelled: () => void;
}

export function MeetingDetailSpeakersTab({
  meeting, hidden, isVisible, meetingSpeakers, speakerStats, myName, who, speakerBusy,
  playingSnippetSpeakerId, onPlaySnippet, onCompareSamples, onMergeSpeakers, onUndoMerge,
  onRenameSpeaker, onOpenSpeakerNaming, onSuggestionLabelled,
}: MeetingDetailSpeakersTabProps) {
  const [renamingSpeakerId, setRenamingSpeakerId] = useState<string | null>(null);
  const [speakerNewName, setSpeakerNewName] = useState("");
  const [speakerOneOff, setSpeakerOneOff] = useState(false);

  useEffect(() => {
    setRenamingSpeakerId(null);
  }, [meeting.id, isVisible]);

  // A meeting added from a transcript has no audio to take samples from.
  const hasAudio = !!meeting.audio_path && !meeting.audio_missing;

  const submitRename = (speakerId: string) => {
    void onRenameSpeaker(speakerId, speakerNewName, speakerOneOff, () => setRenamingSpeakerId(null));
  };

  return (
    <section id="meetings-panel-speakers" data-testid="meetings-panel-speakers" className="meeting-speakers-panel" role="tabpanel" aria-labelledby="meetings-tab-speakers" hidden={hidden}>
      <div className="meeting-panel-intro"><p>{hasAudio ? "Play a sample, rename a speaker, or merge voices that belong to the same person." : "Rename a speaker, or merge speakers who are the same person."}</p>
        {namingCandidates(meeting.turns, false).length > 0 && (
          <button id="meetings-name-speakers-btn" data-testid="meetings-name-speakers-btn" type="button" className="turn-clip-btn" disabled={speakerBusy}
            onClick={onOpenSpeakerNaming}>Name speakers</button>
        )}
      </div>
      <SpeakerSuggestions meetingId={meeting.id} speakers={meetingSpeakers} onLabelled={onSuggestionLabelled} />
      {meeting.merges?.[0] && (
        <button id="meetings-undo-merge-btn" data-testid="meetings-undo-merge-btn" type="button" className="turn-clip-btn" disabled={speakerBusy}
          onClick={() => onUndoMerge(meeting.merges![0].id)}>
          Undo merge: {who(meeting.merges[0].from_speaker_name)} → {who(meeting.merges[0].into_speaker_name)}
        </button>
      )}
      <div className="meeting-speaker-cards">
        {meetingSpeakers.map((person, idx) => {
          const t = meeting.turns.find(turn => turn.speaker_id === person.speaker_id && turn.snippet_path) ?? person;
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
                  onKeyDown={e => { if (e.key === "Enter") submitRename(t.speaker_id); if (e.key === "Escape") setRenamingSpeakerId(null); }}
                  autoFocus />
              ) : <strong className="turn-speaker-name">{who(t.speaker_name)}</strong>}
              {isRenaming && (
                <label className="meeting-speaker-oneoff" htmlFor={`meetings-speaker-oneoff-${idx}`}>
                  <input type="checkbox" id={`meetings-speaker-oneoff-${idx}`} data-testid={`meetings-speaker-oneoff-${idx}`}
                    checked={speakerOneOff} onChange={e => setSpeakerOneOff(e.target.checked)} />
                  <span>One-off: this meeting only, don't remember their voice</span>
                </label>
              )}
              <span>{segmentLabel(meeting.turns.filter(turn => turn.speaker_id === t.speaker_id).length)}{stat ? ` · ${formatDurationMs(stat.talkMs)}` : ""}</span>
            </div>
            {stat && <div className="meeting-speaker-share" aria-label={`${Math.round(stat.share * 100)}% of talk time`}><span style={{ width: `${Math.max(2, stat.share * 100)}%` }} /></div>}
            <div className="meeting-speaker-card-actions">
              {!isYou && t.snippet_path && (
                <button id={`meetings-play-snippet-btn-${idx}`} data-testid={`meetings-play-snippet-btn-${idx}`} type="button" className={`turn-clip-btn ${isSnippetPlaying ? "playing" : ""}`}
                  onClick={() => onPlaySnippet(t.speaker_id, t.snippet_path)} title="Play a 3-second speaker preview; overlapping voices may also be audible">
                  {isSnippetPlaying ? <IconStop size={11} /> : <IconPlay size={11} />}
                  <span>{isSnippetPlaying ? "Stop sample" : "Play sample"}</span>
                </button>
              )}
              {hasAudio && !isYou && t.speaker_id !== "background" && <button id={`meetings-compare-samples-${t.speaker_id}`} data-testid={`meetings-compare-samples-${t.speaker_id}`} type="button" className="turn-clip-btn" aria-label={`Compare voice samples for ${who(t.speaker_name)}`}
                onClick={() => onCompareSamples({ id: t.speaker_id, name: t.speaker_name, path: t.snippet_path })}>Compare samples</button>}
              <select id={`meetings-merge-select-${t.speaker_id}`} data-testid={`meetings-merge-select-${t.speaker_id}`} aria-label={`Merge ${who(t.speaker_name)} into`} className="turn-merge-select"
                value="" disabled={speakerBusy} onChange={e => { if (e.target.value) onMergeSpeakers(t.speaker_id, e.target.value); }}>
                <option value="">Merge into…</option>
                {t.speaker_id !== "background" && <option value="background">Background noise</option>}
                {meetingSpeakers.filter(other => other.speaker_id !== t.speaker_id && other.speaker_id !== "background").map(other => <option key={other.speaker_id} value={other.speaker_id}>{who(other.speaker_name)}</option>)}
              </select>
              {!isYou && t.speaker_id !== "background" && (
                <button id={`meetings-rename-speaker-btn-${idx}`} data-testid={`meetings-rename-speaker-btn-${idx}`} type="button" className="turn-clip-btn"
                  onClick={() => { if (isRenaming) submitRename(t.speaker_id); else { setRenamingSpeakerId(t.speaker_id); setSpeakerNewName(t.speaker_name); setSpeakerOneOff(false); } }}
                  title="Rename speaker">
                  {isRenaming ? <IconCheck size={11} /> : <IconEdit size={11} />}<span>{isRenaming ? "Save name" : "Rename"}</span>
                </button>
              )}
            </div>
          </article>;
        })}
      </div>
    </section>
  );
}

/** "1 segment", "3 segments". */
function segmentLabel(count: number): string {
  return `${count} ${count === 1 ? "segment" : "segments"}`;
}
