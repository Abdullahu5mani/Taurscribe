/**
 * Auto-record for a detected meeting.
 *
 * Recording starts as soon as the call is detected, so the start of a meeting
 * is never lost to a countdown. The saved delay is now a window in which the
 * user can still discard that recording (✕ on the banner).
 *
 * The settings it needs arrive asynchronously, so cancelling has to cover the
 * still-pending settings read as well as the window: a banner dismissed (or a
 * call that ended) while settings were loading must not start a recording.
 */
export interface AutoRecordOptions {
    /** Resolves to [auto-record enabled, seconds in which it can be discarded]. */
    loadSettings: () => Promise<[boolean, number | undefined]>;
    defaultDelay: number;
    isRecording: () => boolean;
    start: () => void;
    /** Seconds left to discard the new recording, or null when that window is closed. */
    onCountdown: (secondsLeft: number | null) => void;
}

/** Starts the auto-record flow; returns a function that cancels it. */
export function scheduleAutoRecord(opts: AutoRecordOptions): () => void {
    let cancelled = false;
    let timer: ReturnType<typeof setInterval> | null = null;

    const stopTimer = () => {
        if (timer !== null) {
            clearInterval(timer);
            timer = null;
        }
    };

    opts.loadSettings()
        .then(([autoRecord, savedDelay]) => {
            if (cancelled || !autoRecord || opts.isRecording()) return;
            opts.start();
            let timeLeft = savedDelay ?? opts.defaultDelay;
            if (timeLeft <= 0) return;
            opts.onCountdown(timeLeft);
            timer = setInterval(() => {
                if (cancelled) return;
                timeLeft -= 1;
                if (timeLeft <= 0) {
                    stopTimer();
                    opts.onCountdown(null);
                } else {
                    opts.onCountdown(timeLeft);
                }
            }, 1000);
        })
        .catch(() => {});

    return () => {
        cancelled = true;
        stopTimer();
        opts.onCountdown(null);
    };
}
