import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { AlignStatus } from "./AlignSettings";
import { EVENTS } from "../events";

export function AlignMeetingTiming({ meetingId, blocked, hasTimings, onComplete }: {
  meetingId: number; blocked: boolean; hasTimings: boolean; onComplete: () => void;
}) {
  const [status, setStatus] = useState<AlignStatus | null>(null);
  const [busy, setBusy] = useState(false), [stage, setStage] = useState("");
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const alive = useRef(true), pending = useRef(false);
  const request = useRef<string | null>(null);
  useEffect(() => {
    alive.current = true;
    const refresh = () => { void invoke<AlignStatus>("get_align_status").then(value => { if (alive.current) setStatus(value); }).catch(() => {}); };
    refresh();
    let disposed = false;
    const off = listen<{ request_id: string; stage: string }>(EVENTS.alignWordTimingProgress, event => {
      if (!disposed && event.payload.request_id === request.current) setStage(event.payload.stage);
    });
    const settingsOff = listen(EVENTS.alignStatusChanged, refresh);
    return () => {
      disposed = true; alive.current = false;
      void off.then(unlisten => unlisten()).catch(() => {});
      void settingsOff.then(unlisten => unlisten()).catch(() => {});
      if (request.current) void invoke("cancel_align_word_timing", { requestId: request.current }).catch(() => {});
    };
  }, [meetingId]);
  if (!status?.supported) return null;
  const refine = async () => {
    if (pending.current || blocked) return;
    pending.current = true; setBusy(true); setStage("Preparing word timing…"); setError(""); setNotice("");
    const requestId = crypto.randomUUID(); request.current = requestId;
    try {
      const timings = await invoke<{ turn_id: number; words: { refined?: boolean }[] }[]>("refine_meeting_word_timing", { meetingId, language: "en", requestId });
      if (!alive.current) return;
      const total = timings.reduce((sum, turn) => sum + turn.words.length, 0);
      const refined = timings.reduce((sum, turn) => sum + turn.words.filter(word => word.refined).length, 0);
      setNotice(`Tick refined ${refined} of ${total} word times. Other words keep their estimates.`);
      onComplete();
    } catch (e) { if (alive.current) setError(String(e)); }
    finally { request.current = null; pending.current = false; if (alive.current) setBusy(false); }
  };
  const enable = async () => {
    if (pending.current) return;
    pending.current = true; setBusy(true); setError(""); setNotice("");
    try {
      await invoke("set_align_enabled", { enabled: true });
      const next = await invoke<AlignStatus>("get_align_status");
      if (alive.current) setStatus(next);
    } catch (e) { if (alive.current) setError(String(e)); }
    finally { pending.current = false; if (alive.current) setBusy(false); }
  };
  return <div className="meeting-word-timing" data-testid="meeting-word-timing">
    <small>{hasTimings ? "Word timing refined by Tick" : "Estimated word timing"}</small>{" "}
    {status.enabled ? <>
      <button id="align-refine" type="button" className="turn-clip-btn" data-testid="align-refine" disabled={busy || blocked} title="Tick, Taurscribe’s own word timing model. English speech; runs on this device." onClick={() => void refine()}>{busy ? stage : "Refine with Tick · English"}</button>
      {busy && <button id="align-cancel" type="button" className="turn-clip-btn" data-testid="align-cancel" onClick={() => void invoke("cancel_align_word_timing", { requestId: request.current }).catch(e => setError(String(e)))}>Cancel</button>}
    </> : <button id="align-meeting-enable" type="button" className="turn-clip-btn" data-testid="align-meeting-enable" disabled={busy} onClick={() => void enable()}>Turn on word timing refinement</button>}
    {notice && <p id="align-result" role="status" data-testid="align-result">{notice}</p>}
    {error && <p id="align-error" role="alert" data-testid="align-error" className="detail-toolbar-error">{error}</p>}
  </div>;
}
