/**
 * Frontend logging. `debug` and `info` print only in development builds
 * (`bun run dev`), so release builds and tests stay quiet; warnings and
 * errors always print.
 */
/* eslint-disable no-console -- this module is the one place that writes to the console */
const verbose = import.meta.env?.DEV === true;

export const log = {
    debug: (...args: unknown[]) => { if (verbose) console.debug(...args); },
    info: (...args: unknown[]) => { if (verbose) console.info(...args); },
    warn: (...args: unknown[]) => console.warn(...args),
    error: (...args: unknown[]) => console.error(...args),
};
