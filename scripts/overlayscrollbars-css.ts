import type { Plugin } from "vite";

/**
 * OverlayScrollbars rewrites its viewport's `data-overlayscrollbars-viewport`
 * attribute every time it measures, which is on every window resize. Its
 * stylesheet has one rule that pairs that attribute with a child combinator
 * and a featureless `*`:
 *
 *   [data-overlayscrollbars-viewport~=noContent]:not(#osFakeId) > *:not(#osFakeId)
 *
 * For a selector like that Chromium (WebView2) can't narrow down which
 * descendants might match, so each attribute change restyles everything inside
 * the scroll area. The app keeps the Mic feed and the Meetings and Files views
 * there: with a long meeting transcript open that is 70,000 elements restyled
 * several times per frame of a drag-resize (about 500 ms frames).
 *
 * The `noContent` state is never set by OverlayScrollbars 2.17 (its script
 * defines the name but doesn't use it), so the selector can't match anyway.
 * This drops it from the selector list and keeps the ::before / ::after ones,
 * which only restyle the viewport itself.
 */
const SUBTREE_SELECTOR = /,\s*\[data-overlayscrollbars-viewport~=noContent\]:not\(#osFakeId\)\s*>\s*\*:not\(#osFakeId\)(?=\s*\{)/g;

export function dropSubtreeRestyleSelector(css: string): { code: string; removed: number } {
  let removed = 0;
  const code = css.replace(SUBTREE_SELECTOR, () => {
    removed++;
    return "";
  });
  return { code, removed };
}

export const overlayScrollbarsLeanCss = (): Plugin => ({
  name: "overlayscrollbars-lean-css",
  enforce: "pre",
  transform(code, id) {
    if (!/overlayscrollbars[\\/]styles[\\/]overlayscrollbars\.css$/.test(id.split("?")[0])) return null;
    const result = dropSubtreeRestyleSelector(code);
    // A newer OverlayScrollbars may have reworded the rule: look again
    // (tests/frontend/app/overlayscrollbarsCss.test.ts fails too).
    if (result.removed === 0) this.warn("overlayscrollbars.css: the noContent child selector was not found");
    return { code: result.code, map: null };
  },
});
