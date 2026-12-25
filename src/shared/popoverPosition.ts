import { anchoredPosition } from "./menuPosition";

/** Place a menu inside the window, using whichever side of its control fits. */
export function popoverPosition(anchor: { top: number; bottom: number; right: number }, desiredHeight: number, viewport: { width: number; height: number }) {
    const gap = 8;
    const inset = Math.min(40, viewport.height / 4);
    const width = Math.max(0, Math.min(272, viewport.width - gap * 2));
    return anchoredPosition(
        { top: anchor.top, bottom: anchor.bottom, left: anchor.right, right: anchor.right },
        { width, height: desiredHeight },
        viewport,
        { gap, aboveLead: inset + gap, minTop: inset, topClamp: "both", measure: "larger", floor: 0, align: "end" },
    );
}
