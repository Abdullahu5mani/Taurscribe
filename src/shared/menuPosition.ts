export interface MenuPlacement {
    top: number;
    left: number;
    maxHeight: number;
    opensBelow: boolean;
}

export interface AnchoredPlacement {
    top: number;
    left: number;
    width: number;
    height: number;
    maxHeight: number;
    opensBelow: boolean;
}

/**
 * Shared placement for a menu and a popover. The two callers pass different
 * insets and height rules; those are what keep today's coordinates.
 */
export function anchoredPosition(
    anchor: { top: number; bottom: number; left: number; right: number },
    box: { width: number; height: number },
    viewport: { width: number; height: number },
    options: {
        gap: number;
        /** Room above is `anchor.top` minus this. Menus use `gap * 2`; popovers use inset + gap. */
        aboveLead: number;
        minTop: number;
        /** Menus clamp one side; popovers clamp both, down to `minTop`. */
        topClamp: "side" | "both";
        /** Menus size to the side they open on, floored. Popovers size to the larger side. */
        measure: "chosen" | "larger";
        floor: number;
        align: "end" | "start";
    },
): AnchoredPlacement {
    const below = Math.max(0, viewport.height - anchor.bottom - options.gap * 2);
    const above = Math.max(0, anchor.top - options.aboveLead);
    const opensBelow = box.height <= below || below >= above;
    const chosen = opensBelow ? below : above;
    const larger = Math.max(below, above);
    const maxHeight = options.measure === "chosen" ? Math.max(options.floor, chosen) : larger;
    const height = Math.min(box.height, maxHeight);
    const preferred = opensBelow ? anchor.bottom + options.gap : anchor.top - options.gap - height;
    const upper = viewport.height - options.gap - height;
    const top = options.topClamp === "both"
        ? Math.max(options.minTop, Math.min(preferred, upper))
        : opensBelow ? Math.min(preferred, upper) : Math.max(options.minTop, preferred);
    const preferredLeft = options.align === "start" ? anchor.left : anchor.right - box.width;
    const left = Math.max(options.gap, Math.min(preferredLeft, viewport.width - options.gap - box.width));
    return { top, left, width: box.width, height, maxHeight, opensBelow };
}

/**
 * Where to put a menu next to the control that opened it, inside the window:
 * below the control when it fits (or when there is more room below), above it
 * otherwise; right-aligned to the control (or, with `align: "start"`, starting
 * at its left edge, as a right-click menu starts at the pointer), nudged to stay
 * `gap` from each window edge; and never taller than the side it opens on.
 */
export function menuPosition(
    anchor: { top: number; bottom: number; left: number; right: number },
    menu: { width: number; height: number },
    viewport: { width: number; height: number },
    gap = 8,
    align: "end" | "start" = "end",
): MenuPlacement {
    const width = Math.min(menu.width, viewport.width - gap * 2);
    const placed = anchoredPosition(anchor, { width, height: menu.height }, viewport, {
        gap, aboveLead: gap * 2, minTop: gap, topClamp: "side", measure: "chosen", floor: 80, align,
    });
    return { top: placed.top, left: placed.left, maxHeight: placed.maxHeight, opensBelow: placed.opensBelow };
}
