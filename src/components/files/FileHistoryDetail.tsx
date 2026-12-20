import { invoke } from "@tauri-apps/api/core";
import { formatModelDisplay } from "../../utils/modelDisplay";
import { importMethodLabel } from "../../utils/fileHistory";
import type { FileHistoryRecord, FileImportMethod } from "../../types/fileHistory";
import { FileLibraryTitle } from "../FileLibraryTitle";
import { IconCopy, IconDownloadFile } from "../Icons";
import { FileActionsMenu } from "./FileActionsMenu";
import { engineLabel, formatDuration, formatRealtime, highlight, speedPhrase, stripExt } from "./fileText";

export function FileHistoryDetail({
    record, titles, renaming, setRenaming, rememberTitle, setFetched, refreshHistory, query, menuAnchorRef, menuOpen, setMenuOpen,
    setMenuPoint, menuPoint, copyText, exportTranscript, setNotice, isDisabled, activeEngineRef, activeModelIdRef, onProcessAsMeeting,
    revealSource, addPaths, stepsFor, setStepsFor, confirmDelete, setConfirmDelete, deleteRecord, historyHasRecord, fetchedHasRecord,
}: {
    record: FileHistoryRecord;
    titles: Record<string, string>;
    renaming: string | null;
    setRenaming: (key: string | null) => void;
    rememberTitle: (key: string, title: string) => void;
    setFetched: React.Dispatch<React.SetStateAction<Map<number, FileHistoryRecord>>>;
    refreshHistory: () => void;
    query: string;
    menuAnchorRef: React.RefObject<HTMLButtonElement | null>;
    menuOpen: boolean;
    setMenuOpen: React.Dispatch<React.SetStateAction<boolean>>;
    setMenuPoint: (point: { x: number; y: number } | null) => void;
    menuPoint: { x: number; y: number } | null;
    copyText: (text: string) => Promise<boolean>;
    exportTranscript: (name: string, text: string) => void;
    setNotice: (notice: string | null) => void;
    isDisabled: boolean;
    activeEngineRef: { current: string };
    activeModelIdRef: { current: string | null };
    onProcessAsMeeting?: (path: string, title: string) => void;
    revealSource: (path: string) => void;
    addPaths: (paths: string[], method: FileImportMethod) => void;
    stepsFor: string | null;
    setStepsFor: React.Dispatch<React.SetStateAction<string | null>>;
    confirmDelete: boolean;
    setConfirmDelete: (value: boolean) => void;
    deleteRecord: (record: FileHistoryRecord) => void;
    historyHasRecord: boolean;
    fetchedHasRecord: boolean;
}) {
    const name = record.audio_source ?? record.source_path?.split(/[\\/]/).pop() ?? "Audio file";
    const loading = !historyHasRecord && !fetchedHasRecord;
    return (
        <>
            <div className="files-detail-head">
                <div className="files-detail-title">
                    <FileLibraryTitle key={record.id} title={titles[`rec:${record.id}`] ?? record.display_name ?? stripExt(name)}
                        originalName={name}
                        editing={renaming === `rec:${record.id}`} onEditingChange={open => setRenaming(open ? `rec:${record.id}` : null)}
                        onRename={async title => {
                            await invoke("rename_file_transcript", { id: record.id, title });
                            rememberTitle(`rec:${record.id}`, title);
                            setFetched(previous => new Map(previous).set(record.id, { ...record, display_name: title }));
                            void refreshHistory();
                        }} />
                    <p className="files-detail-meta">
                        <span>{new Date(record.created_at).toLocaleString(undefined, { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" })}</span>
                        {record.duration_ms != null && <span>{formatDuration(record.duration_ms)}</span>}
                        {record.engine && <span title={record.model_id ?? undefined}>{engineLabel(record.engine, record.model_id)}</span>}
                        {record.duration_ms != null && record.processing_time_ms != null && speedPhrase(record.duration_ms, record.processing_time_ms) && (
                            <span title={`${formatRealtime(record.duration_ms, record.processing_time_ms)} overall speed: file length divided by total processing time`}>{speedPhrase(record.duration_ms, record.processing_time_ms)}</span>
                        )}
                    </p>
                </div>
                <div className="files-detail-actions">
                    <button type="button" id={`file-history-copy-${record.id}`} data-testid={`file-history-copy-${record.id}`} className="files-btn"
                        onClick={() => void copyText(record.transcript).then(ok => { if (ok) setNotice("Transcript copied."); })} disabled={loading}><IconCopy size={13} /> Copy</button>
                    <button type="button" id={`file-history-export-${record.id}`} data-testid={`file-history-export-${record.id}`} className="files-btn"
                        onClick={() => void exportTranscript((titles[`rec:${record.id}`] ?? record.display_name) ? `${titles[`rec:${record.id}`] ?? record.display_name}.txt` : name, record.transcript)} disabled={loading}><IconDownloadFile size={13} /> Export</button>
                    <div className="files-menu">
                        <button ref={menuAnchorRef} type="button" className="files-btn files-btn--icon" aria-haspopup="menu" aria-expanded={menuOpen}
                            id={`file-history-more-${record.id}`} data-testid={`file-history-more-${record.id}`} aria-label={`More actions for ${name}`}
                            onClick={() => { setMenuPoint(null); setMenuOpen(open => !open); setConfirmDelete(false); }}>⋯</button>
                        {FileActionsMenu({
                            record, anchorRef: menuAnchorRef, anchorPoint: menuPoint, menuOpen, setMenuOpen, copyText, exportTranscript,
                            revealSource, setNotice, setRenaming, isDisabled, onProcessAsMeeting, titles, activeEngineRef, activeModelIdRef,
                            loadingFull: loading, confirmDelete, setConfirmDelete, addPaths, deleteRecord,
                        })}
                    </div>
                </div>
            </div>
            <button id={`file-history-details-${record.id}`} data-testid={`file-history-details-${record.id}`} type="button" className="files-link" aria-expanded={stepsFor === `rec:${record.id}`}
                onClick={() => setStepsFor(open => open === `rec:${record.id}` ? null : `rec:${record.id}`)}>
                {stepsFor === `rec:${record.id}` ? "Hide details" : "Details"}
            </button>
            {stepsFor === `rec:${record.id}` && (
                <dl className="file-history-metadata">
                    <dt>Model</dt><dd>{record.model_id ? <>{formatModelDisplay(record.model_id)} <code>({record.model_id})</code></> : "Unknown (older entry)"}</dd>
                    <dt>Source path</dt><dd>{record.source_path ?? "Not recorded for this older entry"}</dd>
                    <dt>Imported via</dt><dd>{importMethodLabel(record.import_method)}</dd>
                    {record.processing_time_ms != null && <><dt>Processing time</dt><dd>{(record.processing_time_ms / 1000).toFixed(1)} seconds</dd></>}
                </dl>
            )}
            {loading ? <p id={`file-history-loading-${record.id}`} data-testid={`file-history-loading-${record.id}`} className="files-detail-empty" role="status">Loading transcript…</p>
                : <div className="files-transcript" tabIndex={0} data-testid={`file-history-transcript-${record.id}`}><span className="files-transcript-text">{highlight(record.transcript, query)}</span></div>}
        </>
    );
}
