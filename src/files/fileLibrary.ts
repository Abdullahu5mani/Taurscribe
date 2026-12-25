import type { FileHistoryRecord } from "../shared/types/fileHistory";
import type { LibraryHit } from "../shared/LibrarySearch";
import type { FileItem } from "./fileTypes";
import { fileHitStub } from "./fileText";

export function fileLibraryRows({
    files, records, hits, fetched, deletedIds, query, titles,
}: {
    files: FileItem[];
    records: FileHistoryRecord[];
    hits: LibraryHit[] | null;
    fetched: Map<number, FileHistoryRecord>;
    deletedIds: Set<number>;
    query: string;
    titles: Record<string, string>;
}) {
    const savedJobIds = new Set(records.map(record => record.job_id).filter(Boolean));
    const sessionRows = files.filter(f => !(f.status === "done" && !f.historySaving && !f.historyError && savedJobIds.has(f.id)));
    const needle = query.trim().toLocaleLowerCase();
    const sessionMatches = needle
        ? sessionRows.filter(f => (titles[`job:${f.id}`] ?? f.name).toLocaleLowerCase().includes(needle) || f.path.toLocaleLowerCase().includes(needle) || f.transcript.toLocaleLowerCase().includes(needle))
        : sessionRows;
    const historyRows: FileHistoryRecord[] = hits
        ? hits.map(hit => records.find(r => r.id === hit.id) ?? fetched.get(hit.id) ?? fileHitStub(hit))
        : records;
    const visibleHistoryRows = historyRows.filter(record => !deletedIds.has(record.id));
    return { sessionMatches, historyRows, visibleHistoryRows, needle, savedJobIds };
}
