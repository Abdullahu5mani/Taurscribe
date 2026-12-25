import { afterEach, expect, test } from 'bun:test';
import { clearImportBatch, dismissImportBatch, finishImportBatch, getImportBatch, importBatchCounts, importFailureReasons, retryFailedImports, setFailedImportActions, startImportBatch, stopRemainingImports, subscribeImportBatch, updateImportItem } from '../../../src/meetings/importBatch';

afterEach(() => clearImportBatch());

test('every meeting in a batch starts waiting and moves through its own status', () => {
    startImportBatch([{ title: '70-meeting', files: 1 }, { title: '71-meeting', files: 1 }, { title: 'joined', files: 3 }]);
    expect(getImportBatch()!.items.map(i => i.status)).toEqual(['waiting', 'waiting', 'waiting']);
    updateImportItem(0, { status: 'processing' });
    updateImportItem(0, { status: 'done', meetingId: 12 });
    updateImportItem(1, { status: 'failed', error: 'No speech was transcribed' });
    updateImportItem(2, { status: 'processing' });
    const batch = getImportBatch()!;
    expect(batch.running).toBe(true);
    expect(batch.items[0]).toMatchObject({ status: 'done', meetingId: 12 });
    expect(batch.items[1]).toMatchObject({ status: 'failed', error: 'No speech was transcribed' });
    expect(batch.items[2]).toMatchObject({ status: 'processing', files: 3 });
});

test('stopping marks unfinished meetings as not imported and keeps finished ones', () => {
    startImportBatch([{ title: 'a', files: 1 }, { title: 'b', files: 1 }, { title: 'c', files: 1 }]);
    updateImportItem(0, { status: 'done', meetingId: 1 });
    updateImportItem(1, { status: 'processing' });
    stopRemainingImports(); finishImportBatch();
    const batch = getImportBatch()!;
    expect(batch.running).toBe(false);
    expect(batch.items.map(i => i.status)).toEqual(['done', 'stopped', 'stopped']);
    expect(importBatchCounts(batch.items)).toEqual({ total: 3, done: 1, failed: 0, stopped: 2, waiting: 0 });
});

test('listeners hear every change and the list survives until dismissed', () => {
    let calls = 0;
    const unsubscribe = subscribeImportBatch(() => { calls++; });
    startImportBatch([{ title: 'a', files: 1 }]);
    updateImportItem(0, { status: 'done', meetingId: 3 });
    finishImportBatch();
    expect(getImportBatch()?.items[0].status).toBe('done');
    clearImportBatch();
    expect(getImportBatch()).toBeNull();
    unsubscribe();
    startImportBatch([{ title: 'b', files: 1 }]);
    expect(calls).toBe(4);
});

test('updates for rows that do not exist are ignored', () => {
    updateImportItem(0, { status: 'done' });
    expect(getImportBatch()).toBeNull();
    startImportBatch([{ title: 'a', files: 1 }]);
    updateImportItem(5, { status: 'done' });
    expect(getImportBatch()!.items).toHaveLength(1);
});

test("each failure reason is listed once, most common first", () => {
    startImportBatch(Array.from({ length: 6 }, (_, i) => ({ title: `m${i}`, files: 1 })));
    for (let i = 0; i < 5; i++) updateImportItem(i, { status: 'failed', error: i === 4 ? 'Disk full' : 'No Whisper speech model is downloaded.' });
    updateImportItem(5, { status: 'done', meetingId: 7 });
    expect(importFailureReasons(getImportBatch()!.items)).toEqual([
        { reason: 'No Whisper speech model is downloaded.', count: 4 },
        { reason: 'Disk full', count: 1 },
    ]);
});

test("retry and dismiss reach the importer; dismiss also clears the batch", () => {
    const calls: string[] = [];
    setFailedImportActions({ retry: () => calls.push('retry'), discard: () => calls.push('discard') });
    startImportBatch([{ title: 'a', files: 1 }]);
    retryFailedImports();
    dismissImportBatch();
    expect(calls).toEqual(['retry', 'discard']);
    expect(getImportBatch()).toBeNull();
    setFailedImportActions(null);
    retryFailedImports();
    expect(calls).toEqual(['retry', 'discard']);
});
