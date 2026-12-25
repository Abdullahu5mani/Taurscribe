import { createPortal } from "react-dom";
import { IconTrash } from "../shared/Icons";
import { useDialogFocus } from "../shared/useDialogFocus";
import { formatDurationMs } from "../shared/formatTime";
import "./DeleteMeetingDialog.css";
import { leavingClass, useLeaving } from "../shared/Presence";
import { useSyncDevices } from "../settings/syncDevices";

interface DeleteMeetingDialogProps {
  title: string;
  createdAt: string;
  durationMs: number;
  /** The delete is running: both buttons wait. */
  busy: boolean;
  /** Why the last attempt failed; the meeting is still there. */
  error: string;
  onConfirm: () => void;
  onCancel: () => void;
}

/**
 * Asks before a meeting is deleted, naming it, so the meeting being removed is
 * never in doubt. Cancel has the focus: Return or Escape keeps the meeting.
 */
export function DeleteMeetingDialog({ title, createdAt, durationMs, busy, error, onConfirm, onCancel }: DeleteMeetingDialogProps) {
    const leaving = useLeaving();
  const dialog = useDialogFocus(() => { if (!busy) onCancel(); });
  const syncing = useSyncDevices().enabled;

  const when = new Date(createdAt);
  const date = Number.isNaN(when.getTime())
    ? ""
    : `${when.toLocaleDateString(undefined, { month: "short", day: "numeric", year: "numeric" })}, ${when.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" })}`;

  // On the page itself: the Meetings area contains its layout and paint, which
  // would otherwise frame a fixed overlay inside it.
  const content = (
    <div className={`delete-meeting-overlay${leavingClass(leaving)}`} data-testid="meetings-delete-dialog-backdrop" onMouseDown={e => { if (e.target === e.currentTarget && !busy) onCancel(); }}>
      <div id="meetings-delete-dialog" ref={dialog} className="delete-meeting-modal" role="alertdialog" aria-modal="true" aria-labelledby="meetings-delete-dialog-title" aria-describedby="meetings-delete-dialog-desc" data-testid="meetings-delete-dialog">
        <div className="delete-meeting-icon" aria-hidden="true"><IconTrash size={18} /></div>
        <h2 id="meetings-delete-dialog-title">Delete this meeting?</h2>
        <div className="delete-meeting-target">
          <strong data-testid="meetings-delete-dialog-name">{title || "Untitled meeting"}</strong>
          <span>{[date, formatDurationMs(durationMs)].filter(Boolean).join(" · ")}</span>
        </div>
        <p id="meetings-delete-dialog-desc">Its recording, transcript, summary and bookmarks are deleted permanently.{syncing && " It is also deleted from your other synced computers."} This can't be undone.</p>
        {error && <p id="meetings-delete-dialog-error" className="delete-meeting-error" role="alert" data-testid="meetings-delete-dialog-error">Couldn't delete this meeting: {error}</p>}
        <div className="delete-meeting-actions">
          <button id="meetings-delete-cancel-btn" data-testid="meetings-delete-cancel-btn" type="button" className="delete-meeting-cancel" data-autofocus disabled={busy} onClick={onCancel}>Cancel</button>
          <button id="meetings-delete-confirm-btn" data-testid="meetings-delete-confirm-btn" type="button" className="delete-meeting-confirm" disabled={busy} onClick={onConfirm}>
            {busy ? "Deleting…" : "Delete meeting"}
          </button>
        </div>
      </div>
    </div>
  );
  return typeof document !== "undefined" && document.body ? createPortal(content, document.body) : content;
}
