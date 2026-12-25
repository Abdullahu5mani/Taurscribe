import { useEffect, useState } from 'react';
import { createSubscribers } from '../shared/subscribe';

/**
 * The meetings in the current (or last) "Import recordings" batch, one row per
 * meeting that will be created. Lives outside React so the list survives the
 * import dialog unmounting or the user switching tabs while the batch runs.
 */
export type ImportItemStatus = 'waiting' | 'processing' | 'done' | 'failed' | 'stopped';

export interface ImportItem {
    title: string;
    /** Waiting for another job (e.g. Taurscribe Actions naming meetings) to finish. */
    queued?: boolean;
    files: number;
    status: ImportItemStatus;
    meetingId?: number;
    error?: string;
}

export interface ImportBatch {
    items: ImportItem[];
    running: boolean;
}

let batch: ImportBatch | null = null;
let stopRequested = false;
const listeners = createSubscribers<undefined>();
const publish = (next: ImportBatch | null) => { batch = next; listeners.notify(undefined); };

export const getImportBatch = () => batch;
export function subscribeImportBatch(listener: () => void) {
    return listeners.subscribe(listener);
}
export function useImportBatch() {
    const [current, setCurrent] = useState(batch);
    useEffect(() => {
        setCurrent(batch);
        return subscribeImportBatch(() => setCurrent(batch));
    }, []);
    return current;
}

export function startImportBatch(items: { title: string; files: number }[]) {
    stopRequested = false;
    publish({ running: true, items: items.map(item => ({ ...item, status: 'waiting' })) });
}

export function updateImportItem(index: number, patch: Partial<ImportItem>) {
    if (!batch?.items[index]) return;
    publish({ ...batch, items: batch.items.map((item, i) => i === index ? { ...item, ...patch } : item) });
}

/** The user pressed Stop: a batch waiting for its turn gives up too. */
export function requestImportStop() { stopRequested = true; }
export const importStopRequested = () => stopRequested;

/** Stopping cancels the batch: whatever had not finished is marked stopped. */
export function stopRemainingImports() {
    if (!batch) return;
    publish({ ...batch, items: batch.items.map(item => item.status === 'waiting' || item.status === 'processing' ? { ...item, status: 'stopped' } : item) });
}

export function finishImportBatch() {
    if (batch) publish({ ...batch, running: false });
}

export function clearImportBatch() { publish(null); }

/**
 * What the importer does with the recordings a batch failed on, which it keeps:
 * import them again (opens the import dialog with them) or forget them.
 */
interface FailedImportActions { retry: () => void; discard: () => void }
let failedActions: FailedImportActions | null = null;
export function setFailedImportActions(actions: FailedImportActions | null) { failedActions = actions; }
export function retryFailedImports() { failedActions?.retry(); }
/** Dismissing a finished batch also forgets the recordings it failed on. */
export function dismissImportBatch() { failedActions?.discard(); publish(null); }

/** Failure reasons with how many meetings each stopped, most common first. */
export function importFailureReasons(items: ImportItem[]): { reason: string; count: number }[] {
    const counts = new Map<string, number>();
    for (const item of items) if (item.status === 'failed') {
        const reason = item.error?.trim() || 'Unknown error';
        counts.set(reason, (counts.get(reason) ?? 0) + 1);
    }
    return [...counts].map(([reason, count]) => ({ reason, count })).sort((a, b) => b.count - a.count);
}

export function importBatchCounts(items: ImportItem[]) {
    const count = (status: ImportItemStatus) => items.filter(item => item.status === status).length;
    return { total: items.length, done: count('done'), failed: count('failed'), stopped: count('stopped'), waiting: count('waiting') };
}
