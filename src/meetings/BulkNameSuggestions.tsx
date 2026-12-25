import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { waitWhileBusy } from "../shared/waitWhileBusy";
import { useHoldViews } from "../shared/useWindowParked";

type Row = { id: number; title: string; status: "waiting" | "busy" | "ready" | "used" | "kept" | "failed"; suggestion?: string; error?: string };

/**
 * Taurscribe Actions suggests a name for each meeting in turn. Nothing is renamed until
 * the user picks Use (one) or Use all (every ready suggestion).
 */
export function BulkNameSuggestions({ meetings, useGpu, onRenamed, onOpen, onClose }: {
  meetings: { id: number; title: string }[];
  useGpu?: boolean;
  onRenamed: (meetingId: number) => void;
  onOpen: (id: number) => void;
  onClose: () => void;
}) {
  const [rows, setRows] = useState<Row[]>(() => meetings.map(m => ({ ...m, status: "waiting" })));
  const [running, setRunning] = useState(true);
  useHoldViews(running);
  const stopped = useRef(false), request = useRef<string | null>(null);
  const patch = (id: number, change: Partial<Row>) => setRows(old => old.map(r => r.id === id ? { ...r, ...change } : r));

  useEffect(() => {
    stopped.current = false;
    void (async () => {
      for (const m of meetings) {
        if (stopped.current) break;
        patch(m.id, { status: "busy" });
        const requestId = crypto.randomUUID();
        request.current = requestId;
        try {
          // An import (or another long job) may hold the lock: take turns.
          const title = await waitWhileBusy(() => invoke<string>("suggest_meeting_title", { meetingId: m.id, requestId, useGpu }), { shouldStop: () => stopped.current });
          if (!stopped.current) patch(m.id, { status: "ready", suggestion: title });
        } catch (e) {
          patch(m.id, stopped.current ? { status: "waiting" } : { status: "failed", error: String(e) });
        }
      }
      request.current = null;
      if (!stopped.current) setRunning(false);
    })();
    return () => {
      stopped.current = true;
      if (request.current) void invoke("cancel_meeting_action_generation", { requestId: request.current }).catch(() => {});
    };
    // Runs once per list it was opened with.
    // eslint-disable-next-line react-hooks/exhaustive-deps -- runs once for the list it opened with
  }, []);

  const stop = () => {
    stopped.current = true;
    if (request.current) void invoke("cancel_meeting_action_generation", { requestId: request.current }).catch(() => {});
    setRows(old => old.map(r => r.status === "busy" ? { ...r, status: "waiting" } : r));
    setRunning(false);
  };
  const use = async (row: Row) => {
    if (!row.suggestion) return;
    try {
      // Renamed since the names were asked for: that title wins.
      const now = (await invoke<{ title?: string } | null>("get_meeting_detail", { meetingId: row.id }))?.title;
      if (now != null && now.trim() !== row.title.trim() && now.trim() !== row.suggestion.trim()) {
        patch(row.id, { status: "kept", title: now });
        return;
      }
      await invoke("update_meeting_title", { meetingId: row.id, title: row.suggestion });
      patch(row.id, { status: "used" });
      onRenamed(row.id);
    } catch (e) { patch(row.id, { status: "failed", error: `Couldn't rename: ${e}` }); }
  };
  const ready = rows.filter(r => r.status === "ready");
  const done = rows.filter(r => r.status !== "waiting" && r.status !== "busy").length;

  return <div className="meeting-processing-card bulk-names" id="bulk-name-suggestions" data-testid="bulk-name-suggestions" role="status" aria-live="polite">
    <div className="meeting-processing-body">
      <div className="meeting-processing-top-row">
        <span className="meeting-processing-label">{running ? "Suggesting names…" : "Suggested names"}</span>
        <span className="meeting-processing-elapsed">{done}/{rows.length}</span>
      </div>
      <ol className="bulk-names-list">
        {rows.map(r => <li key={r.id} className={`bulk-names-row bulk-names-row--${r.status}`} data-testid={`bulk-name-${r.id}`}>
          <button id={`bulk-names-open-${r.id}`} data-testid={`bulk-names-open-${r.id}`} type="button" className="bulk-names-old" onClick={() => onOpen(r.id)} title={`Open ${r.title}`}>{r.title}</button>
          <span className="bulk-names-arrow" aria-hidden="true">→</span>
          <span className="bulk-names-new" title={r.suggestion}>
            {r.status === "busy" ? <span className="bulk-names-thinking">Reading…</span>
              : r.status === "waiting" ? <span className="bulk-names-muted">{running ? "Waiting" : "Skipped"}</span>
              : r.status === "failed" ? <span className="bulk-names-error" title={r.error}>No name</span>
              : <strong>{r.suggestion}</strong>}
          </span>
          {r.status === "ready" && <button type="button" className="meeting-title-suggestion-use" id={`bulk-name-use-${r.id}`} data-testid={`bulk-name-use-${r.id}`} onClick={() => void use(r)}>Use</button>}
          {r.status === "used" && <span className="bulk-names-done">Renamed</span>}
          {r.status === "kept" && <span className="bulk-names-done">Kept your title</span>}
        </li>)}
      </ol>
      <div className="bulk-names-footer">
        {ready.length > 1 && <button type="button" className="meeting-action-drafts-btn meeting-action-drafts-btn--primary" id="bulk-name-use-all" data-testid="bulk-name-use-all"
          onClick={() => void (async () => { for (const r of ready) await use(r); })()}>Use all {ready.length}</button>}
        {running
          ? <button type="button" className="detail-tool-btn" id="bulk-name-stop" data-testid="bulk-name-stop" onClick={stop}>Stop</button>
          : <button type="button" className="detail-tool-btn" id="bulk-name-close" data-testid="bulk-name-close" onClick={onClose}>Close</button>}
      </div>
    </div>
  </div>;
}
