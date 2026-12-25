import { IconChevronRight, IconTrash } from "../shared/Icons";
import type { MeetingDetailRecord } from "../shared/types/meetings";
import { isSmallModel, type SpeechModelChoice } from "./meetingModel";
import { recordingDate } from "./MeetingRecordingImport";
import { formatDurationMs } from "../shared/formatTime";
import { MeetingTrimCard, type TrimReport } from "./MeetingTrimCard";

export type RerunCommand = "reseparate_meeting_speakers" | "reprocess_meeting";

interface MeetingToolsTabProps {
  meeting: MeetingDetailRecord;
  hidden: boolean;
  onBack: () => void;
  /** Opens the delete dialog. */
  onDelete: () => void;
  speechModels: SpeechModelChoice[];
  meetingModelId: string | null;
  recommendedModelId: string | null;
  onChooseModel: (id: string) => void;
  /** A speaker change or rerun is in flight. */
  busy: boolean;
  /** An import or a recording holds the engine. */
  blocked: boolean;
  speakerHint: string;
  onSpeakerHint: (hint: string) => void;
  /** The rerun waiting for its confirming click, if any. */
  confirmRerun: RerunCommand | null;
  onConfirmRerun: (command: RerunCommand | null) => void;
  /** Re-transcribe. The hint is the speaker-count field, still a string. */
  onReseparate: (hint: string) => void;
  /** Clean audio and rerun. The hint is the same field. */
  onReprocess: (hint: string) => void;
  /** False once the recording failed to load. */
  canPlay: boolean;
  onPlayFrom: (seconds: number) => void;
  /** The player's position in ms, for the trim card (null when it can't play). */
  positionMs: number | null;
  onTrim: (startMs: number, endMs: number) => Promise<TrimReport>;
}

