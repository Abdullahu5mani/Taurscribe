import { useCallback, useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";
import { IconEdit, IconX } from "../shared/Icons";
import { localDateTimeToIso, speakerList, toLocalDateTimeInput, transcriptPreviewSummary, TRANSCRIPT_EXTENSIONS, type TranscriptPreview } from "./transcriptImport";
import "./MeetingRecordingImport.css";
import { leavingClass } from "../shared/Presence";
import { EXIT_MS, usePresence } from "../shared/usePresence";

interface Props {
  blocked?: boolean;
  onComplete: (meetingId: number) => void;
  /** Opened from elsewhere (Meetings' "Add meeting" menu): its own button is left out. */
  hideTrigger?: boolean;
  /** Filled with the function that opens the dialog. */
  openRef?: React.MutableRefObject<(() => void) | null>;
}

function ModalLayer({ children }: { children: React.ReactNode }) {
  return typeof document !== "undefined" && document.body ? createPortal(children, document.body) : children;
}

/** Pasted text is read again this long after the last keystroke. */
const PREVIEW_DELAY_MS = 300;

/**
 * "Add transcript": a meeting from a transcript made elsewhere (Otter.ai,
 * Zoom, Teams, Meet, or pasted text). No audio and no speech model needed;
 * the backend reads the file, so the webview needs no file-system access.
 */
export function MeetingTranscriptImport({ blocked = false, onComplete, hideTrigger = false, openRef }: Props) {
  const [modalOpen, setModalOpen] = useState(false);
  const modalPresence = usePresence(modalOpen, EXIT_MS);
  const [path, setPath] = useState<string | null>(null);
  const [text, setText] = useState("");
  const [title, setTitle] = useState("");
  const [when, setWhen] = useState("");
  const [preview, setPreview] = useState<TranscriptPreview | null>(null);
  const [previewError, setPreviewError] = useState("");
  const [reading, setReading] = useState(false);
  const [importing, setImporting] = useState(false);
  const [error, setError] = useState("");
  const modal = useRef<HTMLDivElement>(null);
  const mounted = useRef(true);
  const busy = useRef(false);
  /** The user typed a title or date: a newly chosen file doesn't replace it. */
  const titleEdited = useRef(false);
  const whenEdited = useRef(false);
  /** Only the newest preview request may update the dialog. */
  const previewSeq = useRef(0);

  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);

  const reset = useCallback(() => {
    setPath(null); setText(""); setTitle(""); setWhen(""); setPreview(null); setPreviewError(""); setError("");
    titleEdited.current = false; whenEdited.current = false; previewSeq.current++;
  }, []);

  const openModal = () => {
    if (blocked || busy.current) return;
    // A chosen file keeps its own date; anything else is filed under now.
    if (!whenEdited.current) setWhen(toLocalDateTimeInput(preview?.started_at ? new Date(preview.started_at) : new Date()));
    setModalOpen(true);
  };
  const closeModal = useCallback(() => { if (!busy.current) setModalOpen(false); }, []);

  useEffect(() => {
    if (!modalOpen || typeof document === "undefined") return;
    const previous = document.activeElement as HTMLElement | null;
    modal.current?.focus();
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") { event.preventDefault(); closeModal(); }
      if (event.key !== "Tab") return;
      const controls = Array.from(modal.current?.querySelectorAll<HTMLElement>("button:not(:disabled), input:not(:disabled), textarea:not(:disabled)") ?? []);
      const first = controls[0], last = controls[controls.length - 1];
      if (!first) { event.preventDefault(); return; }
      if (event.shiftKey && (document.activeElement === first || document.activeElement === modal.current)) { event.preventDefault(); last.focus(); }
      else if (!event.shiftKey && (document.activeElement === last || document.activeElement === modal.current)) { event.preventDefault(); first.focus(); }
    };
    document.addEventListener("keydown", onKeyDown);
    return () => { document.removeEventListener("keydown", onKeyDown); if (previous?.isConnected) previous.focus(); };
  }, [modalOpen, closeModal]);

  const readPreview = useCallback(async (source: { text?: string; path?: string }) => {
    const seq = ++previewSeq.current;
    setReading(true);
    try {
      const found = await invoke<TranscriptPreview>("preview_meeting_transcript", { text: source.text ?? null, path: source.path ?? null });
      if (!mounted.current || seq !== previewSeq.current) return;
      setPreview(found); setPreviewError("");
      if (found.file_name && !titleEdited.current) setTitle(found.file_name);
      // Undated: not the date of a file chosen before.
      if (!whenEdited.current) setWhen(toLocalDateTimeInput(found.started_at ? new Date(found.started_at) : new Date()));
    } catch (reason) {
      if (!mounted.current || seq !== previewSeq.current) return;
      setPreview(null); setPreviewError(String(reason));
    } finally {
      if (mounted.current && seq === previewSeq.current) setReading(false);
    }
  }, []);

  // Pasted text is previewed once typing pauses.
  useEffect(() => {
    if (path || !modalOpen) return;
    if (!text.trim()) { previewSeq.current++; setPreview(null); setPreviewError(""); setReading(false); return; }
    const timer = setTimeout(() => void readPreview({ text }), PREVIEW_DELAY_MS);
    return () => clearTimeout(timer);
  }, [text, path, modalOpen, readPreview]);

  const chooseFile = async () => {
    if (busy.current) return;
    try {
      const selected = await open({ multiple: false, filters: [{ name: "Transcripts", extensions: TRANSCRIPT_EXTENSIONS }] });
      const chosen = Array.isArray(selected) ? selected[0] : selected;
      if (!chosen || !mounted.current) return;
      setPath(chosen); setText(""); setError("");
      await readPreview({ path: chosen });
    } catch (reason) { if (mounted.current) setError(String(reason)); }
  };

  const pasteInstead = () => { setPath(null); setPreview(null); setPreviewError(""); previewSeq.current++; };

  const ready = !!preview && !reading && (!!path || !!text.trim());

  const importTranscript = async () => {
    if (busy.current || !ready) return;
    busy.current = true;
    setImporting(true); setError("");
    try {
      const id = await invoke<number>("import_meeting_transcript", {
        text: path ? null : text, path, title: title.trim() || null, startedAt: localDateTimeToIso(when),
      });
      busy.current = false;
      if (!mounted.current) return;
      setModalOpen(false);
      reset();
      onComplete(id);
    } catch (reason) {
      if (mounted.current) setError(String(reason));
    } finally {
      busy.current = false;
      if (mounted.current) setImporting(false);
    }
  };

  const fileName = path?.split(/[\\/]/).pop() ?? "";
  if (openRef) openRef.current = openModal;
  return <>
    {!hideTrigger && <span className="meeting-import-open-wrap" title={blocked ? "Close the open dialog first" : undefined}>
      <button id="meeting-transcript-import-open" data-testid="meeting-transcript-import-open" type="button" className="meeting-vault-btn" onClick={openModal} disabled={blocked}
        title="Add a meeting from an Otter.ai, Zoom, Teams or Meet transcript, or pasted text">
        <IconEdit size={12} /><span className="vault-btn-text">Add transcript</span>
      </button>
    </span>}
    <ModalLayer>{modalPresence.render && <div className={`meeting-import-overlay${leavingClass(modalPresence.leaving)}`} data-testid="meeting-transcript-import-overlay" onClick={event => { if (event.target === event.currentTarget) closeModal(); }}>
      <div id="meeting-transcript-import-modal" data-testid="meeting-transcript-import-modal" ref={modal} className="meeting-import-modal" role="dialog" aria-modal="true" aria-labelledby="meeting-transcript-import-title" aria-describedby="meeting-transcript-import-description" tabIndex={-1} aria-busy={importing || reading}>
        <header className="meeting-import-modal-header">
          <div className="meeting-import-modal-heading"><div><h2 id="meeting-transcript-import-title">Add a meeting from a transcript</h2></div></div>
          <button id="meeting-transcript-import-close" data-testid="meeting-transcript-import-close" type="button" className="meeting-import-close" onClick={closeModal} disabled={importing} aria-label="Close transcript importer"><IconX size={18} /></button>
        </header>
        <div className="meeting-import-modal-body">
          <p id="meeting-transcript-import-description" className="meeting-import-description">For meetings recorded elsewhere. Speakers and times are read from the transcript; there is no audio to play.</p>
          <div className={`meeting-import-add-files ${path ? "meeting-transcript-file--chosen" : ""}`}>
            <div>{path
              ? <><strong className="meeting-transcript-file-name">{fileName}</strong><p className="meeting-import-formats">Or <button id="meeting-transcript-paste-instead" type="button" className="meeting-transcript-link" data-testid="meeting-transcript-paste-instead" onClick={pasteInstead} disabled={importing}>paste text instead</button></p></>
              : <><strong>Choose a transcript file</strong><p className="meeting-import-formats">Otter.ai TXT · Zoom, Teams or Meet VTT · SRT · plain text</p></>}
            </div>
            <button id="meeting-transcript-import-browse" data-testid="meeting-transcript-import-browse" type="button" className="meeting-vault-btn" onClick={chooseFile} disabled={importing}>{path ? "Choose another…" : "Choose file…"}</button>
          </div>
          {!path && <label className="meeting-import-title">…or paste it here
            <textarea id="meeting-transcript-import-text" data-testid="meeting-transcript-import-text" className="meeting-transcript-text" aria-label="Transcript text" rows={8} value={text} disabled={importing}
              placeholder={"Alice: Shall we start?\nBob: Sure, first the roadmap…"} onChange={event => setText(event.target.value)} />
          </label>}
          {(reading || preview || previewError) && <p id="meeting-transcript-import-preview" data-testid="meeting-transcript-import-preview" className={previewError ? "meeting-import-warning" : "meeting-import-reading"} role="status">
            {reading ? "Reading the transcript…" : previewError || (preview && <>{transcriptPreviewSummary(preview)}<br /><span className="meeting-import-formats">{speakerList(preview.speakers)}</span></>)}
          </p>}
          <label className="meeting-import-title">Meeting title<input id="meeting-transcript-import-title-input" data-testid="meeting-transcript-import-title-input" aria-label="Meeting title" value={title} placeholder="Imported meeting" disabled={importing}
            onChange={event => { titleEdited.current = true; setTitle(event.target.value); }} /></label>
          <label className="meeting-import-title">Date and time<input id="meeting-transcript-import-when" data-testid="meeting-transcript-import-when" aria-label="Meeting date and time" type="datetime-local" value={when} disabled={importing}
            onChange={event => { whenEdited.current = true; setWhen(event.target.value); }} /></label>
          {error && <p id="meeting-transcript-import-error" data-testid="meeting-transcript-import-error" className="meeting-import-error meeting-import-error--dismissable" role="alert">
            <span>{error}</span>
            <button id="meeting-transcript-notice-dismiss" data-testid="meeting-transcript-notice-dismiss" type="button" className="meeting-import-notice-dismiss" aria-label="Dismiss" onClick={() => setError("")}><IconX size={12} /></button>
          </p>}
        </div>
        <footer className="meeting-import-modal-footer">
          <button id="meeting-transcript-import-cancel" data-testid="meeting-transcript-import-cancel" type="button" className="meeting-vault-btn" onClick={closeModal} disabled={importing}>Close</button>
          <button id="meeting-transcript-import-submit" data-testid="meeting-transcript-import-submit" type="button" className="meeting-import-submit" onClick={importTranscript} disabled={!ready || importing}>{importing ? "Adding…" : "Add meeting"}</button>
        </footer>
      </div>
    </div>}</ModalLayer>
  </>;
}
