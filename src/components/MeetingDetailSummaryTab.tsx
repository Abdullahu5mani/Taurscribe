import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { MeetingActionDrafts, mergeActionDrafts, unnamedSpeakers } from "./MeetingActionDrafts";
import { MeetingBookmarks } from "./MeetingBookmarks";
import type { ActionItem, MeetingDetailRecord } from "../types/meetings";
import { useNuExtractSuggestion, type Suggestion } from "../hooks/useMeetingTitleSuggestion";
import { usePresence } from "../hooks/usePresence";

interface MeetingDetailSummaryTabProps {
  meeting: MeetingDetailRecord;
  hidden: boolean;
  useGpu?: boolean;
  actionItems: ActionItem[];
  isRecording: boolean;
  importBlocked: boolean;
  speakerBusy: boolean;
  playable: boolean;
  audioCurrentTime: number;
  who: (speaker: string) => string;
  onOpenModels?: () => void;
  onSummarySaved: (meetingId: number, points: string[]) => void;
  onActionItemsChange: (meetingId: number, items: ActionItem[], commitToRecord: boolean) => void;
  onNameSpeakers: (names: { speakerId: string; name: string; oneOff?: boolean }[]) => Promise<void>;
  onOpenSpeakerNaming: () => void;
  onSeekTranscript: (ms: number) => void;
  onSeekBookmark: (ms: number) => void;
  onBookmarkMarksChange: (marks: number[]) => void;
  onToolbarError: (meetingId: number, message: string) => void;
}

