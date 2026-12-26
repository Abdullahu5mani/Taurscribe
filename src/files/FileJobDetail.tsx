import { invoke } from "@tauri-apps/api/core";
import { FileLibraryTitle } from "./FileLibraryTitle";
import { IconCopy, IconDownloadFile, IconPlay, IconRetry } from "../shared/Icons";
import type { FileItem } from "./fileTypes";
import { FileActionsMenu } from "./FileActionsMenu";
import { backendLabel, engineLabel, formatDuration, formatRealtime, highlight, phaseLabel, speedPhrase, stepCaption, stepGlyph, stepState, stripExt } from "./fileText";

function fileSteps(item: FileItem) {
    const steps: [string, string][] = [
        ["model", `Load ${engineLabel(item.engine, item.modelId)}${backendLabel(item.backend)}`],
        ["open", "Open and decode file"],
        ["convert", "Convert to 16 kHz mono (streamed)"],
        ["speech", "Find speech and prepare audio (streamed)"],
        ["recognize", `Transcribe with ${engineLabel(item.engine, item.modelId)}${backendLabel(item.backend)}`],
        ["finalize", "Prepare transcript"],
        ["save", "Save to history"],
    ];
    return (
        <ol className="file-pipeline-checklist" aria-label={`Transcription steps for ${item.name}`}>
            {steps.map(([key, label]) => {
                const state = stepState(item, key);
                return <li key={key} data-step={key} data-state={state}><span aria-hidden="true">{stepGlyph(state)}</span><span>{label}</span><small>{stepCaption(state)}</small></li>;
            })}
        </ol>
    );
}

