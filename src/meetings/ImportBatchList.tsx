import type { ImportItem } from "./importBatch";

const STATUS_LABEL: Record<ImportItem["status"], string> = {
    waiting: "Waiting",
    processing: "Processing",
    done: "Imported",
    failed: "Failed",
    stopped: "Not imported",
};

/**
 * A short name for the meeting job's current step, for the processing row.
 * Transcription reaching 100% is not the end: speakers are found and the
 * meeting saved after it, and a row frozen at "100%" looked stuck.
 */
export function shortImportStage(stage?: string | null): string | null {
    const s = stage?.toLowerCase() ?? "";
    if (!s) return null;
    if (s.startsWith("stopping")) return "Stopping…";
    if (s.includes("speaker")) return "Finding speakers…";
    if (s.startsWith("saving")) return "Saving…";
    if (s.includes("loading")) return "Loading model…";
    if (s.includes("decod") || s.includes("convert")) return "Reading audio…";
    if (s.includes("noise") || s.includes("echo")) return "Cleaning audio…";
    return null;
}

/**
 * One row per meeting in an import batch. The processing row shows the live
 * percentage of the meeting being transcribed, then the step it is on;
 * finished rows open the meeting.
 */
export function ImportBatchList({ items, percent, stage, onOpen }: {
    items: ImportItem[];
    /** Transcription progress of the row being processed (0–100), when known. */
    percent?: number | null;
    /** The processing job's current step, as the backend reports it. */
    stage?: string | null;
    onOpen: (meetingId: number) => void;
}) {
    return (
        <ol className="import-batch-list" id="import-batch-list" data-testid="import-batch-list" aria-label="Meetings in this import">
            {items.map((item, index) => {
                const processing = item.status === "processing";
                const transcribing = processing && percent != null && percent < 100;
                // Before and after transcription the row says what it is doing,
                // over a moving bar, rather than sitting at 0% or 100%.
                const step = processing && !transcribing ? shortImportStage(stage) ?? (percent != null ? "Finishing…" : null) : null;
                const live = transcribing || step != null;
                const opens = item.status === "done" && item.meetingId != null;
                return (
                    <li key={index} className={`import-batch-row import-batch-row--${item.status}${opens ? " import-batch-row--opens" : ""}`} data-testid={`import-batch-row-${index}`}
                        onClick={opens ? e => { if (!(e.target as HTMLElement).closest("button")) onOpen(item.meetingId!); } : undefined}>
                        <span className="import-batch-mark" aria-hidden="true" />
                        <span className="import-batch-title" title={item.error ? `${item.title}\n${item.error}` : item.title}>
                            {opens ? (
                                <button type="button" className="import-batch-open" id={`import-batch-open-${index}`} data-testid={`import-batch-open-${index}`}
                                    onClick={() => onOpen(item.meetingId!)}>{item.title}</button>
                            ) : item.title}
                            {item.files > 1 && <span className="import-batch-files"> · {item.files} files</span>}
                        </span>
                        <span className="import-batch-status">
                            {transcribing ? `${percent}%` : step ?? (item.status === "waiting" && item.queued ? "Waiting for Taurscribe Actions" : STATUS_LABEL[item.status])}
                        </span>
                        {live && (transcribing ? (
                            <span id={`import-batch-bar-${index}`} data-testid={`import-batch-bar-${index}`} className="import-batch-bar" role="progressbar" aria-label={`${item.title} transcription progress`}
                                aria-valuemin={0} aria-valuemax={100} aria-valuenow={percent!}>
                                <span style={{ width: `${percent}%` }} />
                            </span>
                        ) : (
                            <span id={`import-batch-busy-${index}`} data-testid={`import-batch-busy-${index}`} className="import-batch-bar import-batch-bar--busy" role="progressbar" aria-label={`${item.title}: ${step}`}>
                                <span />
                            </span>
                        ))}
                    </li>
                );
            })}
        </ol>
    );
}
