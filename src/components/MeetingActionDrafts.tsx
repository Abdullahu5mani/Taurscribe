import { useEffect, useRef, useState, type ReactNode } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { ActionItem } from "../types/meetings";
import { QuickSpeakerNames, type UnnamedSpeaker } from "./QuickSpeakerNames";
import { isPlaceholderName } from "./SpeakerNamingDialog";
import { EVENTS } from "../events";
import { loadActionChoices } from "../utils/actionChoices";
import { useHoldViews } from "../hooks/useWindowParked";

export function mergeActionDrafts(existing: ActionItem[], drafts: ActionItem[]): ActionItem[] {
  // Marks count: in Hindi and many other scripts a vowel sign changes the word.
  const key = (s: string) => s.normalize("NFC").toLowerCase().replace(/[^\p{L}\p{M}\p{N}]/gu, "");
  const owner = (a: ActionItem) => key(a.assignee) === "unassigned" ? "" : key(a.assignee);
  const result = [...existing], ids = new Set(existing.map(a => a.id));
  for (const draft of drafts) {
    // Two people can each have the same task. A saved one found again in the same
    // words is the same task even if its owner has been changed since.
    const same = (a: ActionItem) => key(a.task) === key(draft.task) && (!owner(a) || !owner(draft) || owner(a) === owner(draft)
      || (existing.includes(a) && a.evidence?.quote === draft.evidence?.quote));
    if (!draft.task.trim() || result.some(same)) continue;
    let id = draft.id;
    while (!id || ids.has(id)) id = crypto.randomUUID();
    result.push({ ...draft, id, evidence: draft.evidence ? { ...draft.evidence, needs_review: false } : undefined });
    ids.add(id);
  }
  return result;
}
const KIND_LABEL: Record<string, string> = { committed: "Commitment", requested: "Request", tentative: "Maybe" };

const UNASSIGNED = "Unassigned";

/** Drafts survive a restart until they are added or discarded (per meeting, this device). */
const draftsKey = (meetingId: number) => `taurscribe.actionDrafts.${meetingId}`;
export function loadSavedDrafts(meetingId: number): { drafts: ActionItem[]; excluded: string[] } | null {
  try {
    const saved = JSON.parse(localStorage.getItem(draftsKey(meetingId)) ?? "null");
    return saved && Array.isArray(saved.drafts) && saved.drafts.length ? { drafts: saved.drafts, excluded: Array.isArray(saved.excluded) ? saved.excluded : [] } : null;
  } catch { return null; }
}
export function saveDrafts(meetingId: number, drafts: ActionItem[], excluded: Set<string>) {
  try {
    if (drafts.length) localStorage.setItem(draftsKey(meetingId), JSON.stringify({ drafts, excluded: [...excluded] }));
    else localStorage.removeItem(draftsKey(meetingId));
  } catch { /* storage unavailable: drafts last until the app closes */ }
}
const isYou = (name?: string | null) => (name ?? "").trim().toLowerCase() === "you";
/** Drafts grouped by who has to do them: you first, unclear last. */
export function groupDrafts(drafts: ActionItem[]) {
  const groups = new Map<string, { item: ActionItem; index: number }[]>();
  drafts.forEach((item, index) => {
    const owner = item.assignee.trim() || UNASSIGNED;
    const key = isYou(owner) ? "You" : owner;
    groups.set(key, [...(groups.get(key) ?? []), { item, index }]);
  });
  const rank = (k: string) => k === "You" ? 0 : k === UNASSIGNED ? 2 : 1;
  return [...groups.entries()].sort(([a], [b]) => rank(a) - rank(b) || a.localeCompare(b, undefined, { numeric: true }));
}
/** "Speaker 2 asked you", "You said you'd do it": who said what, to whom. */
export function draftOrigin(item: ActionItem) {
  const speaker = item.evidence?.speaker?.trim(), owner = item.assignee.trim();
  if (!speaker) return KIND_LABEL[item.evidence?.kind ?? ""] ?? "";
  const who = isYou(speaker) ? "You" : speaker;
  const target = !owner || owner === UNASSIGNED || owner.toLowerCase() === speaker.toLowerCase() ? "" : isYou(owner) ? " you" : ` ${owner}`;
  switch (item.evidence?.kind) {
    case "committed": return target ? `${who} said${target} would do it` : `${who} said ${isYou(speaker) ? "you'd" : "they'd"} do it`;
    case "requested": return `${who} asked${target || " for this"}`;
    default: return `${who} suggested it${target ? ` for${target}` : ""}`;
  }
}