/** The meeting's Tools tab: delete, re-transcribe, rerun the cleanup pipeline, imported sources. */
export function MeetingToolsTab({
  meeting, hidden, onBack, onDelete,
  speechModels, meetingModelId, recommendedModelId, onChooseModel,
  busy, blocked, speakerHint, onSpeakerHint, confirmRerun, onConfirmRerun, onReseparate, onReprocess, canPlay, onPlayFrom, positionMs, onTrim,
}: MeetingToolsTabProps) {
  const confirmPipeline = confirmRerun === "reprocess_meeting";
  const confirmReseparate = confirmRerun === "reseparate_meeting_speakers";
  const ask = (command: RerunCommand) => {
    if (confirmRerun !== command) { onConfirmRerun(command); return; }
    onConfirmRerun(null);
    if (command === "reseparate_meeting_speakers") onReseparate(speakerHint);
    else onReprocess(speakerHint);
  };
  const noAudio = !meeting.audio_path || !!meeting.audio_missing;
  const rerunDisabled = busy || blocked || noAudio;
  const sources = meeting.recording_sources ?? [];

  return (
    <section id="meetings-panel-tools" data-testid="meetings-panel-tools" className="meeting-tools-panel" aria-label="Reprocess or delete" hidden={hidden}>
      <button id="meetings-panel-button-8" data-testid="meetings-panel-button-8" type="button" className="meeting-tools-back" onClick={onBack}>
        <IconChevronRight size={12} style={{ transform: "rotate(180deg)" }} /> Back to summary
      </button>

      <div className="meeting-maintenance-card meeting-danger-zone">
        <h3>Delete meeting</h3>
        <p>Permanently remove this meeting and its recording.</p>
        <div className="meeting-speaker-card-actions">
          <button
            id="meetings-delete-btn"
            data-testid="meetings-delete-btn"
            type="button"
            className="detail-tool-btn danger"
            onClick={onDelete}
            title="Delete this meeting and its recording"
          >
            <IconTrash size={13} /><span>Delete meeting…</span>
          </button>
        </div>
      </div>

      <div className="meeting-maintenance-card">
        <h3>Re-transcribe recording</h3>
        <p>Use the original recording to rebuild the transcript and speaker labels, with any speech model you've downloaded.</p>
        {speechModels.length > 0 && (
          <label className="meeting-model-pick">Transcribe with
            <select aria-label="Transcribe with" id="meetings-model-select" data-testid="meetings-model-select" value={meetingModelId ?? ""} disabled={busy}
              onChange={e => onChooseModel(e.target.value)}>
              {speechModels.map(choice => <option key={choice.id} value={choice.id}>
                {choice.label}{choice.id === recommendedModelId ? " (recommended)" : ""}{choice.id === meeting.transcription_model ? " · used now" : ""}
              </option>)}
            </select>
          </label>
        )}
        {isSmallModel(meeting.transcription_model) && meeting.transcription_model && meetingModelId && !isSmallModel(meetingModelId) && (
          <p className="meeting-model-hint" data-testid="meetings-model-hint">This meeting was transcribed with a small model. Re-transcribing with {speechModels.find(c => c.id === meetingModelId)?.label ?? meetingModelId} should be much more accurate.</p>
        )}
        <p className="meeting-model-note">Imports use this model too. Set your default in Settings → Meetings.</p>
        <div className="meeting-speaker-tools">
          <label>About how many people? <input id="meetings-speaker-hint-input" data-testid="meetings-speaker-hint-input" type="number" min="1" max="32" step="1" value={speakerHint} aria-label="Speaker count hint" disabled={busy}
            onChange={e => onSpeakerHint(e.target.value)} /></label>
          <button id="meetings-reseparate-btn" data-testid="meetings-reseparate-btn" type="button" className="turn-clip-btn" disabled={rerunDisabled}
            onClick={() => ask("reseparate_meeting_speakers")}>
            {busy ? "Working…" : confirmReseparate ? "Confirm re-transcription" : "Re-transcribe"}
          </button>
          <button id="meetings-reprocess-btn" data-testid="meetings-reprocess-btn" type="button" className="turn-clip-btn" disabled={rerunDisabled}
            onClick={() => ask("reprocess_meeting")}>
            {confirmPipeline ? "Confirm full reprocessing" : "Clean audio and rerun pipeline"}
          </button>
          {confirmPipeline && <><span>Rebuilds the transcript from cleaned audio. Separate mic/caller tracks allow echo cleanup; mixed recordings get noise cleanup. Manual turn labels and merge undo are replaced after success. Original audio, notes and tags are kept.</span><button id="meetings-reprocess-cancel-btn" data-testid="meetings-reprocess-cancel-btn" type="button" className="turn-clip-btn" onClick={() => onConfirmRerun(null)}>Cancel</button></>}
          {confirmReseparate && <><span>Transcribes the recording again and rebuilds speaker turns; manual labels and merge undo are replaced after success. Notes and original recording are kept.</span><button id="meetings-reseparate-cancel-btn" data-testid="meetings-reseparate-cancel-btn" type="button" className="turn-clip-btn" onClick={() => onConfirmRerun(null)}>Cancel</button></>}
        </div>
      </div>

      {!noAudio && (
        <MeetingTrimCard meetingId={meeting.id} durationMs={meeting.duration_ms} turns={meeting.turns}
          positionMs={canPlay ? positionMs : null} disabled={busy || blocked} onTrim={onTrim} />
      )}

      {sources.length > 0 && (
        <details className="meeting-import-sources" data-testid="meeting-recording-sources">
          <summary>{sources.length} imported recording{sources.length === 1 ? "" : "s"} · original timeline</summary>
          <ol>{sources.map((source, index) => <li key={`${source.path}-${index}`}>
            <button id={`meetings-source-play-${index}`} data-testid={`meetings-source-play-${index}`} type="button" disabled={noAudio || !canPlay}
              onClick={() => onPlayFrom(Math.max(0, source.offset_ms) / 1000)}>
              {formatDurationMs(Math.max(0, source.offset_ms))} · {source.name} · {recordingDate(source.recorded_start)}
              {source.recorded_end ? ` → ${recordingDate(source.recorded_end)}` : ""}
            </button>
            {source.timestamp_source && <p>{source.timestamp_source}</p>}
          </li>)}</ol>
          <p>Playback joins the files in your chosen order. Original timestamps retain gaps and overlaps.</p>
        </details>
      )}
    </section>
  );
}
