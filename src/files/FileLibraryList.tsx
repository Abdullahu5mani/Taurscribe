import type { FileHistoryRecord } from "../shared/types/fileHistory";
import { IconClock, IconFileText, IconSearch, IconWarning, IconX } from "../shared/Icons";
import type { LibraryHit } from "../shared/LibrarySearch";
import type { FileItem, Selection } from "./fileTypes";
import { dayLabel, formatDuration, highlight, passage, phaseLabel, stripExt } from "./fileText";

function rowIcon(status: FileItem["status"] | "saved") {
    return status === "processing" ? <span className="files-row-spinner" aria-hidden="true" />
        : status === "queued" ? <IconClock size={14} />
        : status === "error" ? <IconWarning size={14} />
        : status === "cancelled" ? <IconX size={14} />
        : <IconFileText size={14} />;
}

export function FileLibraryList({
    query, setQuery, searchError, historyError, historyLoading, historyEmpty, historyHasMore, loadMore, hits, needle,
    sessionMatches, visibleHistoryRows, titles, active, select, openMenuAt, openMenuFromKey, removeFile,
    hasActive, paused, left, pauseError, togglePause, cancelAll, batchFinished, processingOnOtherModel,
}: {
    query: string;
    setQuery: (query: string) => void;
    searchError: string | null;
    historyError: string | null;
    historyLoading: boolean;
    historyEmpty: boolean;
    historyHasMore: boolean;
    loadMore: () => void;
    hits: LibraryHit[] | null;
    needle: string;
    sessionMatches: FileItem[];
    visibleHistoryRows: FileHistoryRecord[];
    titles: Record<string, string>;
    active: Selection | null;
    select: (next: Selection) => void;
    openMenuAt: (event: React.MouseEvent, row: Selection) => void;
    openMenuFromKey: (event: React.KeyboardEvent, row: Selection) => void;
    removeFile: (id: string) => void;
    hasActive: boolean;
    paused: boolean;
    left: number;
    pauseError: string | null;
    togglePause: () => void;
    cancelAll: () => void;
    batchFinished: number;
    processingOnOtherModel: boolean;
}) {
    const sessionRow = (item: FileItem) => {
        const isSelected = active?.kind === "job" && active.id === item.id;
        const trailing = item.status === "queued" ? "Queued"
            : item.status === "error" ? "Failed"
            : item.status === "cancelled" ? "Cancelled"
            : item.status === "done" && item.audioDurationMs != null ? formatDuration(item.audioDurationMs) : "";
        return (
            <div key={item.id} id={`file-card-${item.id}`} data-testid={`file-card-${item.id}`} role="article"
                aria-label={`File ${item.name}, status ${item.status}`}
                className={`files-row file-card--${item.status}${isSelected ? " files-row--selected" : ""}`}>
                <button type="button" className="files-row-main" aria-current={isSelected ? "true" : undefined}
                    id={`file-select-${item.id}`} data-testid={`file-select-${item.id}`}
                    onClick={() => select({ kind: "job", id: item.id })} title={item.path}
                    onContextMenu={e => openMenuAt(e, { kind: "job", id: item.id })}
                    onKeyDown={e => { if (e.key === "ContextMenu" || (e.shiftKey && e.key === "F10")) openMenuFromKey(e, { kind: "job", id: item.id }); }}>
                    <span className={`files-row-icon files-row-icon--${item.status}`}>{rowIcon(item.status)}</span>
                    <span className="files-row-text">
                        <span className="files-row-name">{titles[`job:${item.id}`] ?? stripExt(item.name)}</span>
                        {item.status === "processing" && <span className="files-row-sub" id={`file-phase-${item.id}`} data-testid={`file-phase-${item.id}`} role="status">{phaseLabel(item)}</span>}
                        {item.status === "done" && item.historySaving && <span className="files-row-sub">Saving…</span>}
                        {item.status === "done" && item.historyError && <span className="files-row-sub files-row-sub--warn">Not saved to history</span>}
                    </span>
                    {trailing && <span className={`files-row-trailing${item.status === "error" ? " files-row-trailing--warn" : ""}`}>{trailing}</span>}
                </button>
                {item.status === "queued" && (
                    <button type="button" id={`file-remove-${item.id}`} data-testid={`file-remove-${item.id}`} className="files-row-remove"
                        onClick={() => removeFile(item.id)} title="Remove from queue" aria-label={`Remove ${item.name}`}><IconX size={11} /></button>
                )}
            </div>
        );
    };

    const historyRow = (record: FileHistoryRecord) => {
        const isSelected = active?.kind === "history" && active.id === record.id;
        const hit = hits?.find(h => h.id === record.id);
        const name = record.audio_source ?? record.source_path?.split(/[\\/]/).pop() ?? "Audio file";
        return (
            <div key={`h${record.id}`} className={`files-row files-row--saved${isSelected ? " files-row--selected" : ""}`}>
                <button type="button" className="files-row-main" aria-current={isSelected ? "true" : undefined}
                    id={`file-history-row-${record.id}`} data-testid={`file-history-row-${record.id}`}
                    onClick={() => select({ kind: "history", id: record.id })} title={record.source_path ?? undefined}
                    onContextMenu={e => openMenuAt(e, { kind: "history", id: record.id })}
                    onKeyDown={e => { if (e.key === "ContextMenu" || (e.shiftKey && e.key === "F10")) openMenuFromKey(e, { kind: "history", id: record.id }); }}>
                    <span className="files-row-icon">{rowIcon("saved")}</span>
                    <span className="files-row-text">
                        <span className="files-row-name">{titles[`rec:${record.id}`] ?? record.display_name ?? stripExt(name)}</span>
                        {hit && <span className="files-row-sub files-row-snippet">{highlight(passage(hit.text, query), query)}</span>}
                    </span>
                    <span className="files-row-trailing">{record.duration_ms != null ? formatDuration(record.duration_ms) : ""}</span>
                </button>
            </div>
        );
    };

    // Typed, but the search across every transcript hasn't answered yet.
    const searching = !!query.trim() && hits === null && !searchError;
    const groups: { label: string; rows: React.ReactNode[] }[] = [];
    const groupFor = (label: string) => {
        let group = groups.find(g => g.label === label);
        if (!group) { group = { label, rows: [] }; groups.push(group); }
        return group;
    };
    for (const item of sessionMatches) groupFor(hits || needle ? "This session" : "Today").rows.push(sessionRow(item));
    for (const record of visibleHistoryRows) groupFor(hits ? "Saved transcripts" : dayLabel(record.created_at)).rows.push(historyRow(record));

    return (
        <aside className="files-list" aria-label="Transcribed files">
            <label className="files-search">
                <IconSearch size={13} />
                <input type="search" id="files-search" data-testid="files-search" aria-label="Search transcripts" placeholder="Search transcripts"
                    value={query} onChange={e => setQuery(e.target.value)} onKeyDown={e => { if (e.key === "Escape") setQuery(""); }} />
            </label>
            {(hasActive || paused) && (
                <div id="file-queue-progress" data-testid="file-queue-progress" className="files-progress" role="status">
                    <div className="files-progress-head">
                        <span className="files-progress-label">{paused && hasActive ? `Paused · ${left} left` : hasActive ? `Transcribing · ${left} left` : "Paused"}</span>
                        {pauseError && <span id="file-pause-error" data-testid="file-pause-error" className="file-card-error" role="alert">{pauseError}</span>}
                        <span className="files-progress-actions">
                        <button type="button" id="file-queue-pause-all" data-testid="file-queue-pause-all"
                            className={`file-queue-pause${paused ? " file-queue-pause--paused" : ""}`} onClick={() => void togglePause()} aria-pressed={paused}
                            title={paused ? "Continue transcribing files" : "Stop after the current section; dictation keeps working"}>{paused ? "Resume" : "Pause all"}</button>
                        {hasActive && <button type="button" id="file-queue-cancel-all" data-testid="file-queue-cancel-all" className="file-queue-cancel-all"
                            onClick={cancelAll} aria-label="Cancel all queued and active file transcriptions">Cancel all</button>}
                        </span>
                    </div>
                    {hasActive && <div className="files-progress-bar" aria-hidden="true"><span style={{ width: `${Math.round(100 * batchFinished / Math.max(1, batchFinished + left))}%` }} /></div>}
                    {processingOnOtherModel && <p className="files-progress-note">The file in progress finishes on the model it started with. Queued files will use the model you just picked.</p>}
                </div>
            )}
            <div className="files-list-scroll">
                {searchError && <p id="file-search-error" data-testid="file-search-error" className="file-card-error" role="alert">Search failed: {searchError}</p>}
                {historyError && <p id="file-history-error" data-testid="file-history-error" className="file-card-error" role="alert">Could not load file history: {historyError}</p>}
                {groups.map(group => (
                    <section key={group.label} className="files-group" aria-label={group.label}>
                        <h3>{group.label}</h3>
                        {group.rows}
                    </section>
                ))}
                {query && groups.length === 0 && !searching && <p id="file-search-empty" data-testid="file-search-empty" className="files-list-empty" role="status">No transcript mentions “{query.trim()}”.</p>}
                {groups.length === 0 && (searching || (historyLoading && historyEmpty)) && (
                    <div id={searching ? "file-search-loading" : "file-history-loading"} data-testid={searching ? "file-search-loading" : "file-history-loading"}
                        className="library-skeleton" role="status" aria-label={searching ? "Searching" : "Loading history"}>
                        <span /><span /><span /><span />
                    </div>
                )}
                {!hits && historyHasMore && (
                    <button type="button" id="file-history-load-more-btn" data-testid="file-history-load-more-btn" className="files-load-more"
                        disabled={historyLoading} onClick={() => void loadMore()}>Load older transcripts</button>
                )}
            </div>
        </aside>
    );
}