/** Speakers still carrying a placeholder label, which tasks can't be assigned to,
 *  with the longest thing each said so they're easy to recognise. */
export function unnamedSpeakers(turns: { speaker_id: string; speaker_name: string; text?: string; start_ms?: number }[]): UnnamedSpeaker[] {
  const found = new Map<string, UnnamedSpeaker>();
  for (const t of turns) {
    const name = t.speaker_name.trim();
    if (t.speaker_id === "background" || !isPlaceholderName(name)) continue;
    const text = (t.text ?? "").trim(), old = found.get(t.speaker_id);
    if (!old || text.length > old.sample.length) {
      found.set(t.speaker_id, { speaker_id: t.speaker_id, name: name || "Unknown", sample: text.length > 140 ? `${text.slice(0, 137).trimEnd()}…` : text, start_ms: t.start_ms ?? 0 });
    }
  }
  return [...found.values()];
}

export function MeetingActionDrafts({ meetingId, heading, blocked, useGpu, onOpenModels, onAccept, onSeek, canPlay, unnamed = [], onNameSpeakers, onOpenSpeakerNaming }: {
  meetingId: number; blocked: boolean;
  /** The "Action items" heading; the find control sits beside it. */
  heading?: ReactNode; useGpu?: boolean; onOpenModels?: () => void;
  /** Speakers with placeholder labels; finding tasks waits until everyone is named. */
  unnamed?: UnnamedSpeaker[]; onNameSpeakers?: (names: { speakerId: string; name: string }[]) => Promise<void>;
  /** Opens the step-by-step speaker naming dialog (plays samples in place). */
  onOpenSpeakerNaming?: () => void;
  onAccept: (items: ActionItem[]) => Promise<void>; onSeek: (ms: number) => void; canPlay: boolean;
}) {
  const [downloaded, setDownloaded] = useState<boolean | null>(null), [busy, setBusy] = useState(false);
  const [saving, setSaving] = useState(false), [progress, setProgress] = useState("");
  const [drafts, setDrafts] = useState<ActionItem[]>(() => loadSavedDrafts(meetingId)?.drafts ?? []);
  const [excluded, setExcluded] = useState<Set<string>>(() => new Set(loadSavedDrafts(meetingId)?.excluded ?? []));
  useEffect(() => { saveDrafts(meetingId, drafts, excluded); }, [meetingId, drafts, excluded]);
  const [error, setError] = useState(""), [notice, setNotice] = useState(() => loadSavedDrafts(meetingId) ? "Drafts from your last run. Untick any you don't want, then add them." : "");
  const [editing, setEditing] = useState<string | null>(null);
  // Taurscribe Actions downloading (from Models): its progress replaces the "Get Taurscribe Actions" link.
  const [modelDownload, setModelDownload] = useState<{ status: string; percent: number | null } | null>(null);
  const alive = useRef(true), pending = useRef(false), accepting = useRef(false), request = useRef<string | null>(null);
  useHoldViews(busy);
  useEffect(() => {
    alive.current = true;
    const refresh = () => { void invoke<{downloaded:boolean}>("get_meeting_action_model_status").then(s => {if (alive.current) setDownloaded(s.downloaded);}).catch(e => {if (alive.current) setError(String(e));}); };
    refresh();
    const off = listen<{request_id:string;passage:number;total:number}>(EVENTS.meetingActionProgress, e => {
      if (alive.current && e.payload.request_id === request.current) setProgress(`Reading part ${e.payload.passage} of ${e.payload.total} of the transcript…`);
    });
    const downloadOff = listen<{model_id:string;status:string;downloaded_bytes:number;total_bytes:number}>(EVENTS.downloadProgress, e => {
      if (!alive.current || e.payload.model_id !== "taurscribe-actions-4b-q4") return;
      const { status, downloaded_bytes, total_bytes } = e.payload;
      if (["downloading", "copying", "verifying", "extracting"].includes(status)) {
        setModelDownload({ status, percent: total_bytes > 0 ? Math.min(100, Math.round(downloaded_bytes / total_bytes * 100)) : null });
        return;
      }
      setModelDownload(null);
      if (["done","delete-done"].includes(status)) refresh();
    });
    window.addEventListener("focus", refresh);
    return () => {
      alive.current = false; window.removeEventListener("focus", refresh);
      void off.then(fn => fn()).catch(() => {}); void downloadOff.then(fn => fn()).catch(() => {});
      if (request.current) void invoke("cancel_meeting_action_generation", {requestId:request.current}).catch(() => {});
    };
  }, [meetingId]);
  const generate = async () => {
    if (pending.current || accepting.current || blocked || !downloaded || unnamed.length) return;
    pending.current = true; setBusy(true); setError(""); setNotice(""); setProgress("Loading Taurscribe Actions…");
    const requestId = crypto.randomUUID(); request.current = requestId;
    try {
      const result = await invoke<{items:ActionItem[];discarded:number;passages:number}>("generate_meeting_action_items", {meetingId,requestId,useGpu,include:await loadActionChoices()});
      if (!alive.current) return;
      setDrafts(result.items); setExcluded(new Set()); setEditing(null);
      setNotice(result.items.length ? `Found ${result.items.length}. Untick any you don't want, then add them.${result.discarded ? ` ${result.discarded} more didn't match the transcript and were left out.` : ""}` : "Nobody agreed to do anything specific in this meeting.");
    } catch (e) {if (alive.current) setError(String(e));}
    finally {request.current = null; pending.current = false; if (alive.current) setBusy(false);}
  };
  const accept = async () => {
    if (accepting.current || pending.current || blocked) return;
    const selected = drafts.filter(a => !excluded.has(a.id));
    if (!selected.length) return;
    accepting.current = true; setSaving(true); setError("");
    try { await onAccept(selected); if (alive.current) {setDrafts([]);setNotice("Reviewed drafts added. Existing items and completion checks were kept.");} }
    catch (e) {if (alive.current) setError(String(e));}
    finally {accepting.current = false;if (alive.current) setSaving(false);}
  };
  const edit = (id:string, field:"task"|"assignee"|"deadline"|"kind", value:string) => setDrafts(old => old.map(a => a.id!==id ? a : field==="task"||field==="assignee" ? {...a,[field]:value} : {...a,evidence:a.evidence ? {...a.evidence,[field]:value||null} : undefined}));
  const selectedCount = drafts.filter(a => !excluded.has(a.id) && a.task.trim()).length;
  const toggle = (id: string) => setExcluded(old => {const next=new Set(old); if (next.has(id)) next.delete(id); else next.add(id); return next;});
  const naming = !!downloaded && unnamed.length > 0 && !busy;
  const trigger = downloaded === null ? null
    : !downloaded && modelDownload ? (
      <span id="actions-model-download" data-testid="actions-model-download" className="meeting-action-find meeting-action-download" role="progressbar"
        aria-label="Downloading Taurscribe Actions" aria-valuemin={0} aria-valuemax={100} aria-valuenow={modelDownload.percent ?? undefined}>
        {modelDownload.status === "verifying" || modelDownload.status === "extracting" ? "Checking Taurscribe Actions…"
          : `Downloading Taurscribe Actions… ${modelDownload.percent != null ? `${modelDownload.percent}%` : ""}`}
        <span className="meeting-action-download-bar" aria-hidden="true"><span style={{ width: `${modelDownload.percent ?? 0}%` }} /></span>
      </span>
    )
    : !downloaded ? <button id="actions-open-models" type="button" className="meeting-action-draft-link meeting-action-find" data-testid="actions-open-models" disabled={!onOpenModels} onClick={onOpenModels}>Get Taurscribe Actions (2.5 GB) to find action items</button>
    : busy ? <button id="actions-cancel" type="button" className="meeting-action-draft-link meeting-action-find" data-testid="actions-cancel" onClick={() => void invoke("cancel_meeting_action_generation", {requestId:request.current}).catch(e => setError(String(e)))}>Cancel</button>
    : naming ? null
    : <button id="actions-generate" type="button" className="meeting-action-draft-link meeting-action-find" data-testid="actions-generate" disabled={busy||saving||blocked} title="Find who agreed to do what in the transcript. Runs on this computer." onClick={() => void generate()}>{drafts.length ? "Find again" : "Find action items"}</button>;
  const showCard = busy || naming || !!error || !!notice || drafts.length > 0;
  return <div className="meeting-action-drafts-wrap" data-testid="meeting-action-drafts">
    <div className="meeting-summary-heading-row">
      <h3 className="meeting-summary-heading">{heading ?? "Action items"}</h3>
      {trigger}
    </div>
    {showCard && <div className="meeting-action-drafts">
    {busy && <p id="meeting-action-drafts-status" data-testid="meeting-action-drafts-status" className="meeting-action-drafts-status" role="status">{progress}</p>}
    {naming && <p className="meeting-action-drafts-status">First, who's who? Tasks need a person to go to.</p>}
    {naming && onOpenSpeakerNaming && <div className="meeting-action-name-prompt">
      <span>{unnamed.length === 1 ? `${unnamed[0].name} needs a name.` : `${unnamed.length} speakers need names.`}</span>
      <button type="button" className="meeting-action-drafts-btn meeting-action-drafts-btn--primary" id="actions-name-speakers" data-testid="actions-name-speakers"
        disabled={blocked} onClick={onOpenSpeakerNaming}>Name speakers</button>
    </div>}
    {naming && !onOpenSpeakerNaming && onNameSpeakers && <QuickSpeakerNames meetingId={meetingId} speakers={unnamed} onSave={onNameSpeakers} onPlay={canPlay ? onSeek : undefined} disabled={blocked} />}
    {busy && <div className="meeting-action-drafts-progress" aria-hidden="true"><span /></div>}
    {error && <p id="actions-draft-error" role="alert" className="detail-toolbar-error meeting-action-drafts-error" data-testid="actions-draft-error">
      <span>{error}</span>
      <button type="button" className="meeting-action-draft-link" id="actions-draft-error-dismiss" data-testid="actions-draft-error-dismiss" onClick={() => setError("")}>Dismiss</button>
    </p>}
    {notice && <p id="actions-draft-notice" className="meeting-action-drafts-notice" role="status" data-testid="actions-draft-notice">{notice}</p>}
    {drafts.length > 0 && <div className="meeting-action-draft-list">
      {groupDrafts(drafts).map(([owner, rows]) => <section className="meeting-action-draft-group" key={owner} aria-label={owner === UNASSIGNED ? "Not clear who" : `For ${owner}`}>
        <h4 className={`meeting-action-draft-owner${owner === "You" ? " meeting-action-draft-owner--you" : ""}`}>{owner === UNASSIGNED ? "Not clear who" : owner === "You" ? "For you" : owner}<span>{rows.length}</span></h4>
        <ul className="meeting-action-draft-items">
        {rows.map(({ item, index: i }) => {
          const included = !excluded.has(item.id), editingThis = editing === item.id;
          const kind = item.evidence?.kind ?? "tentative";
          const origin = draftOrigin(item), deadline = item.evidence?.deadline?.trim();
          return <li className={`meeting-action-draft${included ? "" : " meeting-action-draft--excluded"}${editingThis ? " meeting-action-draft--editing" : ""}`} key={item.id} data-testid={`action-draft-${i}`}>
            <input className="meeting-action-draft-check" id={`meeting-action-drafts-input-6-${item.id}`} data-testid={`meeting-action-drafts-input-6-${item.id}`} type="checkbox" aria-label={`Include draft: ${item.task}`} checked={included} disabled={busy||saving} onChange={() => toggle(item.id)}/>
            <div className="meeting-action-draft-body">
              {editingThis ? <>
                <textarea id={`meeting-action-drafts-textarea-7-${item.id}`} data-testid={`meeting-action-drafts-textarea-7-${item.id}`} aria-label={`Draft ${i+1} task`} maxLength={2000} value={item.task} disabled={busy||saving} autoFocus onChange={e => edit(item.id,"task",e.target.value)}/>
                <div className="meeting-action-draft-fields">
                  <input id={`meeting-action-drafts-input-8-${item.id}`} data-testid={`meeting-action-drafts-input-8-${item.id}`} aria-label={`Draft ${i+1} owner`} maxLength={200} placeholder="Who does it" value={item.assignee === UNASSIGNED ? "" : item.assignee} disabled={busy||saving} onChange={e => edit(item.id,"assignee",e.target.value || UNASSIGNED)}/>
                  <input id={`meeting-action-drafts-input-9-${item.id}`} data-testid={`meeting-action-drafts-input-9-${item.id}`} aria-label={`Draft ${i+1} timing`} maxLength={200} placeholder="When" value={item.evidence?.deadline??""} disabled={busy||saving} onChange={e => edit(item.id,"deadline",e.target.value)}/>
                  <select id={`meeting-action-drafts-select-10-${item.id}`} data-testid={`meeting-action-drafts-select-10-${item.id}`} aria-label={`Draft ${i+1} type`} value={kind} disabled={busy||saving} onChange={e => edit(item.id,"kind",e.target.value)}>{Object.entries(KIND_LABEL).map(([value,label]) => <option key={value} value={value}>{label}</option>)}</select>
                  <button id={`meeting-action-drafts-done-${item.id}`} data-testid={`meeting-action-drafts-done-${item.id}`} type="button" className="meeting-action-draft-link" onClick={() => setEditing(null)}>Done</button>
                </div>
              </> : <p className="meeting-action-draft-task">{item.task.trim() || <em>Empty task</em>}</p>}
              {!editingThis && <div className="meeting-action-draft-meta">
                {origin && <span className="meeting-action-draft-origin">{origin}</span>}
                {deadline && <span className="meeting-action-draft-when">{deadline}</span>}
                <button id={`meeting-action-drafts-edit-${item.id}`} data-testid={`meeting-action-drafts-edit-${item.id}`} type="button" className="meeting-action-draft-link" disabled={busy||saving} onClick={() => setEditing(item.id)}>Edit</button>
              </div>}
              {item.evidence && <div className="meeting-action-draft-said">
                <button id={`meeting-action-drafts-button-11-${item.id}`} data-testid={`meeting-action-drafts-button-11-${item.id}`} type="button" className="meeting-action-draft-play" disabled={!canPlay}
                  aria-label={`Play from ${Math.floor(item.evidence.start_ms/60000)}:${String(Math.floor(item.evidence.start_ms/1000)%60).padStart(2,"0")}`} onClick={() => onSeek(item.evidence!.start_ms)}>▶ {Math.floor(item.evidence.start_ms/60000)}:{String(Math.floor(item.evidence.start_ms/1000)%60).padStart(2,"0")}</button>
                <q>{item.evidence.quote}</q>
              </div>}
            </div>
          </li>;
        })}
        </ul>
      </section>)}
      <div className="meeting-action-draft-footer">
        <button id="actions-accept" type="button" className="meeting-action-drafts-btn meeting-action-drafts-btn--primary" data-testid="actions-accept" disabled={busy||saving||blocked||selectedCount === 0} onClick={() => void accept()}>{saving ? "Adding…" : `Add ${selectedCount} to action items`}</button>
        <button id="meeting-action-drafts-button-13" data-testid="meeting-action-drafts-button-13" type="button" className="meeting-action-draft-link" disabled={busy||saving} onClick={() => {setDrafts([]);setNotice("");setEditing(null);}}>Discard all</button>
      </div>
    </div>}
    </div>}
  </div>;
}
