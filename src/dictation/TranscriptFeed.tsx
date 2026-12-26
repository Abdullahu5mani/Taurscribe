import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import "./Dictation.css";
import { captureFeedAnchor, restoreFeedAnchor } from "./feedScrollAnchor";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { EVENTS } from "../events";
import { DeviceChip } from "../settings/DeviceChip";
import { IconArchive, IconCheck, IconCopy, IconEdit, IconX } from "../shared/Icons";
import { Menu } from "../shared/Menu";

import type { TranscriptRecord } from "../shared/types/transcript";
import { TranscriptReview } from "./TranscriptReview";
import { log } from "../shared/log";
import { copyText } from "../shared/clipboard";
import { Presence } from "../shared/Presence";
import { useSyncArrivals } from "../settings/useSyncArrivals";
import { originOf as deviceOrigin, useSyncDevices } from "../settings/syncDevices";
import { deviceColorVar } from "../settings/deviceColors";
import { EXIT_MS, prefersReducedMotion } from "../shared/usePresence";

const FEED_PAGE_SIZE = 50;

const TRANSCRIPT_PREVIEW_CHARS = 1_200;

interface TranscriptFeedProps {
    refreshKey: number;
    onRemember?: (entry: { soundsLike: string; correct: string }) => Promise<{ vocabulary: string | null } | void>;
}

/** "6:20 PM": rows sit under a day heading, so the time is enough. */
const formatTime = (iso: string) => {
    const d = new Date(iso);
    return Number.isNaN(d.getTime()) ? "" : d.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
};

