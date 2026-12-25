import { Menu } from "../shared/Menu";
import type { FileHistoryRecord } from "../shared/types/fileHistory";
import type { FileItem } from "./fileTypes";
import { engineLabel, stripExt } from "./fileText";

function finderName() {
    return navigator.userAgent.includes("Windows") ? "Explorer" : "Finder";
}

export function FileActionsMenu(props: {
    anchorRef: React.RefObject<HTMLButtonElement | null>;
    anchorPoint: { x: number; y: number } | null;
    menuOpen: boolean;
    setMenuOpen: (open: boolean) => void;
    copyText: (text: string) => Promise<boolean>;
    exportTranscript: (name: string, text: string) => void;
    revealSource: (path: string) => void;
    setNotice: (notice: string | null) => void;
    setRenaming: (key: string | null) => void;
    isDisabled: boolean;
    onProcessAsMeeting?: (path: string, title: string) => void;
    titles: Record<string, string>;
    activeEngineRef: { current: string };
    activeModelIdRef: { current: string | null };
    item?: FileItem;
    record?: FileHistoryRecord;
    loadingFull?: boolean;
    confirmDelete?: boolean;
    setConfirmDelete?: (value: boolean) => void;
    paused?: boolean;
    retranscribe?: (item: FileItem) => void;
    cancelTranscription?: (item: FileItem) => void;
    togglePause?: () => void;
    removeFile?: (id: string) => void;
    setSelection?: (selection: null) => void;
    addPaths?: (paths: string[], method: "drop" | "picker") => void;
    deleteRecord?: (record: FileHistoryRecord) => void;
}) {
    const {
        anchorRef, anchorPoint, menuOpen, setMenuOpen, copyText, exportTranscript, revealSource,
        setNotice, setRenaming, isDisabled, onProcessAsMeeting, titles, activeEngineRef, activeModelIdRef,
    } = props;
    if (props.item) {
        const item = props.item;
        return (
            <Menu anchorRef={anchorRef} anchorPoint={anchorPoint} open={menuOpen} onClose={() => setMenuOpen(false)} label={`Actions for ${item.name}`}>
                {item.status === "done" && <>
                    <button id={`file-menu-copy-${item.id}`} data-testid={`file-menu-copy-${item.id}`} type="button" role="menuitem" disabled={!item.transcript}
                        onClick={() => { setMenuOpen(false); void copyText(item.transcript).then(ok => { if (ok) setNotice("Transcript copied."); }); }}>Copy transcript</button>
                    <button id={`file-menu-export-${item.id}`} data-testid={`file-menu-export-${item.id}`} type="button" role="menuitem" disabled={!item.transcript}
                        onClick={() => { setMenuOpen(false); void exportTranscript(titles[`job:${item.id}`] ? `${titles[`job:${item.id}`]}.txt` : item.name, item.transcript); }}>Export…</button>
                    <div id={`file-menu-sep-after-export-${item.id}`} data-testid={`file-menu-sep-after-export-${item.id}`} className="app-menu-separator" role="separator" />
                    <button id={`file-menu-rename-${item.id}`} data-testid={`file-menu-rename-${item.id}`} type="button" role="menuitem" disabled={item.historySaving}
                        onClick={() => { setMenuOpen(false); setRenaming(`job:${item.id}`); }}>Rename…</button>
                    <button type="button" role="menuitem" id={`file-rerun-${item.id}`} data-testid={`file-rerun-${item.id}`}
                        onClick={() => { setMenuOpen(false); props.retranscribe?.(item); }} disabled={item.historySaving || isDisabled}
                        aria-label={`Re-transcribe ${item.name} with ${engineLabel(activeEngineRef.current, activeModelIdRef.current)}`}>
                        Re-run with {engineLabel(activeEngineRef.current, activeModelIdRef.current)}
                    </button>
                </>}
                {(item.status === "error" || item.status === "cancelled") && (
                    <button id={`file-menu-retry-${item.id}`} data-testid={`file-menu-retry-${item.id}`} type="button" role="menuitem" disabled={isDisabled} onClick={() => { setMenuOpen(false); props.retranscribe?.(item); }}>
                        {item.status === "error" ? "Retry" : "Transcribe"} with {engineLabel(activeEngineRef.current, activeModelIdRef.current)}
                    </button>
                )}
                {onProcessAsMeeting && item.status !== "processing" && (
                    <button type="button" role="menuitem" id={`file-as-meeting-${item.id}`} data-testid={`file-as-meeting-${item.id}`}
                        title="Transcribe it as a meeting: tell the speakers apart and write a summary"
                        onClick={() => { setMenuOpen(false); onProcessAsMeeting(item.path, titles[`job:${item.id}`] ?? stripExt(item.name)); }}>Process as meeting…</button>
                )}
                {item.status === "processing" && <>
                    <button id={`file-menu-cancel-${item.id}`} data-testid={`file-menu-cancel-${item.id}`} type="button" role="menuitem" className="app-menu-danger" onClick={() => { setMenuOpen(false); void props.cancelTranscription?.(item); }}>Cancel transcription</button>
                    <button id={`file-menu-pause-${item.id}`} data-testid={`file-menu-pause-${item.id}`} type="button" role="menuitem" onClick={() => { setMenuOpen(false); void props.togglePause?.(); }}>{props.paused ? "Resume all files" : "Pause all files"}</button>
                </>}
                <div id={`file-menu-sep-reveal-${item.id}`} data-testid={`file-menu-sep-reveal-${item.id}`} className="app-menu-separator" role="separator" />
                <button id={`file-menu-reveal-${item.id}`} data-testid={`file-menu-reveal-${item.id}`} type="button" role="menuitem" onClick={() => void revealSource(item.path)}>Show in {finderName()}</button>
                <button id={`file-menu-copy-path-${item.id}`} data-testid={`file-menu-copy-path-${item.id}`} type="button" role="menuitem" onClick={() => { setMenuOpen(false); void copyText(item.path).then(ok => { if (ok) setNotice("File path copied."); }); }}>Copy file path</button>
                {item.status !== "processing" && <>
                    <div id={`file-menu-sep-remove-${item.id}`} data-testid={`file-menu-sep-remove-${item.id}`} className="app-menu-separator" role="separator" />
                    <button type="button" role="menuitem" id={`file-remove-${item.id}`} data-testid={`file-remove-${item.id}`}
                        onClick={() => { setMenuOpen(false); if (!item.historySaving) { props.removeFile?.(item.id); props.setSelection?.(null); } }}
                        disabled={item.historySaving} aria-label={`Remove ${item.name}`}>{item.status === "queued" ? "Remove from queue" : "Remove from list"}</button>
                </>}
            </Menu>
        );
    }
    const record = props.record;
    if (!record) return null;
    const name = record.audio_source ?? record.source_path?.split(/[\\/]/).pop() ?? "Audio file";
    const path = record.source_path;
    const loadingFull = props.loadingFull ?? false;
    return (
        <Menu anchorRef={anchorRef} anchorPoint={anchorPoint} open={menuOpen} onClose={() => { setMenuOpen(false); props.setConfirmDelete?.(false); }} label={`Actions for ${name}`}>
            <button id={`file-menu-copy-${record.id}`} data-testid={`file-menu-copy-${record.id}`} type="button" role="menuitem" disabled={loadingFull}
                onClick={() => { setMenuOpen(false); void copyText(record.transcript).then(ok => { if (ok) setNotice("Transcript copied."); }); }}>Copy transcript</button>
            <button id={`file-menu-export-${record.id}`} data-testid={`file-menu-export-${record.id}`} type="button" role="menuitem" disabled={loadingFull}
                onClick={() => { setMenuOpen(false); void exportTranscript((titles[`rec:${record.id}`] ?? record.display_name) ? `${titles[`rec:${record.id}`] ?? record.display_name}.txt` : name, record.transcript); }}>Export…</button>
            <div id={`file-menu-sep-after-export-${record.id}`} data-testid={`file-menu-sep-after-export-${record.id}`} className="app-menu-separator" role="separator" />
            {path && <button id={`file-menu-again-${record.id}`} data-testid={`file-menu-again-${record.id}`} type="button" role="menuitem" disabled={isDisabled}
                onClick={() => { setMenuOpen(false); props.addPaths?.([path], record.import_method === "drop" ? "drop" : "picker"); }}>
                Transcribe again with {engineLabel(activeEngineRef.current, activeModelIdRef.current)}
            </button>}
            {path && onProcessAsMeeting && <button type="button" role="menuitem"
                id={`file-history-as-meeting-${record.id}`} data-testid={`file-history-as-meeting-${record.id}`}
                title="Transcribe it as a meeting: tell the speakers apart and write a summary"
                onClick={() => { setMenuOpen(false); onProcessAsMeeting(path, titles[`rec:${record.id}`] ?? record.display_name ?? stripExt(name)); }}>
                Process as meeting…
            </button>}
            <button id={`file-menu-rename-${record.id}`} data-testid={`file-menu-rename-${record.id}`} type="button" role="menuitem" disabled={loadingFull}
                onClick={() => { setMenuOpen(false); setRenaming(`rec:${record.id}`); }}>Rename…</button>
            {path && <>
                <div id={`file-menu-sep-reveal-${record.id}`} data-testid={`file-menu-sep-reveal-${record.id}`} className="app-menu-separator" role="separator" />
                <button id={`file-menu-reveal-${record.id}`} data-testid={`file-menu-reveal-${record.id}`} type="button" role="menuitem" onClick={() => void revealSource(path)}>
                    Show in {finderName()}
                </button>
                <button id={`file-menu-copy-path-${record.id}`} data-testid={`file-menu-copy-path-${record.id}`} type="button" role="menuitem" onClick={() => { setMenuOpen(false); void copyText(path).then(ok => { if (ok) setNotice("File path copied."); }); }}>Copy file path</button>
            </>}
            <div id={`file-menu-sep-delete-${record.id}`} data-testid={`file-menu-sep-delete-${record.id}`} className="app-menu-separator" role="separator" />
            <button type="button" role="menuitem" className="app-menu-danger"
                id={`file-history-delete-${record.id}`} data-testid={`file-history-delete-${record.id}`}
                onClick={() => props.confirmDelete ? void props.deleteRecord?.(record) : props.setConfirmDelete?.(true)}>
                {props.confirmDelete ? "Click again to delete" : "Delete transcript"}
            </button>
        </Menu>
    );
}
