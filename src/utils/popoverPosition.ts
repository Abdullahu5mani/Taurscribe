/** Place a menu inside the window, using whichever side of its control fits. */
export function popoverPosition(anchor: { top: number; bottom: number; right: number }, desiredHeight: number, viewport: { width: number; height: number }) {
    const gap = 8;
    const inset = Math.min(40, viewport.height / 4);
    const width = Math.max(0, Math.min(272, viewport.width - gap * 2));
    const below = Math.max(0, viewport.height - anchor.bottom - gap * 2);
    const above = Math.max(0, anchor.top - inset - gap);
    const opensBelow = below >= desiredHeight || below >= above;
    const height = Math.min(desiredHeight, Math.max(below, above));
    const top = Math.max(inset, Math.min(opensBelow ? anchor.bottom + gap : anchor.top - gap - height, viewport.height - gap - height));
    const left = Math.max(gap, Math.min(anchor.right - width, viewport.width - gap - width));
    return { top, left, width, height, maxHeight: Math.max(below, above), opensBelow };
}