/** For screen readers, which hear a row without its day heading. */
const formatTimestamp = (iso: string) => {
    const d = new Date(iso);
    return Number.isNaN(d.getTime()) ? iso : d.toLocaleString([], { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" });
};

export function dictationDay(iso: string, now = new Date()) {
    const date = new Date(iso);
    if (Number.isNaN(date.getTime())) return "Earlier";
    if (date.toDateString() === now.toDateString()) return "Today";
    const yesterday = new Date(now); yesterday.setDate(yesterday.getDate() - 1);
    if (date.toDateString() === yesterday.toDateString()) return "Yesterday";
    return date.toLocaleDateString([], { month: "short", day: "numeric", year: date.getFullYear() === now.getFullYear() ? undefined : "numeric" });
}

const transcriptPreview = (text: string) => {
    if (text.length <= TRANSCRIPT_PREVIEW_CHARS) return text;
    return `${text.slice(0, TRANSCRIPT_PREVIEW_CHARS).trimEnd()}…`;
};

const engineName = (engine: string) => engine === "cohere2" ? "Cohere" : engine === "qwen3" ? "Qwen3" : engine === "granite" ? "Granite"
    : engine === "parakeet" ? "Parakeet" : engine === "whisper" ? "Whisper" : engine;

/** The engine most rows used. A row names its engine only when it differs from this one. */
export function usualEngine(rows: { engine?: string | null }[]): string | null {
    const counts = new Map<string, number>();
    let best: string | null = null;
    for (const row of rows) {
        if (!row.engine) continue;
        const n = (counts.get(row.engine) ?? 0) + 1;
        counts.set(row.engine, n);
        if (best === null || n > (counts.get(best) ?? 0)) best = row.engine;
    }
    return best;
}

/** Use readable prose, reserving monospace for command and code snippets. */
function TranscriptText({ text }: { text: string }) {
    const preview = useMemo(() => transcriptPreview(text), [text]);
    const code = /^(?:git |npm |bun |pnpm |yarn |cargo |python3? |cd |sudo |curl |```)/.test(text.trim());
    return <p className={`feed-text${code ? " feed-text--code" : ""}`}>{preview}</p>;
}

/** How long a first click on Delete waits for the second one. */
const DELETE_CONFIRM_MS = 4000;

function TranscriptFeedComponent({
    refreshKey,
    onRemember,
}: TranscriptFeedProps) {
    const [reviewId, setReviewId] = useState<number | null>(null);
    const [items, setItems] = useState<TranscriptRecord[]>([]);
    const [loadError, setLoadError] = useState("");
    // Until the first answer for the current view, a skeleton stands in: no empty state flashes.
    const [loaded, setLoaded] = useState(false);
    const feedRef = useRef<HTMLDivElement>(null);
    const scrollAnchorRef = useRef<ReturnType<typeof captureFeedAnchor>>(null);
    useLayoutEffect(() => {
        restoreFeedAnchor(feedRef.current, scrollAnchorRef.current);
        scrollAnchorRef.current = null;
    }, [items]);
    const [copiedId, setCopiedId] = useState<number | null>(null);
    // The dictation whose right-click menu is open, and where.
    const [menu, setMenu] = useState<{ id: number; x: number; y: number } | null>(null);
    // The last row action the backend refused.
    const [actionError, setActionError] = useState<string | null>(null);
    const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
    const historyGenerationRef = useRef(0);
    const copyGenerationRef = useRef(0);
    const mountedRef = useRef(true);
    const deletedIdsRef = useRef(new Set<number>());
    // The row whose delete was clicked once: the next click deletes it.
    const [confirmDeleteId, setConfirmDeleteId] = useState<number | null>(null);
    useEffect(() => {
        if (confirmDeleteId === null) return;
        const timer = setTimeout(() => setConfirmDeleteId(null), DELETE_CONFIRM_MS);
        return () => clearTimeout(timer);
    }, [confirmDeleteId]);
    // How many dictations to show; "Load older" raises it, and reloads keep it.
    const limitRef = useRef(FEED_PAGE_SIZE);
    const [hasMore, setHasMore] = useState(false);
    const [loadingMore, setLoadingMore] = useState(false);
    // The Archived view lists only archived dictations; the feed leaves them out.
    const [showArchived, setShowArchived] = useState(false);
    const showArchivedRef = useRef(showArchived);
    showArchivedRef.current = showArchived;

    const loadHistory = useCallback(async () => {
        const request = ++historyGenerationRef.current;
        try {
            // Only mic recordings here; file transcriptions have their own panel.
            // Filtered in the query so newer file rows can't push dictations off the page.
            const limit = limitRef.current;
            const response = await invoke<TranscriptRecord[]>("list_transcript_history", {
                limit,
                offset: 0,
                kind: "dictation",
                archived: showArchivedRef.current,
            });
            if (!mountedRef.current || request !== historyGenerationRef.current) return;
            // A read can capture a row just before its successful deletion.
            const rows = response.filter(row => row.kind === "dictation" && !deletedIdsRef.current.has(row.id));
            scrollAnchorRef.current = captureFeedAnchor(feedRef.current);
            setLoadError("");
            setItems(rows);
            setLoaded(true);
            setHasMore(response.length >= limit);
        } catch (e) {
            log.error("[TranscriptFeed] Failed to load history:", e);
            if (mountedRef.current && request === historyGenerationRef.current) { setLoadError(String(e)); setLoaded(true); }
        }
    }, []);

    const loadOlder = async () => {
        limitRef.current += FEED_PAGE_SIZE;
        setLoadingMore(true);
        await loadHistory();
        if (mountedRef.current) setLoadingMore(false);
    };


    // Load on mount.
    useEffect(() => {
        mountedRef.current = true;
        void loadHistory();
        return () => {
            mountedRef.current = false;
            // eslint-disable-next-line react-hooks/exhaustive-deps -- a counter bumped on cleanup so late async results are ignored
            ++historyGenerationRef.current;
            // eslint-disable-next-line react-hooks/exhaustive-deps -- a counter bumped on cleanup so late async results are ignored
            ++copyGenerationRef.current;
            if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
        };
    }, [loadHistory]);

    // Dictations added, changed or removed by the sync folder.
    useEffect(() => {
        const off = listen<{ changed_dictations?: boolean }>(EVENTS.meetingsSynced, (e) => {
            if (e.payload.changed_dictations) void loadHistory();
        });
        return () => { off.then(f => f()); };
    }, [loadHistory]);

    // Switching between the feed and the Archived view starts from the top.
    const firstView = useRef(true);
    useEffect(() => {
        if (firstView.current) { firstView.current = false; return; }
        limitRef.current = FEED_PAGE_SIZE;
        seenIds.current = null;
        setLoaded(false);
        setItems([]);
        void loadHistory();
    }, [showArchived, loadHistory]);

    // Reload whenever the parent signals a new save.
    useEffect(() => {
        if (refreshKey > 0) void loadHistory();
        // eslint-disable-next-line react-hooks/exhaustive-deps -- reloads only when the parent signals a save
    }, [refreshKey]);

    const onCopy = async (e: React.MouseEvent, id: number, text: string) => {
        e.stopPropagation();
        const request = ++copyGenerationRef.current;
        if (copyTimerRef.current) clearTimeout(copyTimerRef.current);
        setCopiedId(null);
        setActionError(null);
        try {
            await copyText(text);
            if (!mountedRef.current || request !== copyGenerationRef.current) return;
            setCopiedId(id);
            copyTimerRef.current = setTimeout(() => { setCopiedId(null); copyTimerRef.current = null; }, 1500);
        } catch (error) {
            if (mountedRef.current && request === copyGenerationRef.current) setActionError(`Could not copy transcript: ${String(error)}`);
        }
    };

    // New dictations fade in (not the first load: the list is just there).
    // Only opacity and a 4px nudge, so scroll anchoring keeps its place.
    const seenIds = useRef<Set<number> | null>(null);
    useEffect(() => {
        if (!items.length && !seenIds.current) return;
        seenIds.current = new Set(items.map(item => item.id));
    }, [items]);
    const [removing, setRemoving] = useState<Set<number>>(() => new Set());
    // Dictations a sync just brought in slide in with their computer's color.
    const arrivals = useSyncArrivals(items, item => item.id, item => item.origin_device, "dictations");
    const syncDeviceState = useSyncDevices();

    /** Fades a row out while the rows below close up into its place. */
    const removeRow = (id: number) => {
        setRemoving(prev => new Set(prev).add(id));
        const drop = () => {
            if (!mountedRef.current) return;
            setItems(prev => prev.filter(item => item.id !== id));
            setRemoving(prev => { const next = new Set(prev); next.delete(id); return next; });
        };
        if (prefersReducedMotion()) { drop(); return; }
        collapseRow(id);
        setTimeout(drop, EXIT_MS);
    };

    /** Eases the leaving row's height to nothing over the exit, so the rows below
     *  slide up instead of jumping when it is removed. Its day heading goes with it
     *  only when no other row of that day is left (otherwise the next row takes it). */
    const collapseRow = (id: number) => {
        const row = feedRef.current?.querySelector<HTMLElement>(`#transcript-card-${id}`);
        if (!row || typeof row.animate !== "function") return;
        const index = items.findIndex(item => item.id === id);
        const day = index >= 0 ? dictationDay(items[index].created_at) : null;
        const next = items[index + 1];
        const dayGoes = !next || dictationDay(next.created_at) !== day;
        const heading = row.parentElement?.querySelector<HTMLElement>(":scope > .feed-day-heading");
        for (const el of dayGoes && heading ? [row, heading] : [row]) {
            const cs = getComputedStyle(el);
            const box = { boxSizing: "border-box", overflow: "hidden" };
            el.animate([
                { ...box, height: `${el.offsetHeight}px`, paddingTop: cs.paddingTop, paddingBottom: cs.paddingBottom,
                    marginTop: cs.marginTop, marginBottom: cs.marginBottom, borderBottomWidth: cs.borderBottomWidth, opacity: 1 },
                { ...box, height: "0px", paddingTop: "0px", paddingBottom: "0px",
                    marginTop: "0px", marginBottom: "0px", borderBottomWidth: "0px", opacity: 0 },
            ], { duration: EXIT_MS, easing: "cubic-bezier(0.4, 0, 1, 1)", fill: "forwards" });
        }
    };

    /** Archives a dictation (or brings it back): it moves between the feed and the Archived view. */
    const onArchive = async (e: React.MouseEvent, id: number, archived: boolean) => {
        e.stopPropagation();
        setActionError(null);
        try {
            await invoke("set_transcript_archived", { id, archived });
            if (mountedRef.current) removeRow(id);
        } catch (err) {
            log.warn("[TranscriptFeed] Failed to archive row:", err);
            if (mountedRef.current) setActionError(`Could not ${archived ? "archive" : "unarchive"} transcript: ${String(err)}. Try again.`);
        }
    };

    /** Deleting can't be undone, so it takes a second click. True once it deletes. */
    const onDelete = async (e: React.MouseEvent, id: number) => {
        e.stopPropagation();
        if (confirmDeleteId !== id) {
            setConfirmDeleteId(id);
            return;
        }
        setConfirmDeleteId(null);
        setMenu(null);
        setActionError(null);
        try {
            await invoke("delete_transcript_history", { id });
            if (!mountedRef.current) return;
            deletedIdsRef.current.add(id);
            removeRow(id);
        } catch (err) {
            log.warn("[TranscriptFeed] Failed to delete row:", err);
            if (mountedRef.current) setActionError(`Could not delete transcript: ${String(err)}. Try again.`);
        }
    };

    const usual = useMemo(() => usualEngine(items), [items]);

    return (
        <div
            ref={feedRef}
            className="transcript-feed"
            id="transcript-feed"
            data-testid="transcript-feed"
            role="region"
            aria-label="Transcript feed"
            aria-live="polite"
        >
            <Presence show={reviewId !== null}>{reviewId !== null && <TranscriptReview key={reviewId} id={reviewId} onClose={() => setReviewId(null)} onRemember={onRemember} onChanged={() => void loadHistory()} />}</Presence>
            {actionError && <p id="feed-copy-error" data-testid="feed-copy-error" className="file-card-error" role="alert">{actionError}</p>}
            {(!loaded || items.length > 0 || showArchived) && (
                <div className="feed-section-head">
                    <h2 className="feed-section-title">{showArchived ? "Archived dictations" : "Recent dictations"}</h2>
                    <button type="button" className="feed-view-toggle" id="feed-archive-view" data-testid="feed-archive-view"
                        onClick={() => setShowArchived(v => !v)}>{showArchived ? "Back to dictations" : "Archived"}</button>
                </div>
            )}
            {!loaded && (
                <div className="feed-skeleton" id="feed-skeleton" data-testid="feed-skeleton" aria-busy="true" aria-label="Loading dictations">
                    {[0, 1, 2].map(i => <div key={i} className="feed-skeleton-row" aria-hidden="true"><span /><span /></div>)}
                </div>
            )}
            {loaded && items.length === 0 && (loadError
                ? <div className="feed-empty" id="feed-load-error" data-testid="feed-load-error" role="alert"><p className="feed-empty-title">Couldn't load your dictations</p><p className="feed-empty-hint">{loadError}</p><button type="button" className="feed-view-toggle" id="feed-load-retry" data-testid="feed-load-retry" onClick={() => void loadHistory()}>Try again</button></div>
                : showArchived
                ? <div className="feed-empty" id="feed-empty-state" data-testid="feed-empty-state"><p className="feed-empty-title">Nothing archived</p><p className="feed-empty-hint">Archived dictations leave the feed but are not deleted.</p></div>
                : <div className="feed-empty" id="feed-first-use-state" data-testid="feed-empty-state"><p className="feed-empty-title">No dictations yet</p><button type="button" className="feed-view-toggle" id="feed-archive-view-empty" data-testid="feed-archive-view-empty" onClick={() => setShowArchived(true)}>View archived</button></div>)}

            {items.map((item, index) => {
                const isLatest = index === 0;
                const showEngine = !!item.engine && item.engine !== usual;
                const day = dictationDay(item.created_at);
                const startsDay = index === 0 || day !== dictationDay(items[index - 1].created_at);
                return (
                    <div
                        key={item.id}
                        className={`feed-item-wrapper${removing.has(item.id) ? " is-removing" : ""}`}
                    >
                        {startsDay && <h3 className="feed-day-heading">{day}</h3>}
                        <div
                            className={`feed-item${isLatest ? " feed-item--latest" : ""}${seenIds.current && !seenIds.current.has(item.id) ? " feed-item--entering" : ""}${arrivals.has(item.id) ? " synced-new" : ""}`}
                            style={arrivals.has(item.id) ? { "--dot": deviceColorVar(deviceOrigin(item.origin_device, syncDeviceState)?.color ?? "blue") } as React.CSSProperties : undefined}
                            id={`transcript-card-${item.id}`}
                            data-testid={`transcript-card-${item.id}`}
                            role="article"
                            aria-label={`Transcript recorded at ${formatTimestamp(item.created_at)}`}
                            onContextMenu={e => { e.preventDefault(); setMenu({ id: item.id, x: e.clientX, y: e.clientY }); }}
                            onClick={e => {
                                // The whole row opens the review; its buttons and a text selection don't.
                                if ((e.target as HTMLElement).closest("button, a, input, textarea, select")) return;
                                if (window.getSelection?.()?.toString()) return;
                                setReviewId(item.id);
                            }}
                        >
                            {/* The margin: when, on which computer, and the engine only when it isn't the usual one. */}
                            <div className="feed-margin">
                                <time className="feed-timestamp" dateTime={item.created_at}>{formatTime(item.created_at)}</time>
                                {showEngine && <span className="feed-meta" title="Recognition engine">{engineName(item.engine)}</span>}
                                {item.profile_name && <span className="feed-meta" title={`App profile: ${item.profile_name}`}>{item.profile_name}</span>}
                                <DeviceChip origin={item.origin_device} className="feed-meta" plain />
                            </div>
                            {item.transcript.trim() ? <TranscriptText text={item.transcript} /> : (
                                <p className="feed-failed" data-testid={`transcript-failed-${item.id}`}>
                                    Transcription failed. <button id={`feed-failed-link-${item.id}`} data-testid={`feed-failed-link-${item.id}`} type="button" className="feed-failed-link" onClick={() => setReviewId(item.id)}>Open to re-transcribe</button>
                                </p>
                            )}
                            <div className="feed-row-side">
                                <div className="feed-row-actions">
                                    <button
                                        type="button"
                                        id={`transcript-review-${item.id}`}
                                        data-testid={`transcript-review-${item.id}`}
                                        className="feed-icon-btn"
                                        onClick={() => setReviewId(item.id)}
                                        title="Review and edit"
                                        aria-label="Review and edit transcript"
                                    >
                                        <IconEdit size={13} />
                                    </button>
                                    {/* A failed dictation has no text: copying it would empty the clipboard. */}
                                    {item.transcript.trim() && <button
                                        type="button"
                                        id={`transcript-copy-${item.id}`}
                                        data-testid={`transcript-copy-${item.id}`}
                                        className={`feed-icon-btn feed-copy-btn${copiedId === item.id ? " feed-copy-btn--done" : ""}`}
                                        onClick={(e) => onCopy(e, item.id, item.transcript)}
                                        title={copiedId === item.id ? "Copied!" : "Copy to clipboard"}
                                        aria-label={copiedId === item.id ? "Copied transcript" : "Copy transcript to clipboard"}
                                    >
                                        {copiedId === item.id ? <IconCheck size={13} /> : <IconCopy size={13} />}
                                    </button>}
                                    <button
                                        type="button"
                                        id={`transcript-archive-${item.id}`}
                                        data-testid={`transcript-archive-${item.id}`}
                                        className="feed-icon-btn"
                                        onClick={(e) => onArchive(e, item.id, !showArchived)}
                                        title={showArchived ? "Unarchive: back to the feed" : "Archive: hide from the feed, nothing is deleted"}
                                        aria-label={`${showArchived ? "Unarchive" : "Archive"} transcript from ${formatTimestamp(item.created_at)}`}
                                    >
                                        <IconArchive size={13} />
                                    </button>
                                    <button
                                        type="button"
                                        id={`transcript-delete-${item.id}`}
                                        data-testid={`transcript-delete-${item.id}`}
                                        className={`feed-icon-btn feed-delete-btn${confirmDeleteId === item.id ? " feed-delete-btn--confirm" : ""}`}
                                        onClick={(e) => onDelete(e, item.id)}
                                        title={confirmDeleteId === item.id ? "Click again to delete" : "Delete this record"}
                                        aria-label={confirmDeleteId === item.id
                                            ? `Click again to delete transcript from ${formatTimestamp(item.created_at)}`
                                            : `Delete transcript from ${formatTimestamp(item.created_at)}`}
                                    >
                                        {confirmDeleteId === item.id && !menu ? "Delete?" : <IconX size={12} />}
                                    </button>
                                </div>
                            </div>
                        </div>
                    </div>
                );
            })}
            {hasMore && items.length > 0 && (
                <button type="button" className="feed-load-older" id="feed-load-older" data-testid="feed-load-older"
                    disabled={loadingMore} onClick={() => void loadOlder()}>
                    {loadingMore ? "Loading…" : showArchived ? "Load older archived dictations" : "Load older dictations"}
                </button>
            )}
            {(() => {
                const item = menu ? items.find(row => row.id === menu.id) : undefined;
                const original = item?.original_transcript?.trim();
                return (
                    <Menu anchorPoint={menu} open={!!item} onClose={() => { setMenu(null); setConfirmDeleteId(null); }} label="Dictation actions">
                        {item && <>
                            {item.transcript.trim() && <button id="transcript-feed-button-1" data-testid="transcript-feed-button-1" type="button" role="menuitem" onClick={e => { setMenu(null); void onCopy(e, item.id, item.transcript); }}>Copy</button>}
                            {original && original !== item.transcript.trim() && (
                                <button id="transcript-feed-button-2" data-testid="transcript-feed-button-2" type="button" role="menuitem" onClick={e => { setMenu(null); void onCopy(e, item.id, original); }}>Copy original (before cleanup)</button>
                            )}
                            <button id="transcript-feed-button-3" data-testid="transcript-feed-button-3" type="button" role="menuitem" onClick={() => { setMenu(null); setReviewId(item.id); }}>Review and edit…</button>
                            <div id="transcript-feed-div-4" data-testid="transcript-feed-div-4" className="app-menu-separator" role="separator" />
                            <button id="transcript-feed-archive" data-testid="transcript-feed-archive" type="button" role="menuitem" onClick={e => { setMenu(null); void onArchive(e, item.id, !showArchived); }}>{showArchived ? "Unarchive" : "Archive"}</button>
                            <button id="transcript-feed-button-5" data-testid="transcript-feed-button-5" type="button" role="menuitem" className="app-menu-danger" onClick={e => void onDelete(e, item.id)}>{confirmDeleteId === item.id ? "Click again to delete" : "Delete"}</button>
                        </>}
                    </Menu>
                );
            })()}
        </div>
    );
}

export const TranscriptFeed = memo(TranscriptFeedComponent);
