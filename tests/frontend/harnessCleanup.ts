// Bun scopes a hook registered by an imported module to the first test file
// that imports it, so hookHarness cannot register this itself: later files
// would keep components (and their timers) mounted into the next tests.
// Hooks registered in a preload run after every test in every file.
import { afterEach } from "bun:test";

afterEach(() => {
    const mounted: Set<() => void> | undefined = (globalThis as any).__hookHarnessMounted;
    for (const unmount of [...(mounted ?? [])]) unmount();
});

// Tests run as if Reduce Motion is on: things close at once instead of
// playing an exit animation, so tests check behaviour rather than timing.
if (typeof globalThis.matchMedia !== "function") {
    (globalThis as any).matchMedia = (query: string) => ({
        matches: query.includes("prefers-reduced-motion: reduce"), media: query,
        addEventListener() {}, removeEventListener() {}, addListener() {}, removeListener() {}, onchange: null, dispatchEvent: () => false,
    });
}
