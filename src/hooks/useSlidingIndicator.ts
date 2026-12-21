import { useLayoutEffect, useState, type RefObject } from "react";

export interface IndicatorBox {
    left: number;
    width: number;
    /** Its lower edge, for a bar under items that can wrap onto several rows. */
    bottom: number;
    /** False until the first measurement, so the bar doesn't slide in from 0. */
    ready: boolean;
}

/**
 * Tracks the position of the active item (matched by `activeSelector`) inside
 * `groupRef`, so a single indicator can slide between items instead of each
 * item drawing its own. Re-measures when the group or its items resize, and
 * when the group itself mounts later than the component (App shows a loading
 * screen first, so the Mic tab's highlight never appeared until another tab
 * was picked).
 */
export function useSlidingIndicator(
    groupRef: RefObject<HTMLElement | null>,
    activeSelector: string,
    activeKey: unknown,
): IndicatorBox {
    const [box, setBox] = useState<IndicatorBox>({ left: 0, width: 0, bottom: 0, ready: false });
    const [group, setGroup] = useState<HTMLElement | null>(null);

    // A ref changing doesn't re-render, so check after every render.
    // eslint-disable-next-line react-hooks/exhaustive-deps -- settles at once: it only sets a group that changed
    useLayoutEffect(() => {
        if (groupRef.current !== group) setGroup(groupRef.current);
    });

    useLayoutEffect(() => {
        if (!group) return;
        const measure = () => {
            const active = group.querySelector<HTMLElement>(activeSelector);
            if (!active) return;
            setBox((prev) => {
                const next = { left: active.offsetLeft, width: active.offsetWidth, bottom: active.offsetTop + active.offsetHeight, ready: true };
                return prev.left === next.left && prev.width === next.width && prev.bottom === next.bottom && prev.ready ? prev : next;
            });
        };
        measure();
        const ro = new ResizeObserver(measure);
        ro.observe(group);
        group.querySelectorAll<HTMLElement>(":scope > *").forEach((el) => ro.observe(el));
        return () => ro.disconnect();
    }, [group, activeSelector, activeKey]);

    return box;
}