export function MeetingDetailSummaryTab({
  meeting, hidden, useGpu, actionItems, isRecording, importBlocked, speakerBusy, playable,
  audioCurrentTime, who, onOpenModels, onSummarySaved, onActionItemsChange, onNameSpeakers,
  onOpenSpeakerNaming, onSeekTranscript, onSeekBookmark, onBookmarkMarksChange, onToolbarError,
}: MeetingDetailSummaryTabProps) {
  const [summarySaving, setSummarySaving] = useState(false);
  const [actionError, setActionError] = useState("");
  const actionSaving = useRef(false);
  const meetingIdRef = useRef(meeting.id);
  meetingIdRef.current = meeting.id;
  // The saved list as last loaded: a sync can replace it while a toggle saves.
  const savedActionItemsRef = useRef(meeting.action_items);
  savedActionItemsRef.current = meeting.action_items;

  useEffect(() => {
    setActionError("");
  }, [meeting.id, meeting.action_items]);

  const summarySuggestion = useNuExtractSuggestion<string[]>("summarize_meeting", meeting.id, useGpu);
  const summaryShown = summarySuggestion.suggestion.status !== "idle";
  const summaryPresence = usePresence(summaryShown);
  const lastSummary = useRef<Suggestion<string[]>>(summarySuggestion.suggestion);
  if (summaryShown) lastSummary.current = summarySuggestion.suggestion;
  const shownSummary = summaryShown ? summarySuggestion.suggestion : lastSummary.current;

  const applySummary = async (points: string[]) => {
    if (summarySaving) return;
    const id = meeting.id;
    setSummarySaving(true);
    try {
      await invoke("save_meeting_summary", { meetingId: id, summary: points });
      onSummarySaved(id, points);
      summarySuggestion.dismiss();
    } catch (e) {
      onToolbarError(id, `Couldn't save the summary: ${e}`);
    } finally {
      setSummarySaving(false);
    }
  };

  const toggleActionItem = async (index: number) => {
    if (actionSaving.current) return;
    const id = meeting.id;
    const previous = actionItems;
    const next = previous.map((item, i) => i === index ? { ...item, status: item.status === "done" ? "todo" : "done" } : item);
    actionSaving.current = true;
    onActionItemsChange(id, next, false);
    setActionError("");
    try {
      await invoke("save_meeting_action_items", { meetingId: id, expectedActionItems: previous, actionItems: next });
      onActionItemsChange(id, next, true);
    } catch (error) {
      if (meetingIdRef.current === id) {
        // Back to what is saved now, not the list from before the save started.
        onActionItemsChange(id, savedActionItemsRef.current, false);
        setActionError(`Could not save: ${String(error)}`);
      }
    } finally {
      actionSaving.current = false;
    }
  };

  const acceptDrafts = async (drafts: ActionItem[]) => {
    const id = meeting.id;
    if (actionSaving.current) throw new Error("An action item is still being saved. Try again in a moment.");
    actionSaving.current = true;
    try {
      const next = mergeActionDrafts(actionItems, drafts);
      await invoke("save_meeting_action_items", { meetingId: id, expectedActionItems: actionItems, actionItems: next });
      onActionItemsChange(id, next, true);
    } finally {
      actionSaving.current = false;
    }
  };

  return (
    <section id="meetings-panel-summary" data-testid="meetings-panel-summary" className="meeting-summary-panel" role="tabpanel" aria-labelledby="meetings-tab-summary" hidden={hidden}>
      <div className="meeting-summary-heading-row">
        <h3 className="meeting-summary-heading">Summary</h3>
        {summarySuggestion.available && (
          <button type="button" className="meeting-action-draft-link meeting-summary-write" id="meetings-write-summary-btn" data-testid="meetings-write-summary-btn"
            disabled={summarySuggestion.suggestion.status === "busy" || isRecording || importBlocked} onClick={() => void summarySuggestion.suggest()}>
            {summarySuggestion.suggestion.status === "busy" ? "Writing…" : meeting.summary.length ? "Rewrite summary" : "Write summary"}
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
                    onClick={() => void applySummary(shownSummary.value)}>{summarySaving ? "Saving…" : meeting.summary.length ? "Replace summary" : "Use summary"}</button>
                  <button type="button" className="meeting-title-suggestion-link" id="meeting-summary-retry" data-testid="meeting-summary-retry" onClick={() => void summarySuggestion.suggest()}>Try again</button>
                  <button type="button" className="meeting-title-suggestion-link" id="meeting-summary-dismiss" data-testid="meeting-summary-dismiss" onClick={summarySuggestion.dismiss}>Dismiss</button>
                </div>
              </> : shownSummary.status === "error" ? <>
                <div id="meeting-suggestion-error" data-testid="meeting-suggestion-error" className="meeting-suggestion-error-row" role="alert">
                  <span className="meeting-title-suggestion-error" title={shownSummary.message}>{shownSummary.message}</span>
                  <button type="button" className="meeting-title-suggestion-link" id="meeting-summary-close" data-testid="meeting-summary-close" onClick={summarySuggestion.dismiss}>Dismiss</button>
                </div>
              </> : null}
            </div>
          </div>
        </div>
      )}
      {meeting.summary.length > 0 ? (
        <ul className="meeting-summary-list">{meeting.summary.map((point, i) => <li key={i}>{point}</li>)}</ul>
      ) : <p className="meeting-summary-empty">No summary was made for this meeting. The full conversation is in Transcript.</p>}
      <MeetingActionDrafts key={`action-drafts-${meeting.id}`} meetingId={meeting.id} useGpu={useGpu}
        heading={<>Action items{actionItems.length > 0 && <span> · {actionItems.filter(item => item.status === "done").length} of {actionItems.length} done</span>}</>}
        blocked={isRecording || importBlocked || speakerBusy} onOpenModels={onOpenModels}
        canPlay={playable} unnamed={unnamedSpeakers(meeting.turns)} onNameSpeakers={onNameSpeakers}
        onOpenSpeakerNaming={onOpenSpeakerNaming}
        onSeek={onSeekTranscript}
        onAccept={acceptDrafts} />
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
                  onClick={() => onSeekTranscript(item.evidence!.start_ms)}>Listen to source</button></details>}
            </li>
          ))}
        </ul>
      ) : <p className="meeting-summary-empty">No action items yet.</p>}
      {/* Keyed by length too: a trim moves every bookmark, so they are read again. */}
      <MeetingBookmarks key={`bookmarks-${meeting.id}-${meeting.duration_ms}`} meetingId={meeting.id} currentMs={audioCurrentTime * 1000} canPlay={playable} onSeek={onSeekBookmark} onMarksChange={onBookmarkMarksChange} />
    </section>
  );
}
