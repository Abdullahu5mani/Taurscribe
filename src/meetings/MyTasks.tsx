import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { ActionItem } from "../shared/types/meetings";
import { useMyName } from "./myName";
import { leavingClass, useLeaving } from "../shared/Presence";

export interface OwedItem { meeting_id: number; meeting_title: string; meeting_created_at: string; item: ActionItem }

const clock = (ms: number) => `${Math.floor(ms / 60000)}:${String(Math.floor(ms / 1000) % 60).padStart(2, "0")}`;
const day = (iso: string) => { const d = new Date(iso); return isNaN(d.getTime()) ? "" : d.toLocaleDateString(undefined, { month: "short", day: "numeric" }); };

/** Everything assigned to you, across all meetings: open first, then done. */
export function MyTasks({ onOpen, onClose, onChanged }: { onOpen: (meetingId: number, ms?: number) => void; onClose: () => void; onChanged?: (meetingId: number) => void }) {
  const myName = useMyName();
  const leaving = useLeaving();
  const [items, setItems] = useState<OwedItem[] | null>(null);
  const [unread, setUnread] = useState(false);
  const [error, setError] = useState(""), [showDone, setShowDone] = useState(false), [busy, setBusy] = useState<string | null>(null);

  const load = () => invoke<OwedItem[]>("list_my_action_items", { myName: myName || null }).then(list => { setItems(list ?? []); setUnread(false); setError(""); }).catch(e => { setItems([]); setUnread(true); setError(String(e)); });
  // eslint-disable-next-line react-hooks/exhaustive-deps -- reloads when your name changes
  useEffect(() => { void load(); }, [myName]);

  const toggle = async (o: OwedItem) => {
    const key = `${o.meeting_id}:${o.item.id}`;
    if (busy) return;
    setBusy(key); setError("");
    const status = o.item.status === "done" ? "todo" : "done";
    try {
      await invoke("set_action_item_status", { meetingId: o.meeting_id, itemId: o.item.id, status });
      setItems(old => old?.map(x => x === o ? { ...x, item: { ...x.item, status } } : x) ?? old);
      onChanged?.(o.meeting_id);
    } catch (e) { setError(String(e)); }
    finally { setBusy(null); }
  };

  const open = (items ?? []).filter(o => o.item.status !== "done"), done = (items ?? []).filter(o => o.item.status === "done");
  const row = (o: OwedItem) => {
    const ev = o.item.evidence, deadline = ev?.deadline?.trim();
    return <li key={`${o.meeting_id}:${o.item.id}`} className={`my-task${o.item.status === "done" ? " my-task--done" : ""}`} data-testid={`my-task-${o.meeting_id}-${o.item.id}`}
      // The whole row opens the meeting; the checkbox and the link keep their own clicks.
      onClick={e => { if (!(e.target as HTMLElement).closest("input, button")) onOpen(o.meeting_id, ev?.start_ms); }}>
      <input type="checkbox" className="meeting-action-draft-check" id={`my-task-check-${o.meeting_id}-${o.item.id}`} data-testid={`my-task-check-${o.meeting_id}-${o.item.id}`}
        aria-label={`Done: ${o.item.task}`} checked={o.item.status === "done"} disabled={busy !== null} onChange={() => void toggle(o)} />
      <div className="my-task-body">
        <p className="my-task-text">{o.item.task}</p>
        <div className="my-task-meta">
          {deadline && <span className="meeting-action-draft-when">{deadline}</span>}
          <button type="button" className="meeting-action-draft-link" id={`my-task-open-${o.meeting_id}-${o.item.id}`} data-testid={`my-task-open-${o.meeting_id}-${o.item.id}`}
            onClick={() => onOpen(o.meeting_id, ev?.start_ms)}>{o.meeting_title}{day(o.meeting_created_at) && ` · ${day(o.meeting_created_at)}`}{ev ? ` · ▶ ${clock(ev.start_ms)}` : ""}</button>
        </div>
      </div>
    </li>;
  };

  return <section className={`meeting-processing-card my-tasks${leavingClass(leaving)}`} id="my-tasks" data-testid="my-tasks" aria-label="Your action items">
    <div className="meeting-processing-body">
      <div className="meeting-processing-top-row">
        <span className="meeting-processing-label">My tasks</span>
        <span className="meeting-processing-elapsed">{items && !unread ? `${open.length} open` : ""}</span>
        <button type="button" className="accessibility-banner-dismiss" id="my-tasks-close" data-testid="my-tasks-close" aria-label="Close" onClick={onClose}>✕</button>
      </div>
      {items === null ? <div className="my-tasks-skeleton" id="my-tasks-skeleton" data-testid="my-tasks-skeleton" role="status" aria-label="Loading your tasks">
          {[0, 1, 2].map(i => <div key={i} className="my-task-skeleton library-skeleton" aria-hidden="true"><span /><span /></div>)}
        </div>
        : unread ? <p className="bulk-names-muted">Couldn't read your action items. Close this and open it again to retry.</p>
        : !items.length ? <p className="bulk-names-muted">Nothing is assigned to you yet. Tasks find you by your name in Settings, or when you are named "You" in a meeting.</p>
        : <>
          {open.length ? <ul className="my-tasks-list">{open.map(row)}</ul> : <p className="bulk-names-muted">All done.</p>}
          {done.length > 0 && <button type="button" className="meeting-action-draft-link my-tasks-done-toggle" id="my-tasks-show-done" data-testid="my-tasks-show-done" onClick={() => setShowDone(v => !v)}>{showDone ? "Hide" : "Show"} {done.length} done</button>}
          {showDone && <ul className="my-tasks-list">{done.map(row)}</ul>}
        </>}
      {error && <p id="my-tasks-error" data-testid="my-tasks-error" className="detail-toolbar-error" role="alert">{error}</p>}
    </div>
  </section>;
}
