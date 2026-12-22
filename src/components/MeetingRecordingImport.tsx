import { useCallback, useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { open } from "@tauri-apps/plugin-dialog";
import { IconFileText, IconX } from "./Icons";
import { chronologicalRecordings, moveRecording, recordingWarnings, nearbyRecordingGroups, recordingGroupKey, planRecordingImports, type RecordingSource } from "../utils/meetingImport";
import { speakerCountHint } from "../utils/meetingTimeline";
import { finishImportBatch, importStopRequested, setFailedImportActions, startImportBatch, stopRemainingImports, updateImportItem } from "../utils/importBatch";
import { waitWhileBusy } from "../utils/waitWhileBusy";
import "./MeetingRecordingImport.css";
import { leavingClass } from "./Presence";
import { EXIT_MS, usePresence } from "../hooks/usePresence";

interface Props {
  compact?: boolean;
  isVisible?: boolean;
  modelId?: string | null;
  useGpu?: boolean;
  dropTargetRef?: React.RefObject<HTMLDivElement | null>;
  blocked?: boolean;
  /** Shown on the Import button while it's disabled, so it never looks dead. */
  blockedReason?: string;
  hasDiarizationModel?: boolean;
  onProcessingChange?: (busy: boolean) => void;
  onComplete: (meetingId: number) => void;
  /** Recordings sent from elsewhere (Files → "Process as meeting…"). The import
   * dialog opens with them as soon as importing isn't blocked. */
  request?: MeetingImportRequest | null;
  /** Opened from elsewhere (Meetings' "Add meeting" menu): its own button is left out. */
  hideTrigger?: boolean;
  /** Filled with the function that opens the import dialog. */
  openRef?: React.MutableRefObject<(() => void) | null>;
  /** What the left-out button would show, for the menu item that replaces it. */
  onTriggerChange?: (trigger: ImportTriggerState) => void;
}

export interface ImportTriggerState { label: string; disabled: boolean; title?: string }

export interface MeetingImportRequest { id: number; paths: string[]; title?: string }

function ModalLayer({ children }: { children: React.ReactNode }) {
  return typeof document !== "undefined" && document.body ? createPortal(children, document.body) : children;
}

export function recordingDate(value: string | null): string {
  return value ? new Date(value).toLocaleString() : "Unknown recording time";
}

export function MeetingRecordingImport({ compact = false, isVisible = true, blocked = false, blockedReason, hasDiarizationModel = true, onProcessingChange, onComplete, dropTargetRef, modelId, useGpu, request, hideTrigger = false, openRef, onTriggerChange }: Props) {
  const [modalOpen, setModalOpen] = useState(false);
  const modalPresence = usePresence(modalOpen, EXIT_MS);
  const [sources, setSources] = useState<RecordingSource[]>([]);
  const [expectedSpeakers, setExpectedSpeakers] = useState("");
  const [title, setTitle] = useState("");
  const [combineAll, setCombineAll] = useState(false);
  const [approvedGroups, setApprovedGroups] = useState<Set<string>>(new Set());
  const [batchProgress, setBatchProgress] = useState({ completed: 0, total: 0 });
  const [inspecting, setInspecting] = useState(false);
  const [importing, setImporting] = useState(false);
  const [dragging, setDragging] = useState(false);
  const [error, setError] = useState("");
  /** The recordings waiting here are ones the last import failed on. */
  const [failedLeftover, setFailedLeftover] = useState(false);
  const zone = useRef<HTMLDivElement>(null);
  const modal = useRef<HTMLDivElement>(null);
  const modalOpenRef = useRef(false);
  const dropTarget = useRef(dropTargetRef);
  dropTarget.current = dropTargetRef;
  const mounted = useRef(true);
  const busy = useRef(false);
  const blockedRef = useRef(blocked);
  blockedRef.current = blocked || !isVisible;
  const manualOrder = useRef(false);
  const inspectionQueue = useRef(Promise.resolve());
  const pendingInspections = useRef(0);
  const callbacks = useRef({ onComplete, onProcessingChange });
  callbacks.current = { onComplete, onProcessingChange };

  const openModal = useCallback(() => {
    if (busy.current || blockedRef.current) return;
    modalOpenRef.current = true;
    setModalOpen(true);
  }, []);

  const closeModal = useCallback(() => {
    if (busy.current) return;
    modalOpenRef.current = false;
    setModalOpen(false);
    setDragging(false);
  }, []);

  const clearSources = useCallback(() => {
    setSources([]); setTitle(""); setExpectedSpeakers(""); setError(""); setFailedLeftover(false);
    manualOrder.current = false; setApprovedGroups(new Set());
  }, []);

  // Meetings' import card retries or forgets the recordings a batch failed on.
  useEffect(() => {
    setFailedImportActions({ retry: openModal, discard: () => { if (!busy.current) clearSources(); } });
    return () => setFailedImportActions(null);
  }, [openModal, clearSources]);

  useEffect(() => {
    if (!modalOpen || typeof document === "undefined") return;
    const previous = document.activeElement as HTMLElement | null;
    modal.current?.focus();
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") { event.preventDefault(); closeModal(); }
      if (event.key !== "Tab") return;
      const controls = Array.from(modal.current?.querySelectorAll<HTMLElement>('button:not(:disabled), input:not(:disabled), [tabindex="0"]') ?? []);
      const first = controls[0], last = controls[controls.length - 1];
      if (!first) { event.preventDefault(); return; }
      if (event.shiftKey && (document.activeElement === first || document.activeElement === modal.current)) {
        event.preventDefault(); last.focus();
      } else if (!event.shiftKey && (document.activeElement === last || document.activeElement === modal.current)) {
        event.preventDefault(); first.focus();
      }
    };
    document.addEventListener("keydown", onKeyDown);
    return () => { document.removeEventListener("keydown", onKeyDown); if (previous?.isConnected) previous.focus(); };
  }, [modalOpen, closeModal]);

  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);

  const addPaths = useCallback((paths: string[]) => {
    if (!paths.length || busy.current || blockedRef.current || !mounted.current) return;
    modalOpenRef.current = true;
    setModalOpen(true);
    pendingInspections.current++;
    setInspecting(true);
    setError("");
    inspectionQueue.current = inspectionQueue.current.then(async () => {
      if (!mounted.current) return;
      try {
        const result = await invoke<{ recordings: RecordingSource[]; errors: string[] }>("inspect_meeting_recordings", { paths });
        if (!mounted.current) return;
        setSources(previous => {
          const seen = new Set(previous.map(s => s.path));
          const added = result.recordings.filter(s => { if (seen.has(s.path)) return false; seen.add(s.path); return true; });
          const combined = [...previous, ...added];
          return manualOrder.current ? combined : chronologicalRecordings(combined);
        });
        if (result.recordings.length) setTitle(previous => previous || result.recordings[0].name.replace(/\.[^.]+$/, ""));
        if (result.errors.length) setError(previous => [previous, ...result.errors].filter(Boolean).join("\n"));
      } catch (reason) {
        if (mounted.current) setError(String(reason));
      } finally {
        pendingInspections.current--;
        if (mounted.current && !pendingInspections.current) setInspecting(false);
      }
    });
  }, []);

  // A request waits while importing is blocked (a recording, another import, a
  // file being transcribed) and opens the dialog once, when it can.
  const handledRequest = useRef<number | null>(null);
  useEffect(() => {
    if (!request || handledRequest.current === request.id || blocked || !isVisible || busy.current) return;
    handledRequest.current = request.id;
    if (request.title) setTitle(request.title);
    addPaths(request.paths);
  }, [request, blocked, isVisible, addPaths]);

  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | undefined;
    getCurrentWebview().onDragDropEvent(event => {
      if (!active || busy.current || blockedRef.current) return;
      const payload = event.payload;
      if (payload.type === "leave") { setDragging(false); return; }
      if (payload.type !== "drop" && payload.type !== "over" && payload.type !== "enter") return;
      const target = modalOpenRef.current ? modal.current : dropTarget.current?.current ?? zone.current;
      const rect = target?.getBoundingClientRect();
      const scale = window.devicePixelRatio || 1;
      const x = payload.position.x / scale, y = payload.position.y / scale;
      const inside = !!rect && rect.width > 0 && x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom;
      setDragging(inside && payload.type !== "drop");
      if (inside && payload.type === "drop") addPaths(payload.paths);
    }).then(fn => { if (active) unlisten = fn; else fn(); }).catch(reason => {
      if (active) setError(`File drop is unavailable. Use Choose recordings. ${String(reason)}`);
    });
    return () => { active = false; unlisten?.(); };
  }, [addPaths]);

  const browse = async () => {
    if (busy.current || blockedRef.current) return;
    try {
      const selected = await open({ multiple: true, filters: [{ name: "Meeting recordings", extensions: ["wav", "mp3", "m4a", "aac", "flac", "ogg", "opus", "mp4", "mov", "mkv", "webm"] }] });
      if (selected && mounted.current) addPaths(Array.isArray(selected) ? selected : [selected]);
    } catch (reason) { if (mounted.current) setError(String(reason)); }
  };

  const importMeeting = async () => {
    if (busy.current || blockedRef.current || pendingInspections.current || !sources.length || ((combineAll || sources.length === 1) && !title.trim())) return;
    let count: number | null;
    try { count = speakerCountHint(expectedSpeakers); }
    catch (reason) { setError(String(reason)); return; }
    busy.current = true;
    // Close directly: the busy guard intentionally prevents reopening during the job.
    modalOpenRef.current = false; setModalOpen(false);
    setImporting(true); setError(""); setFailedLeftover(false);
    callbacks.current.onProcessingChange?.(true);
    const jobs = planRecordingImports(sources, combineAll, approvedGroups);
    setBatchProgress({ completed: 0, total: jobs.length });
    const jobTitles = jobs.map(job => combineAll || sources.length === 1 ? title.trim() : job[0].name.replace(/\.[^.]+$/, ""));
    startImportBatch(jobs.map((job, index) => ({ title: jobTitles[index], files: job.length })));
    const failed: RecordingSource[] = [];
    let lastId: number | null = null;
    try {
      for (let index = 0; index < jobs.length; index++) {
        const job = jobs[index];
        const jobTitle = jobTitles[index];
        updateImportItem(index, { status: "processing" });
        try {
          // Another long job (e.g. Taurscribe Actions naming meetings) may hold the
          // lock: wait for it rather than failing this and every later file.
          lastId = await waitWhileBusy(
            () => invoke<number>("import_meeting_recordings", { paths: job.map(s => s.path), title: jobTitle, expectedSpeakers: count, modelId, useGpu }),
            { shouldStop: () => importStopRequested() || !mounted.current, onWait: () => updateImportItem(index, { status: "waiting", queued: true }) },
          );
          updateImportItem(index, { status: "done", meetingId: lastId, queued: false });
        } catch (reason) {
          if (String(reason).includes("Meeting processing stopped") || importStopRequested()) { stopRemainingImports(); break; }
          failed.push(...job);
          updateImportItem(index, { status: "failed", error: String(reason) });
        }
        if (mounted.current) setBatchProgress({ completed: index + 1, total: jobs.length });
      }
      if (mounted.current) {
        // Stopping cancels the batch: the stopped and waiting recordings don't
        // stay queued (they are untouched and can be imported again). Failures
        // stay, ready to retry.
        setSources(failed);
        if (failed.length && !combineAll) setTitle(failed[0].name.replace(/\.[^.]+$/, ""));
        if (!failed.length) { setTitle(""); setExpectedSpeakers(""); manualOrder.current = false; setApprovedGroups(new Set()); }
        setFailedLeftover(failed.length > 0);
        // Failures are reported once, by Meetings' import card (with Retry and
        // Dismiss), as is a stopped batch; a single stopped meeting by its
        // "processing stopped" card.
        setError("");
        if (lastId !== null) callbacks.current.onComplete(lastId);
      }
    }
    finally {
      finishImportBatch();
      busy.current = false;
      // Parent busy state must last until the backend finishes, even after unmount.
      callbacks.current.onProcessingChange?.(false);
      if (mounted.current) setImporting(false);
    }
  };
  const disabled = blocked || importing;
  const triggerLabel = importing ? "Importing…" : sources.length ? `Import · ${sources.length}` : compact ? "Import" : "Import recordings";
  const triggerTitle = blocked && !importing ? blockedReason : undefined;
  const triggerChange = useRef(onTriggerChange);
  triggerChange.current = onTriggerChange;
  useEffect(() => {
    triggerChange.current?.({ label: importing ? "Importing…" : sources.length ? `Import recordings · ${sources.length}` : "Import recording…", disabled, title: triggerTitle });
  }, [importing, sources.length, disabled, triggerTitle]);
  if (openRef) openRef.current = openModal;
  const warnings = combineAll ? recordingWarnings(sources) : [];
  const nearbyGroups = nearbyRecordingGroups(sources);
  const plannedCount = planRecordingImports(sources, combineAll, approvedGroups).length;
  const undated = sources.some(s => !s.recorded_start);
  const dropHandlers = {
    onDragOver: (event: React.DragEvent) => { event.preventDefault(); if (!disabled) setDragging(true); },
    onDragLeave: () => setDragging(false),
    onDrop: (event: React.DragEvent) => {
      event.preventDefault(); setDragging(false);
      if (disabled) return;
      const paths = Array.from(event.dataTransfer.files).map(file => (file as File & { path?: string }).path).filter((path): path is string => !!path);
      if (paths.length) addPaths(paths);
      else { openModal(); setError("Use Choose recordings to select local audio files."); }
    },
  };
  return <>
    <div id="meeting-import-drop-zone" data-testid="meeting-import-drop-zone" ref={zone} className={`meeting-import ${compact ? "meeting-import--compact" : ""} ${importing ? "meeting-import--busy" : ""} ${dragging && !modalOpen ? "meeting-import--dragging" : ""}`} role="region" aria-label="Import meeting recordings" {...dropHandlers}>
      <div className="meeting-import-launcher-icon"><IconFileText size={20} /></div>
      <div className="meeting-import-launcher-copy"><strong>{importing ? `Importing meetings · ${batchProgress.completed}/${batchProgress.total}` : sources.length ? `${sources.length} recording${sources.length === 1 ? "" : "s"} ready to import` : "Add a meeting recording"}</strong>
        {importing && <p>You can keep using the app.</p>}
      </div>
      {!hideTrigger && <span className="meeting-import-open-wrap" title={blocked && !importing ? blockedReason : undefined}><button id="meeting-import-open" data-testid="meeting-import-open" type="button" className="meeting-vault-btn" onClick={openModal} disabled={disabled}>{triggerLabel}</button></span>}
    </div>
    {error && !modalOpen && <p id="meeting-import-error" data-testid="meeting-import-error" className="meeting-import-error meeting-import-error--inline" role="alert" title={error}>
      <span>{error}</span>
      <button id="meeting-recording-import-button-2" data-testid="meeting-recording-import-button-2" type="button" className="meeting-import-notice-dismiss" aria-label="Dismiss" onClick={() => setError("")}><IconX size={12} /></button>
    </p>}
    <ModalLayer>{modalPresence.render && <div className={`meeting-import-overlay${leavingClass(modalPresence.leaving)}`} data-testid="meeting-import-overlay" onClick={event => { if (event.target === event.currentTarget) closeModal(); }}>
      <div id="meeting-import-modal" data-testid="meeting-import-modal" ref={modal} className={`meeting-import-modal ${dragging ? "meeting-import--dragging" : ""}`} role="dialog" aria-modal="true" aria-labelledby="meeting-import-dialog-title" aria-describedby="meeting-import-dialog-description" tabIndex={-1} aria-busy={importing || inspecting} {...dropHandlers}>
        <header className="meeting-import-modal-header">
          <div className="meeting-import-modal-heading"><span className="meeting-import-launcher-icon"><IconFileText size={22} /></span><div>
            
            <h2 id="meeting-import-dialog-title">Import recordings</h2>
          </div></div>
          <button id="meeting-import-close" data-testid="meeting-import-close" type="button" className="meeting-import-close" onClick={closeModal} disabled={importing} aria-label="Close recording importer"><IconX size={18} /></button>
        </header>
        <div className="meeting-import-modal-body">
          <p id="meeting-import-dialog-description" className="meeting-import-description">Each file becomes a separate meeting unless you choose to combine it.</p>
          <div className={`meeting-import-add-files ${sources.length ? "meeting-import-add-files--selected" : ""}`}>
            <div><strong>{dragging ? "Drop to add recordings" : sources.length ? "Add more recordings" : "Drop your audio files here"}</strong>
              <p className="meeting-import-formats">WAV, MP3, M4A, AAC, FLAC, OGG · MP4/MOV audio</p>
            </div>
            <button id="meeting-import-browse" data-testid="meeting-import-browse" type="button" className="meeting-vault-btn" onClick={browse} disabled={disabled || inspecting}>{sources.length ? "Add files" : "Choose recordings"}</button>
          </div>
          {inspecting && <p id="meeting-import-reading" data-testid="meeting-import-reading" className="meeting-import-reading" role="status">Reading recording metadata…</p>}
          {sources.length > 0 && <>
            <label className="meeting-import-mode"><input id="meeting-import-combine" data-testid="meeting-import-combine" aria-label="Combine all files into one meeting" type="checkbox" checked={combineAll} disabled={disabled} onChange={event => setCombineAll(event.target.checked)} />Combine all files into one meeting</label>
            {!combineAll && nearbyGroups.map((group, groupIndex) => {
              const key = recordingGroupKey(group);
              return <label className="meeting-import-merge-suggestion" key={key}><input id={`meeting-import-merge-${groupIndex}`} data-testid={`meeting-import-merge-${groupIndex}`} aria-label={`Combine these ${group.length} recordings`} type="checkbox" checked={approvedGroups.has(key)} disabled={disabled} onChange={event => setApprovedGroups(previous => { const next = new Set(previous); if (event.target.checked) next.add(key); else next.delete(key); return next; })} />
                <span>These {group.length} recordings are within 5 minutes of each other. Combine? <strong>{group[0].name} → {group[group.length - 1].name}</strong></span></label>;
            })}
            {(combineAll || sources.length === 1) && <label className="meeting-import-title">Meeting title<input id="meeting-import-title" data-testid="meeting-import-title" aria-label="Meeting title" value={title} onChange={event => setTitle(event.target.value)} disabled={disabled} /></label>}
            {warnings.map((warning, index) => <p id={`meeting-import-warning-${index}`} data-testid={`meeting-import-warning-${index}`} className="meeting-import-warning" role="status" key={index}>{warning}</p>)}
            {failedLeftover && <p id="meeting-import-failed-note" data-testid="meeting-import-failed-note" className="meeting-import-notice">These recordings failed to import last time. Fix what went wrong (Meetings shows why), then import them again.</p>}
            <div className="meeting-import-order"><span>Selected files · {sources.length} recording{sources.length === 1 ? "" : "s"}</span>
              <span className="meeting-import-order-actions">
              <button id="meeting-import-clear" data-testid="meeting-import-clear" type="button" onClick={clearSources} disabled={disabled || inspecting}>Clear all</button>
              <button id="meeting-import-sort" data-testid="meeting-import-sort" type="button" onClick={() => { manualOrder.current = false; setSources(chronologicalRecordings); }} disabled={disabled || inspecting}>Sort by recording time</button>
              </span>
            </div>
            <ol className="meeting-import-files">{sources.map((source, index) => <li key={source.path}>
              <div className="meeting-import-file-info"><strong>{source.name}</strong><span title={source.timestamp_source || "No recording timestamp"}>{Math.round(source.duration_ms / 1000)} seconds{source.recorded_start ? ` · ${recordingDate(source.recorded_start)}` : ""}</span>
              </div>
              <div className="meeting-import-file-actions">
                <button id={`meeting-import-move-earlier-${index}`} data-testid={`meeting-import-move-earlier-${index}`} type="button" aria-label={`Move ${source.name} earlier`} disabled={disabled || inspecting || index === 0} onClick={() => { manualOrder.current = true; setSources(previous => moveRecording(previous, index, -1)); }}>↑</button>
                <button id={`meeting-import-move-later-${index}`} data-testid={`meeting-import-move-later-${index}`} type="button" aria-label={`Move ${source.name} later`} disabled={disabled || inspecting || index === sources.length - 1} onClick={() => { manualOrder.current = true; setSources(previous => moveRecording(previous, index, 1)); }}>↓</button>
                <button id={`meeting-import-remove-${index}`} data-testid={`meeting-import-remove-${index}`} type="button" aria-label={`Remove ${source.name}`} disabled={disabled || inspecting} onClick={() => setSources(previous => previous.filter(s => s.path !== source.path))}>×</button>
              </div>
            </li>)}</ol>
            {undated && sources.length > 1 && <p className="meeting-import-notice">Undated files keep their selected order. Use the arrows to rearrange.</p>}
            <details className="meeting-import-options"><summary>Speaker options</summary>
            <label className="meeting-import-title">About how many people? (optional)<input id="meeting-import-speaker-count-input" data-testid="meeting-import-speaker-count-input" type="number" min="1" max="32" step="1" aria-label="About how many people?" value={expectedSpeakers} disabled={disabled} onChange={e => setExpectedSpeakers(e.target.value)} /></label>
            {!hasDiarizationModel && <p className="meeting-import-notice">Install Meeting speakers in Settings → Models for better speaker recognition.</p>}
            </details>
          </>}
          {blocked && !importing && <p className="meeting-import-notice">Finish the current audio or model operation before importing.</p>}
          {error && <p id="meeting-import-modal-error" data-testid="meeting-import-modal-error" className="meeting-import-error meeting-import-error--dismissable" role="alert">
            <span>{error}</span>
            <button id="meeting-import-modal-error-dismiss" data-testid="meeting-import-modal-error-dismiss" type="button" className="meeting-import-notice-dismiss" aria-label="Dismiss" onClick={() => setError("")}><IconX size={12} /></button>
          </p>}
        </div>
        <footer className="meeting-import-modal-footer">
          <button id="meeting-import-footer-close-btn" data-testid="meeting-import-footer-close-btn" type="button" className="meeting-vault-btn" onClick={closeModal} disabled={importing}>Close</button>
          <button id="meeting-import-submit" data-testid="meeting-import-submit" type="button" className="meeting-import-submit" onClick={importMeeting} disabled={disabled || inspecting || !sources.length || ((combineAll || sources.length === 1) && !title.trim())}>{importing ? "Importing and processing…" : warnings.length ? "Import together anyway" : plannedCount === 0 ? "Import meetings" : `Import ${plannedCount} meeting${plannedCount === 1 ? "" : "s"}`}</button>
        </footer>
      </div>
    </div>}</ModalLayer>
  </>;
}
