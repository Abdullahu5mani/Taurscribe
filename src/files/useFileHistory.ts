import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { FileHistoryRecord } from "../shared/types/fileHistory";

export const FILE_HISTORY_PAGE_SIZE = 25;

export function useFileHistory(refreshKey: number, enabled = true) {
    const [records, setRecords] = useState<FileHistoryRecord[]>([]);
    const [loading, setLoading] = useState(true);
    const [error, setError] = useState<string | null>(null);
    const [hasMore, setHasMore] = useState(false);
    const offset = useRef(0);
    const generation = useRef(0);
    const busy = useRef(false);
    const enabledRef = useRef(enabled);
    enabledRef.current = enabled;

    const fetchPage = useCallback(async (reset: boolean) => {
        if (!enabledRef.current || (!reset && busy.current)) return;
        const request = ++generation.current;
        const start = reset ? 0 : offset.current;
        busy.current = true;
        setLoading(true);
        setError(null);
        try {
            const page = await invoke<FileHistoryRecord[]>("list_transcript_history", {
                kind: "file", limit: FILE_HISTORY_PAGE_SIZE, offset: start,
            });
            if (request !== generation.current) return;
            offset.current = start + page.length;
            const fileRows = page.filter(row => row.kind === "file");
            setRecords(previous => {
                if (reset) return fileRows;
                // A new save can shift offset pages; never show duplicate rows.
                const ids = new Set(previous.map(row => row.id));
                return [...previous, ...fileRows.filter(row => !ids.has(row.id))];
            });
            setHasMore(page.length === FILE_HISTORY_PAGE_SIZE);
        } catch (cause) {
            if (request === generation.current) setError(String(cause));
        } finally {
            if (request === generation.current) {
                busy.current = false;
                setLoading(false);
            }
        }
    }, []);

    const refresh = useCallback(() => fetchPage(true), [fetchPage]);
    const loadMore = useCallback(() => fetchPage(false), [fetchPage]);
    useEffect(() => {
        if (enabled) void refresh();
        // Released while hidden, so it is unloaded again, not empty: reopening
        // shows the skeleton rather than flashing the empty library.
        else { setRecords([]); offset.current = 0; setHasMore(false); setLoading(true); }
        // eslint-disable-next-line react-hooks/exhaustive-deps -- a counter bumped on cleanup so late async results are ignored
        return () => { ++generation.current; busy.current = false; };
    }, [refresh, refreshKey, enabled]);

    return { records, loading, error, hasMore, refresh, loadMore };
}
