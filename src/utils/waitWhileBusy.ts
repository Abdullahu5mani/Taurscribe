/**
 * Long jobs (importing recordings, NuExtract naming / summaries / action items,
 * aligning timings) share one lock in the backend, so only one runs at a time.
 * A job that finds the lock taken gets one of these "busy" errors. Batches wait
 * for their turn instead of failing every remaining item.
 */
const BUSY = [
    "A recording is starting or finishing",
    "A model switch is in progress",
    "NuExtract3 is busy",
    "Action-item generation is already running",
    "Wait for the speech model to finish loading",
    "A model is already loading",
];

export const isBusyError = (reason: unknown) => BUSY.some(text => String(reason).includes(text));

/** Runs `job`, and while it fails only because another job holds the lock,
 *  calls `onWait` once and tries again every `pollMs` until it runs or
 *  `shouldStop` says to give up (then the last busy error is thrown). */
export async function waitWhileBusy<T>(job: () => Promise<T>, options: { shouldStop?: () => boolean; onWait?: () => void; pollMs?: number; sleep?: (ms: number) => Promise<void> } = {}): Promise<T> {
    const { shouldStop = () => false, onWait, pollMs = 2000, sleep = ms => new Promise<void>(resolve => setTimeout(resolve, ms)) } = options;
    let waited = false;
    for (;;) {
        try { return await job(); }
        catch (reason) {
            if (!isBusyError(reason) || shouldStop()) throw reason;
            if (!waited) { waited = true; onWait?.(); }
            await sleep(pollMs);
            if (shouldStop()) throw reason;
        }
    }
}
