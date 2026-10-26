export interface MenuPlacement {
    top: number;
    left: number;
    maxHeight: number;
    opensBelow: boolean;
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
    const below = Math.max(0, viewport.height - anchor.bottom - gap * 2);
    const above = Math.max(0, anchor.top - gap * 2);
    const opensBelow = menu.height <= below || below >= above;
    const maxHeight = Math.max(80, opensBelow ? below : above);
    const height = Math.min(menu.height, maxHeight);
    const top = opensBelow
        ? Math.min(anchor.bottom + gap, viewport.height - gap - height)
        : Math.max(gap, anchor.top - gap - height);
    const width = Math.min(menu.width, viewport.width - gap * 2);
    const preferred = align === "start" ? anchor.left : anchor.right - width;
    const left = Math.max(gap, Math.min(preferred, viewport.width - gap - width));
    return { top, left, maxHeight, opensBelow };
}
