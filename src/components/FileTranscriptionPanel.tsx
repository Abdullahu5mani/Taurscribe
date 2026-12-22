import { memo, useState, useEffect, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { save } from "@tauri-apps/plugin-dialog";
import type { FileHistoryRecord } from "../types/fileHistory";
import { useFileHistory } from "../hooks/useFileHistory";
import "./FilesLibrary.css";
import { IconPlus } from "./Icons";
import type { LibraryHit } from "./LibrarySearch";
import { safeFileName } from "../utils/fileName";
import { fileLibraryRows } from "./files/fileLibrary";
import { FileLibraryList } from "./files/FileLibraryList";
import { FileTranscriptDetail } from "./files/FileTranscriptDetail";
import { formatDuration } from "./files/fileText";
import type { FileTranscriptionPanelProps, Selection } from "./files/fileTypes";
import { useFileTranscriptionQueue } from "./files/useFileTranscriptionQueue";

function FileTranscriptionPanelComponent({ libraryRefreshKey = 0, onProcessAsMeeting, focusRequest, isModelLoading = false, isVoiceEnrolling = false, isVisible = true, ...queueProps }: FileTranscriptionPanelProps) {
    const queue = useFileTranscriptionQueue({ ...queueProps, isModelLoading, isVoiceEnrolling, isVisible });
    const {
        files, setFiles, isDragOver, historyRefreshKey, setHistoryRefreshKey, copyError, importError,
        paused, pauseError, togglePause, addPaths, cancelAll, retranscribe, removeFile, retryHistorySave,
        copyText, cancelTranscription, handleBrowse, onDragOver, onDragLeave, onDrop, titles, rememberTitle,
        activeEngineRef, activeModelIdRef, currentActiveModelId, isDisabled,
    } = queue;

    const history = useFileHistory(historyRefreshKey + libraryRefreshKey, isVisible);
    const [selection, setSelection] = useState<Selection | null>(null);
    const [query, setQuery] = useState("");
    const [hits, setHits] = useState<LibraryHit[] | null>(null);
    const [searchError, setSearchError] = useState<string | null>(null);
    const [fetched, setFetched] = useState<Map<number, FileHistoryRecord>>(() => new Map());
    const deletedRecordIdsRef = useRef(new Set<number>());
    const [menuOpen, setMenuOpen] = useState(false);
    const menuAnchorRef = useRef<HTMLButtonElement>(null);
    // Set when the file menu was opened by right-clicking a row.
    const [menuPoint, setMenuPoint] = useState<{ x: number; y: number } | null>(null);
    // The title being renamed ("job:<id>" or "rec:<id>"), started from the ⋯ menu.
    const [renaming, setRenaming] = useState<string | null>(null);
    const [confirmDelete, setConfirmDelete] = useState(false);
    // Which file's steps or details are open; a re-run is a new file, closed.
    const [stepsFor, setStepsFor] = useState<string | null>(null);
    const [notice, setNotice] = useState<string | null>(null);
    const [actionError, setActionError] = useState<string | null>(null);

    // Search every saved transcript (not only the loaded page) once typing
    // pauses, and again when the history changes under the search.
    useEffect(() => {
        const text = query.trim();
        setSearchError(null);
        if (!text) { setHits(null); return; }
        let current = true;
        const timer = setTimeout(() => {
            invoke<LibraryHit[]>("search_library", { query: { text, kind: "file", from: null, to: null, speaker: null } })
                .then(found => { if (current) setHits(found.filter(hit => hit.kind === "file" && !deletedRecordIdsRef.current.has(hit.id))); })
                .catch(error => { if (current) { setHits([]); setSearchError(String(error)); } });
        }, 200);
        return () => { current = false; clearTimeout(timer); };
    }, [query, historyRefreshKey, libraryRefreshKey]);

    const { sessionMatches, historyRows, visibleHistoryRows, needle } = fileLibraryRows({
        files, records: history.records, hits, fetched, deletedIds: deletedRecordIdsRef.current, query, titles,
    });

    const firstRow: Selection | null = sessionMatches[0] ? { kind: "job", id: sessionMatches[0].id }
        : visibleHistoryRows[0] ? { kind: "history", id: visibleHistoryRows[0].id } : null;
    const selectedJob = selection?.kind === "job" ? files.find(f => f.id === selection.id) : undefined;
    const selectedRecord = selection?.kind === "history"
        ? history.records.find(r => r.id === selection.id) ?? fetched.get(selection.id) : undefined;
    // A saved session file's selection moves to its history entry.
    useEffect(() => {
        if (selection?.kind !== "job") return;
        const job = files.find(f => f.id === selection.id);
        const saved = job && history.records.find(r => r.job_id === job.id);
        if (saved && job?.status === "done" && !job.historySaving) setSelection({ kind: "history", id: saved.id });
    }, [files, history.records, selection]);
    const active: Selection | null = (selectedJob || selectedRecord) ? selection : firstRow;
    const activeJob = active?.kind === "job" ? files.find(f => f.id === active.id) : undefined;
    const activeRecord = active?.kind === "history"
        ? history.records.find(r => r.id === active.id) ?? fetched.get(active.id) ?? historyRows.find(r => r.id === active.id) : undefined;

    // A row that isn't in the loaded page (a search hit, or a transcript opened
    // from elsewhere) loads its whole entry, whether it was clicked or is shown
    // because it comes first. Picking a row retries one that failed.
    const [openErrors, setOpenErrors] = useState<Map<number, string>>(() => new Map());
    const unloaded = (row: Selection | null) => row?.kind === "history" && !fetched.has(row.id) && !openErrors.has(row.id)
        && !history.records.some(r => r.id === row.id) ? row.id : null;
    const missingId = isVisible ? unloaded(selection) ?? unloaded(active) : null;
    useEffect(() => {
        if (missingId === null) return;
        // A failure that lands after another row was picked is not its error.
        let current = true;
        invoke<FileHistoryRecord>("get_transcript_history", { id: missingId })
            .then(record => { if (record.kind !== "file") throw new Error("This transcript does not belong to Files"); if (!deletedRecordIdsRef.current.has(record.id)) setFetched(prev => new Map(prev).set(record.id, record)); })
            .catch(error => { if (current) setOpenErrors(prev => new Map(prev).set(missingId, `Could not open this transcript: ${String(error)}`)); });
        return () => { current = false; };
    }, [missingId]);
    const openError = [selection, active].map(row => row?.kind === "history" ? openErrors.get(row.id) : undefined).find(Boolean);

    // Retrying gives the job a new id: a selection on it follows.
    const retranscribeKeepingSelection = async (item: Parameters<typeof retranscribe>[0]) => {
        const id = await retranscribe(item);
        if (id) setSelection(current => current?.kind === "job" && current.id === item.id ? { kind: "job", id } : current);
    };

    const select = (next: Selection) => {
        setSelection(next);
        setMenuOpen(false); setConfirmDelete(false); setNotice(null); setActionError(null); setRenaming(null);
        setOpenErrors(new Map());
    };
    const selectRef = useRef(select);
    selectRef.current = select;
    useEffect(() => {
        if (!focusRequest) return;
        setQuery("");
        selectRef.current({ kind: "history", id: focusRequest.id });
    }, [focusRequest]);

    /** Right-click on a row: select it and open its menu at the pointer. */
    const openMenuAt = (event: React.MouseEvent, row: Selection) => {
        event.preventDefault();
        select(row);
        setMenuPoint({ x: event.clientX, y: event.clientY });
        setMenuOpen(true);
    };
    /** The context-menu key (or Shift+F10) on a focused row opens the same menu. */
    const openMenuFromKey = (event: React.KeyboardEvent, row: Selection) => {
        event.preventDefault();
        const box = event.currentTarget.getBoundingClientRect();
        select(row);
        setMenuPoint({ x: box.left + 24, y: box.bottom - 6 });
        setMenuOpen(true);
    };

    const runAction = async (label: string, action: () => Promise<unknown>) => {
        setActionError(null); setNotice(null); setMenuOpen(false);
        try { await action(); } catch (error) { setActionError(`${label}: ${String(error)}`); }
    };
    const exportTranscript = (name: string, text: string) => runAction("Could not export", async () => {
        const path = await save({ title: "Export transcript", defaultPath: `${safeFileName(name.replace(/\.[^.]+$/, ""), "transcript")}.txt`,
            filters: [{ name: "Text", extensions: ["txt", "md"] }] });
        if (!path) return;
        await invoke("export_file_transcript", { path, text });
        setNotice("Transcript exported.");
    });
    const revealSource = (path: string) => runAction("Could not show the file", () => invoke("reveal_file_source", { path }));
    const deleteRecord = (record: FileHistoryRecord) => runAction("Could not remove the transcript", async () => {
        await invoke("delete_transcript_history", { id: record.id });
        deletedRecordIdsRef.current.add(record.id);
        // History hides this session's saved copy. Remove that copy as well so
        // it cannot reappear when the refreshed history no longer contains it.
        if (record.job_id) setFiles(previous => previous.filter(file => file.id !== record.job_id));
        setFetched(previous => { const next = new Map(previous); next.delete(record.id); return next; });
        setHits(previous => previous?.filter(hit => hit.id !== record.id) ?? null);
        setSelection(null); setConfirmDelete(false);
        void history.refresh();
    });

    const processingOnOtherModel = files.some(
        (file) => file.status === "processing" &&
            (file.engine !== queueProps.activeEngine || file.modelId !== currentActiveModelId)
    );
    const left = files.filter(f => f.status === "queued" || f.status === "processing").length;
    const batchFinished = files.filter(f => f.status === "done" || f.status === "error" || f.status === "cancelled").length;
    const hasActive = left > 0;
    const isEmpty = files.length === 0 && history.records.length === 0 && !history.loading && !query;
    const totalAudioMs = history.records.reduce((sum, r) => sum + (r.duration_ms ?? 0), 0);

    const shared = {
        titles, renaming, setRenaming, rememberTitle, query, menuAnchorRef, menuOpen, setMenuOpen, setMenuPoint, menuPoint,
        copyText, exportTranscript, isDisabled, activeEngineRef, activeModelIdRef, onProcessAsMeeting, revealSource, setNotice,
    };

    return (
        <div className={`file-panel files-library${isDragOver ? " files-library--dragover" : ""}${(selection && (selectedJob || selectedRecord)) ? " files-library--has-selection" : ""}`}
            id="file-drop-zone" data-testid="file-drop-zone" role="region" aria-label="Audio file drop zone"
            onDragOver={isDisabled ? undefined : onDragOver} onDragLeave={isDisabled ? undefined : onDragLeave} onDrop={isDisabled ? undefined : onDrop}>
            <div className="files-header">
                <div className="files-header-title">
                    <h1>Files</h1>
                    <p>{history.records.length > 0 ? `${history.records.length}${history.hasMore ? "+" : ""} saved ${history.records.length === 1 ? "transcript" : "transcripts"}${totalAudioMs > 0 ? ` · ${formatDuration(totalAudioMs)}${history.hasMore ? "+" : ""} of audio` : ""}` : "Transcribe recordings, lectures and voice memos"}</p>
                </div>
                {isVoiceEnrolling ? <p id="file-header-enrolling" data-testid="file-header-enrolling" className="files-header-busy" role="status">Voice setup in progress · finish it before adding files</p>
                    : isModelLoading ? <p id="file-header-model-loading" data-testid="file-header-model-loading" className="files-header-busy" role="status">Loading model… you can add files once it's ready</p> : null}
                <button type="button" id="file-browse-btn" data-testid="file-browse-btn" className="files-btn files-btn--primary"
                    onClick={handleBrowse} disabled={isDisabled} aria-label="Browse audio files"><IconPlus size={13} /> Add files</button>
            </div>
            {importError && <p id="file-import-error" data-testid="file-import-error" className="file-card-error" role="alert">{importError}</p>}
            {copyError && <p id="file-copy-error" data-testid="file-copy-error" className="file-card-error" role="alert">{copyError}</p>}

            {isEmpty ? (
                <div className="files-empty">
                    <div className="file-drop-icon" aria-hidden="true">
                        <svg width="40" height="40" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.5" strokeLinecap="round" strokeLinejoin="round">
                            <path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" /><polyline points="17 8 12 3 7 8" /><line x1="12" y1="3" x2="12" y2="15" />
                        </svg>
                    </div>
                    <p className="file-drop-title">Drop audio files here</p>
                    <p className="file-drop-hint">One or more files · WAV, MP3, M4A, FLAC, OGG, MP4. Transcripts are saved here; the audio stays where it is.</p>
                </div>
            ) : (
                <div className="files-shell">
                    {FileLibraryList({
                        query, setQuery, searchError, historyError: history.error, historyLoading: history.loading, historyEmpty: history.records.length === 0,
                        historyHasMore: history.hasMore, loadMore: () => void history.loadMore(), hits, needle, sessionMatches, visibleHistoryRows,
                        titles, active, select, openMenuAt, openMenuFromKey, removeFile, hasActive, paused, left, pauseError,
                        togglePause: () => void togglePause(), cancelAll, batchFinished, processingOnOtherModel,
                    })}
                    {FileTranscriptDetail({
                        activeJob, activeRecord, setSelection, notice, actionError: actionError ?? openError ?? null,
                        job: { ...shared, setHistoryRefreshKey, retranscribe: retranscribeKeepingSelection, cancelTranscription, paused, togglePause: () => void togglePause(), removeFile, retryHistorySave, stepsFor, setStepsFor },
                        history: {
                            ...shared, setFetched, refreshHistory: () => void history.refresh(), addPaths,
                            stepsFor, setStepsFor, confirmDelete, setConfirmDelete, deleteRecord,
                            historyHasRecord: !!activeRecord && history.records.some(r => r.id === activeRecord.id),
                            fetchedHasRecord: !!activeRecord && fetched.has(activeRecord.id),
                        },
                    })}
                </div>
            )}
            {isDragOver && <div className="files-drop-overlay" aria-hidden="true">Drop to add files</div>}
        </div>
    );
}

export const FileTranscriptionPanel = memo(FileTranscriptionPanelComponent);