export function FileJobDetail({
    item, titles, renaming, setRenaming, rememberTitle, setHistoryRefreshKey, query, menuAnchorRef, menuOpen, setMenuOpen, setMenuPoint,
    copyText, exportTranscript, isDisabled, activeEngineRef, activeModelIdRef, retranscribe, cancelTranscription, paused, togglePause,
    onProcessAsMeeting, revealSource, setNotice, removeFile, setSelection, menuPoint, retryHistorySave, stepsFor, setStepsFor,
}: {
    item: FileItem;
    titles: Record<string, string>;
    renaming: string | null;
    setRenaming: (key: string | null) => void;
    rememberTitle: (key: string, title: string) => void;
    setHistoryRefreshKey: React.Dispatch<React.SetStateAction<number>>;
    query: string;
    menuAnchorRef: React.RefObject<HTMLButtonElement | null>;
    menuOpen: boolean;
    setMenuOpen: React.Dispatch<React.SetStateAction<boolean>>;
    setMenuPoint: (point: { x: number; y: number } | null) => void;
    menuPoint: { x: number; y: number } | null;
    copyText: (text: string) => Promise<boolean>;
    exportTranscript: (name: string, text: string) => void;
    isDisabled: boolean;
    activeEngineRef: { current: string };
    activeModelIdRef: { current: string | null };
    retranscribe: (item: FileItem) => void;
    cancelTranscription: (item: FileItem) => void;
    paused: boolean;
    togglePause: () => void;
    onProcessAsMeeting?: (path: string, title: string) => void;
    revealSource: (path: string) => void;
    setNotice: (notice: string | null) => void;
    removeFile: (id: string) => void;
    setSelection: (selection: null) => void;
    retryHistorySave: (item: FileItem) => void;
    stepsFor: string | null;
    setStepsFor: React.Dispatch<React.SetStateAction<string | null>>;
}) {
    return (
        <>
            <div className="files-detail-head">
                <div className="files-detail-title">
                    <FileLibraryTitle key={item.id} title={titles[`job:${item.id}`] ?? stripExt(item.name)}
                        originalName={item.path.split(/[\\/]/).pop() ?? item.name}
                        editing={renaming === `job:${item.id}`} onEditingChange={open => setRenaming(open ? `job:${item.id}` : null)}
                        onRename={async title => {
                            // While the history row is still being written, the save applies the remembered title.
                            if (item.status === "done" && !item.historyError && !item.historySaving && item.transcript.trim()) {
                                await invoke("rename_file_transcript", { jobId: item.id, title });
                                setHistoryRefreshKey(key => key + 1);
                            }
                            rememberTitle(`job:${item.id}`, title);
                        }} />
                    <p className="files-detail-meta">
                        {item.status === "done" ? <>
                            <span>{new Date(item.completedAt ?? Date.now()).toLocaleString(undefined, { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" })}</span>
                            {item.audioDurationMs != null && <span>{formatDuration(item.audioDurationMs)}</span>}
                            <span title={item.modelId ?? undefined}>{engineLabel(item.engine, item.modelId)}</span>
                        </> : item.status === "queued" ? <span>Queued · will use {engineLabel(item.engine, item.modelId)}</span>
                        : item.status === "processing" ? <span>{engineLabel(item.engine, item.modelId)}</span>
                        : <span>{item.status === "cancelled" ? "Cancelled" : "Failed"}</span>}
                    </p>
                </div>
                <div className="files-detail-actions">
                    {item.status === "done" && <>
                        <button type="button" id={`file-copy-${item.id}`} data-testid={`file-copy-${item.id}`} className="files-btn"
                            onClick={() => copyText(item.transcript)} aria-label={`Copy transcript for ${item.name}`}><IconCopy size={13} /> Copy</button>
                        <button type="button" id={`file-export-${item.id}`} data-testid={`file-export-${item.id}`} className="files-btn"
                            onClick={() => void exportTranscript(titles[`job:${item.id}`] ? `${titles[`job:${item.id}`]}.txt` : item.name, item.transcript)}><IconDownloadFile size={13} /> Export</button>
                    </>}
                    {item.status === "processing" && (
                        <button type="button" id={`file-cancel-${item.id}`} data-testid={`file-cancel-${item.id}`} className="files-btn files-btn--danger"
                            onClick={() => cancelTranscription(item)} aria-label={`Cancel transcription for ${item.name}`}>Cancel</button>
                    )}
                    {item.status === "error" && (
                        <button type="button" id={`file-retry-${item.id}`} data-testid={`file-retry-${item.id}`} className="files-btn"
                            onClick={() => retranscribe(item)} disabled={isDisabled} aria-label={`Retry transcribing ${item.name}`}
                            title={`Retry with ${engineLabel(activeEngineRef.current, activeModelIdRef.current)}`}><IconRetry size={13} /> Retry</button>
                    )}
                    {item.status === "cancelled" && (
                        <button type="button" id={`file-run-${item.id}`} data-testid={`file-run-${item.id}`} className="files-btn"
                            onClick={() => retranscribe(item)} disabled={isDisabled} aria-label={`Transcribe ${item.name}`}><IconPlay size={12} /> Transcribe</button>
                    )}
                    {item.status !== "processing" && item.status !== "queued" && (
                        <div className="files-menu">
                            <button ref={menuAnchorRef} type="button" className="files-btn files-btn--icon" aria-haspopup="menu" aria-expanded={menuOpen}
                                id={`file-more-${item.id}`} data-testid={`file-more-${item.id}`} aria-label={`More actions for ${item.name}`}
                                onClick={() => { setMenuPoint(null); setMenuOpen(open => !open); }}>⋯</button>
                        </div>
                    )}
                    {FileActionsMenu({
                        item, anchorRef: menuAnchorRef, anchorPoint: menuPoint, menuOpen, setMenuOpen, copyText, exportTranscript,
                        revealSource, setNotice, setRenaming, isDisabled, onProcessAsMeeting, titles, activeEngineRef, activeModelIdRef,
                        retranscribe, cancelTranscription, togglePause, paused, removeFile, setSelection,
                    })}
                </div>
            </div>
            {item.status === "processing" && (
                <div className="files-detail-progress">
                    <p className="files-detail-phase">{phaseLabel(item)}</p>
                    {fileSteps(item)}
                    <span className="file-card-live-speed" data-testid={`file-live-speed-${item.id}`} title="Average speech audio recognized per second of model inference. Updates after each completed chunk; excludes model loading, decoding, and silence removal.">
                        {item.transcribedAudioMs != null && item.transcriptionTimeMs != null && formatRealtime(item.transcribedAudioMs, item.transcriptionTimeMs)
                            ? `${formatDuration(item.transcribedAudioMs)} of speech done · ${formatRealtime(item.transcribedAudioMs, item.transcriptionTimeMs)} real time`
                            : "Measuring speed…"}
                    </span>
                    {item.cancelError && <p id={`file-cancel-error-${item.id}`} data-testid={`file-cancel-error-${item.id}`} className="file-card-error" role="alert">{item.cancelError}</p>}
                </div>
            )}
            {item.status === "queued" && <p className="files-detail-empty">Waiting for the files ahead of it.</p>}
            {item.status === "error" && item.error && (
                <p id={`file-error-${item.id}`} data-testid={`file-error-${item.id}`} className="file-card-error" role="alert">{item.error}</p>
            )}
            {item.status === "done" && item.historySaving && fileSteps(item)}
            {item.status === "done" && item.historySaving && (
                <p id={`file-history-saving-${item.id}`} data-testid={`file-history-saving-${item.id}`} className="files-detail-note" role="status">Saving transcript to history…</p>
            )}
            {item.status === "done" && item.historyError && (
                <p id={`file-history-error-${item.id}`} data-testid={`file-history-error-${item.id}`} className="file-card-error" role="alert">
                    Transcript ready, but history save failed: {item.historyError}{" "}
                    <button id={`file-retry-history-save-${item.id}`} data-testid={`file-retry-history-save-${item.id}`} type="button"
                        className="files-btn" onClick={() => retryHistorySave(item)} disabled={item.historySaving}
                        title="Retry saving transcript to history">Retry save</button>
                </p>
            )}
            {item.status !== "queued" && item.status !== "processing" && !item.historySaving && (
                <>
                    <button id={`file-details-${item.id}`} data-testid={`file-details-${item.id}`} type="button" className="files-link"
                        aria-label={`Transcription details for ${item.name}`} aria-expanded={stepsFor === `job:${item.id}`}
                        onClick={() => setStepsFor(open => open === `job:${item.id}` ? null : `job:${item.id}`)}>
                        {stepsFor === `job:${item.id}` ? "Hide steps" : "Show steps"}
                    </button>
                    {stepsFor === `job:${item.id}` && fileSteps(item)}
                    {stepsFor === `job:${item.id}` && item.status === "done" && item.audioDurationMs != null && item.processingTimeMs != null && speedPhrase(item.audioDurationMs, item.processingTimeMs) && (
                        <p className="files-detail-note" title="File length divided by total processing time, including model loading and decoding">
                            {speedPhrase(item.audioDurationMs, item.processingTimeMs)!.replace(/^./, c => c.toUpperCase())}
                        </p>
                    )}
                </>
            )}
            {item.status === "done" && (item.transcript
                ? <div id={`file-transcript-text-${item.id}`} data-testid={`file-transcript-text-${item.id}`} className="files-transcript" tabIndex={0}><span className="files-transcript-text">{highlight(item.transcript, query)}</span></div>
                : <p className="files-detail-empty">No speech was recognized in this file.</p>)}
        </>
    );
}
