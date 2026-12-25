/**
 * Empties the webview's own storage (drafts, playback volume, dismissed
 * notices). It lives outside the app's data folders, and action-item drafts
 * there are keyed by meeting number: new meetings after a reset would
 * otherwise show the old meetings' drafts.
 */
export function clearWebStorage() {
    for (const name of ["localStorage", "sessionStorage"] as const) {
        // Even reading the property throws when storage is blocked.
        try { globalThis[name]?.clear(); } catch { /* blocked: nothing kept there */ }
    }
}
