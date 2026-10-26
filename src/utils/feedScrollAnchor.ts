/** Keep the passage being read in place when dictations are prepended.
 * At the top, let the newest transcript appear normally. */
export function captureFeedAnchor(root: HTMLElement | null) {
    if (!root) return null;
    let viewport = root.parentElement;
    while (viewport && viewport.scrollTop < 8) viewport = viewport.parentElement;
    if (!viewport) return null;
    const edge = viewport.getBoundingClientRect().top;
    const article = Array.from(root.querySelectorAll<HTMLElement>('[data-testid^="transcript-card-"]'))
        .find(element => element.getBoundingClientRect().bottom > edge + 4);
    return article ? { viewport, id: article.id, top: article.getBoundingClientRect().top } : null;
}

export function restoreFeedAnchor(root: HTMLElement | null, anchor: ReturnType<typeof captureFeedAnchor>) {
    if (!root || !anchor) return;
    const article = Array.from(root.querySelectorAll<HTMLElement>('[data-testid^="transcript-card-"]'))
        .find(element => element.id === anchor.id);
    if (article) anchor.viewport.scrollTop += article.getBoundingClientRect().top - anchor.top;
}
