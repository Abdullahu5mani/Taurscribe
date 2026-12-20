import { useEffect, useRef } from "react";
import { useSyncArrival, useSyncDevices } from "../utils/syncDevices";

export type ArrivalKind = "new" | "updated";

/**
 * Which rows a sync pass just brought in ("new": from another computer, not in
 * the list before) or changed ("updated"), for as long as the pass is fresh.
 * A row keeps its mark for the whole window, so its animation isn't cut short
 * when the list renders again.
 */
export function useSyncArrivals<T>(items: T[], idOf: (item: T) => number, originOf: (item: T) => string | null | undefined, kind: "meetings" | "dictations"): Map<number, ArrivalKind> {
    const arrival = useSyncArrival();
    const { myId } = useSyncDevices();
    const seen = useRef<Set<number> | null>(null);
    const marks = useRef(new Map<number, ArrivalKind>());
    const markedFor = useRef<number | null>(null);
    // A list that has only ever been empty has seen nothing; a pass that came in
    // after it mounted still marks what it brought (a freshly set-up computer).
    const mountedAt = useRef(Date.now());

    if (!arrival) {
        marks.current.clear();
        markedFor.current = null;
    } else if (seen.current || arrival.at >= mountedAt.current) {
        const known = seen.current ?? new Set<number>();
        if (markedFor.current !== arrival.at) { marks.current.clear(); markedFor.current = arrival.at; }
        for (const item of items) {
            const id = idOf(item);
            if (marks.current.has(id)) continue;
            const origin = originOf(item);
            const fromElsewhere = !!origin && origin !== myId;
            if (!known.has(id)) {
                if (fromElsewhere && (kind === "dictations" ? arrival.dictations : arrival.meetingIds.has(id))) marks.current.set(id, "new");
            } else if (kind === "meetings" && arrival.meetingIds.has(id)) {
                marks.current.set(id, "updated");
            }
        }
    }

    useEffect(() => {
        if (!items.length && !seen.current) return;
        seen.current = new Set(items.map(idOf));
    });
    return marks.current;
}
