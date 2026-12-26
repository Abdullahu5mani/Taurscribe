import { useEffect, useRef, useState } from "react";
import { IconChevronRight, IconFilter, IconSearch, IconVideo, IconX } from "../shared/Icons";
import type { MeetingInfo } from "./MeetingHeaderPill";
import type { MeetingSummaryRecord } from "../shared/types/meetings";
import { DeviceChip } from "../settings/DeviceChip";
import { ImportBatchList } from "./ImportBatchList";
import { BulkNameSuggestions } from "./BulkNameSuggestions";
import { MyTasks } from "./MyTasks";
import { shownName, useMyName } from "./myName";
import { Presence } from "../shared/Presence";
import { MeetingHistoryControls } from "./MeetingHistoryControls";
import { displayMeetingTitle, looksLikeFileName } from "./meetingNames";
import { clearImportBatch, dismissImportBatch, importBatchCounts, importFailureReasons, requestImportStop, retryFailedImports, useImportBatch } from "./importBatch";
import { useMeetingTitleSuggestion } from "./useMeetingTitleSuggestion";
import { EXIT_MS, usePresence } from "../shared/usePresence";
import { useSyncArrivals } from "../settings/useSyncArrivals";
import { originOf as deviceOrigin, useSyncDevices } from "../settings/syncDevices";
import { deviceColorVar } from "../settings/deviceColors";
import { dayBucket, getPlatformMeta } from "./MeetingsPanelParts";

export interface ImportPreviewParagraphs {
  title: string;
  model_id?: string;
  paragraphs: { start_ms: number; end_ms: number; text: string }[];
  completed_ms: number;
  total_ms: number;
}

export interface LibraryProcessing {
  queued: { job_id: string; title: string }[];
  job: { title: string; stage?: string; job_id?: string } | null;
  /** Jobs whose live transcript can be read while they wait or process. */
  liveDraftJobs: string[];
  elapsed: number;
  preview: ImportPreviewParagraphs | null;
  stopping: boolean;
  stopped: boolean;
  /** The library entry holding the stopped meeting's recording, when one was kept. */
  keptRecordingId: number | null;
  /** Meetings that failed, oldest first; each stays until it is dismissed. */
  failures: ProcessingFailure[];
}

export interface ProcessingFailure {
  id: number;
  title: string;
  message: string;
  /** From an import, whose own card lists what failed. */
  imported: boolean;
}

interface MeetingLibraryProps {
  meetings: MeetingSummaryRecord[];
  loading: boolean;
  /** The list has been read at least once; until then a skeleton stands in for it. */
  loaded?: boolean;
  /** Why the list couldn't be read, or "". */
  loadError?: string;
  onRetry?: () => void;
  selectedId: number | null;
  searchQuery: string;
  onSearch: (query: string) => void;
  platform: string;
  onPlatform: (platform: string) => void;
  platforms: string[];
  showArchived: boolean;
  onArchiveView: (archived: boolean) => void;
  onOpen: (id: number) => void;
  onOpenAt: (id: number, ms: number) => void;
  onOpenMenu: (id: number, at: { x: number; y: number }) => void;
  onLoadMore: () => void;
  canLoadMore: boolean;
  /** Every meeting kept, archived ones included. */
  historyCount: number;
  /** How many the list is showing: "6 meetings", "1 match". */
  countLabel: string;
  recording: boolean;
  recordingClock: string;
  activeMeeting: MeetingInfo | null;
  liveSelected: boolean;
  onOpenLive: () => void;
  processing: LibraryProcessing;
  onOpenImported: (id: number) => void;
  onReadPreview: () => void;
  onReadLiveDraft: (jobId: string) => void;
  onStopProcessing: () => void;
  onDismissStopped: () => void;
  /** Without an id, every import failure. */
  onDismissError: (id?: number) => void;
  tasksOpen: boolean;
  onOpenTask: (id: number, ms?: number) => void;
  onCloseTasks: () => void;
  /** A task was ticked in My tasks: the meeting it belongs to changed. */
  onTaskChanged?: (meetingId: number) => void;
  /** An export or copy that failed while no meeting page is there to show it. */
  actionError?: string;
  onDismissActionError?: () => void;
  useGpu?: boolean;
  speechModelMissing: boolean;
  onRenamed: (meetingId: number) => void;
}

/** "31 min", "1 h 4 min", "40 s": short enough for a list row. */
const shortDuration = (ms: number) => {
  const minutes = Math.round(ms / 60000);
  if (ms < 60000) return `${Math.max(1, Math.round(ms / 1000))} s`;
  return minutes < 60 ? `${minutes} min` : `${Math.floor(minutes / 60)} h${minutes % 60 ? ` ${minutes % 60} min` : ""}`;
};

const highlightMatch = (text: string, query: string) => {
  const q = query.trim();
  const at = q ? text.toLowerCase().indexOf(q.toLowerCase()) : -1;
  return at < 0 ? text : <>{text.slice(0, at)}<mark>{text.slice(at, at + q.length)}</mark>{text.slice(at + q.length)}</>;
};

const liveTitleOf = (active: MeetingInfo | null) =>
  active?.title.trim() || (active ? `${active.platform} Call` : "Call recording");

/** Search, filters, archive, cards, processing and import cards, and the live row. */
export function MeetingLibrary({
  meetings, loading, loaded = true, loadError, onRetry, selectedId, searchQuery, onSearch, platform, onPlatform, platforms, showArchived, onArchiveView,
  onOpen, onOpenAt, onOpenMenu, onLoadMore, canLoadMore, historyCount, countLabel,
  recording, recordingClock, activeMeeting, liveSelected, onOpenLive,
  processing, onOpenImported, onReadPreview, onReadLiveDraft, onStopProcessing, onDismissStopped, onDismissError,
  tasksOpen, onOpenTask, onCloseTasks, useGpu, speechModelMissing, onRenamed, onTaskChanged, actionError, onDismissActionError,
}: MeetingLibraryProps) {
  const arrivals = useSyncArrivals(meetings, m => m.id, m => m.origin_device, "meetings");
  const syncDeviceState = useSyncDevices();
  const myName = useMyName();
  const [filtersOpen, setFiltersOpen] = useState(false);
  const filtersPresence = usePresence(filtersOpen, EXIT_MS);
  const filterBar = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!filtersOpen || typeof document === "undefined" || typeof document.addEventListener !== "function") return;
    const onPointerDown = (e: PointerEvent) => { if (!filterBar.current?.contains(e.target as Node | null)) setFiltersOpen(false); };
    document.addEventListener("pointerdown", onPointerDown, true);
    return () => document.removeEventListener("pointerdown", onPointerDown, true);
  }, [filtersOpen]);
  const [groupByPlatform, setGroupByPlatform] = useState(false);
  const [collapsedPlatforms, setCollapsedPlatforms] = useState<Record<string, boolean>>({});
  const [bulkNaming, setBulkNaming] = useState<{ id: number; title: string }[] | null>(null);
  const [fileNamesHidden, setFileNamesHidden] = useState(false);
  const names = useMeetingTitleSuggestion(null, useGpu);
  const importBatch = useImportBatch();
  const batchItems = importBatch && (importBatch.items.length > 1 || (!importBatch.running && importBatch.items.some(item => item.status === "failed"))) ? importBatch.items : null;
  const failures = processing.failures.filter(failure => !(batchItems && failure.imported));
  const importPercent = processing.preview && processing.preview.total_ms > 0 ? Math.min(100, Math.round(processing.preview.completed_ms / processing.preview.total_ms * 100)) : null;
  const fileNamedMeetings = meetings.filter(m => looksLikeFileName(m.title));
  const grouped: Record<string, MeetingSummaryRecord[]> = {};
  if (groupByPlatform) {
    for (const meeting of meetings) {
      const plat = meeting.platform || "Direct Audio";
      (grouped[plat] ??= []).push(meeting);
    }
  }

  const card = (m: MeetingSummaryRecord) => {
    const meta = getPlatformMeta(m.platform);
    const d = new Date(m.created_at);
    const today = new Date();
    const sameDay = d.toDateString() === today.toDateString();
    const when = sameDay || Date.now() - d.getTime() < 2 * 86_400_000
      ? d.toLocaleTimeString(undefined, { hour: "numeric", minute: "2-digit" })
      : d.toLocaleDateString(undefined, { weekday: "short", month: "short", day: "numeric" });
    return (
      <div id={`meetings-card-${m.id}`} data-testid={`meetings-card-${m.id}`}
        key={m.id}
        className={`meeting-list-card meeting-list-row ${selectedId === m.id ? "selected" : ""}${arrivals.has(m.id) ? ` synced-${arrivals.get(m.id)}` : ""}`}
        style={arrivals.has(m.id) ? { "--dot": deviceColorVar(deviceOrigin(m.origin_device, syncDeviceState)?.color ?? "blue") } as React.CSSProperties : undefined}
        role="button" tabIndex={0} aria-label={`Open meeting ${m.title}`}
        onKeyDown={e => {
          if (e.key === "Enter" || e.key === " ") { e.preventDefault(); onOpen(m.id); }
          if (e.key === "ContextMenu" || (e.shiftKey && e.key === "F10")) {
            e.preventDefault();
            const box = e.currentTarget.getBoundingClientRect();
            onOpenMenu(m.id, { x: box.left + 24, y: box.bottom - 6 });
          }
        }}
        onClick={() => onOpen(m.id)}
        onContextMenu={e => {
          e.preventDefault();
          onOpenMenu(m.id, { x: e.clientX, y: e.clientY });
        }}
      >
        <h3 className="meeting-card-title" title={displayMeetingTitle(m.title) !== m.title ? m.title : undefined}>{displayMeetingTitle(m.title)}</h3>
        <div className="meeting-row-meta">
          <span className="meeting-row-platform">{meta.label}</span>
          <span>{when}</span>
          <span>{shortDuration(m.duration_ms)}</span>
          <span>{m.speaker_count} {m.speaker_count === 1 ? "person" : "people"}</span>
          {m.audio_missing && <span className="meeting-card-audio-missing" title="The recording file is gone; the transcript is still here">No audio</span>}
        </div>
        <DeviceChip origin={m.origin_device} className="meeting-row-device" />
        {m.match_text && m.match_ms != null && (
          <button type="button" className="meeting-card-match" id={`meetings-card-match-${m.id}`} data-testid={`meetings-card-match-${m.id}`}
            onClick={e => { e.stopPropagation(); onOpenAt(m.id, m.match_ms!); }} onKeyDown={e => e.stopPropagation()}
            title={m.has_audio ? "Open and play from here" : "Open the transcript here"}>
            <span className="meeting-card-match-time">▶ {Math.floor(m.match_ms / 60000)}:{String(Math.floor(m.match_ms / 1000) % 60).padStart(2, "0")}</span>
            {m.match_speaker && <span className="meeting-card-match-speaker">{shownName(m.match_speaker, myName)}</span>}
            <span className="meeting-card-match-text">{highlightMatch(m.match_text, searchQuery)}</span>
          </button>
        )}
      </div>
    );
  };

  return (
    <aside className="meeting-library" aria-label="Meeting library">
      <div className="meeting-filter-bar" ref={filterBar}
        onKeyDown={e => { if (e.key === "Escape" && filtersOpen) { e.stopPropagation(); setFiltersOpen(false); document.getElementById("meetings-filter-btn")?.focus(); } }}>
        <div className="meeting-search-input-wrap">
          <IconSearch size={15} className="meeting-search-icon" />
          <input
            aria-label="Search meetings"
            id="meetings-search-input"
            data-testid="meetings-search-input"
            type="text"
            className="meeting-search-input"
            value={searchQuery}
            onChange={e => onSearch(e.target.value)}
            placeholder="Search meetings..."
          />
          {searchQuery && (
            <button id="meetings-search-clear-btn" data-testid="meetings-search-clear-btn" type="button" className="meeting-search-clear" onClick={() => onSearch("")} aria-label="Clear search">
              <IconX size={14} />
            </button>
          )}
        </div>
        <button id="meetings-filter-btn" data-testid="meetings-filter-btn" type="button"
          className={`meeting-filter-toggle${platform !== "All" || groupByPlatform || showArchived ? " is-active" : ""}`}
          aria-expanded={filtersOpen} aria-controls="meetings-filter-popover" aria-label="Filter and sort meetings"
          onClick={() => setFiltersOpen(open => !open)}><IconFilter size={14} /></button>
        <div id="meetings-filter-popover" className={`meeting-library-filters${filtersPresence.leaving ? " is-collapsing" : ""}`} hidden={!filtersPresence.render}>
          <label className="meeting-library-filter-label" htmlFor="meetings-platform-filter">Source</label>
          <select id="meetings-platform-filter" data-testid="meetings-platform-filter" aria-label="Filter meetings by platform" value={platform} onChange={e => onPlatform(e.target.value)}>
            {platforms.map(item => <option key={item} value={item}>{item === "All" ? "All sources" : getPlatformMeta(item).label}</option>)}
          </select>
          <label className="meeting-library-filter-label" htmlFor="meetings-list-order">Order</label>
          <select id="meetings-list-order" data-testid="meetings-list-order" aria-label="Meeting list order" value={groupByPlatform ? "platform" : "recent"} onChange={e => setGroupByPlatform(e.target.value === "platform")}>
            <option value="recent">Recent first</option><option value="platform">By source</option>
          </select>
          <label className="meeting-library-filter-label" htmlFor="meetings-archive-view">Show</label>
          <select id="meetings-archive-view" data-testid="meetings-archive-view" aria-label="Show meetings or archived meetings" value={showArchived ? "archived" : "current"} onChange={e => onArchiveView(e.target.value === "archived")}>
            <option value="current">Meetings</option><option value="archived">Archived</option>
          </select>
        </div>
      </div>
      <div className="meeting-cards-list">
        {showArchived && (
          <div className="meeting-archive-banner" id="meetings-archive-banner" data-testid="meetings-archive-banner" role="status">
            <span>Archived meetings</span>
            <button type="button" id="meetings-archive-back" data-testid="meetings-archive-back" onClick={() => onArchiveView(false)}>Back to meetings</button>
          </div>
        )}
        {recording && (
          <button type="button" id="meetings-live-row" data-testid="meetings-live-row"
            className={`meeting-list-card meeting-list-row meeting-live-row${liveSelected ? " selected" : ""}`}
            aria-current={liveSelected ? "true" : undefined}
            aria-label="Open the live transcript of the call being recorded"
            onClick={onOpenLive}>
            <h3 className="meeting-card-title">{liveTitleOf(activeMeeting)}</h3>
            <div className="meeting-row-meta">
              <span className="meeting-live-row-now"><i aria-hidden="true" />Recording now</span>
              <span>{recordingClock}</span>
            </div>
          </button>
        )}
        {processing.queued.map(job => (
          <div id={`meetings-panel-div-2-${job.job_id}`} key={job.job_id} className="meeting-processing-card" role="status" data-testid="meeting-recording-queued">
            <div className="meeting-processing-body">
              <span className="meeting-processing-label">{job.title || "Meeting recording"}</span>
              <span className="meeting-processing-detail">Audio saved · waiting to transcribe</span>
              {processing.liveDraftJobs.includes(job.job_id) && <button id={`meetings-queued-read-live-btn-${job.job_id}`} data-testid="meetings-queued-read-live-btn" className="detail-tool-btn" type="button" onClick={() => onReadLiveDraft(job.job_id)}>Read live transcript</button>}
            </div>
          </div>
        ))}
        {processing.job && (
          <div id="meetings-processing-status" data-testid="meetings-processing-status" className="meeting-processing-card" role="status" aria-live="polite" aria-label={`Processing meeting: ${processing.job.title}`}>
            <span className="meeting-processing-dot" aria-hidden="true" />
            <div className="meeting-processing-body">
              <div className="meeting-processing-top-row">
                <span className="meeting-processing-label">Processing meeting…</span>
                <span className="meeting-processing-elapsed">{processing.elapsed}s</span>
              </div>
              <h3 className="meeting-card-title">{processing.job.title}</h3>
              <span className="meeting-processing-detail">{processing.job.stage || "Preparing meeting processing"}</span>
              {!!processing.preview && processing.preview.total_ms > 0 && (
                <div id="meetings-processing-progress" data-testid="meetings-processing-progress" className="meeting-processing-progress" role="progressbar" aria-label="Transcription progress"
                  aria-valuemin={0} aria-valuemax={100} aria-valuenow={Math.min(100, Math.round(processing.preview.completed_ms / processing.preview.total_ms * 100))}>
                  <span style={{ width: `${Math.min(100, processing.preview.completed_ms / processing.preview.total_ms * 100)}%` }} />
                </div>
              )}
              {batchItems && <ImportBatchList items={batchItems} percent={importPercent} stage={processing.job.stage} onOpen={onOpenImported} />}
              {!!processing.preview?.paragraphs.length && <button id="meetings-processing-read-transcript-btn" data-testid="meetings-processing-read-transcript-btn" className="detail-tool-btn" type="button" onClick={onReadPreview}>Read transcript · speaker labels pending</button>}
              {!!processing.job.job_id && processing.liveDraftJobs.includes(processing.job.job_id) && <button id="meetings-processing-read-live-btn" data-testid="meetings-processing-read-live-btn" className="detail-tool-btn" type="button" onClick={() => onReadLiveDraft(processing.job!.job_id!)}>Read live transcript</button>}
              <button id="meeting-processing-stop" data-testid="meeting-processing-stop" className="detail-tool-btn" type="button" disabled={processing.stopping || processing.job.stage?.startsWith("Saving")} onClick={() => void onStopProcessing()}>{processing.stopping ? "Stopping…" : "Stop processing"}</button>
            </div>
          </div>
        )}
        <Presence show={tasksOpen}><MyTasks onOpen={(id, ms) => { onCloseTasks(); onOpenTask(id, ms); }} onClose={onCloseTasks} onChanged={onTaskChanged} /></Presence>
        {bulkNaming && <BulkNameSuggestions meetings={bulkNaming} useGpu={useGpu} onRenamed={onRenamed} onOpen={onOpen} onClose={() => setBulkNaming(null)} />}
        {!processing.job && !batchItems && !bulkNaming && !fileNamesHidden && names.available && fileNamedMeetings.length > 0 && (
          <div id="file-named-meetings" data-testid="file-named-meetings" className="meeting-processing-card bulk-names-nudge" role="status">
            <span>{fileNamedMeetings.length === 1 ? "1 meeting is" : `${fileNamedMeetings.length} meetings are`} still named after {fileNamedMeetings.length === 1 ? "its file" : "their files"}.</span>
            <button id="file-named-suggest-btn" data-testid="file-named-suggest-btn" className="detail-tool-btn" type="button" onClick={() => setBulkNaming(fileNamedMeetings.map(m => ({ id: m.id, title: m.title })))}>Suggest names</button>
            <button id="file-named-hide-btn" data-testid="file-named-hide-btn" className="accessibility-banner-dismiss" type="button" aria-label="Hide" onClick={() => setFileNamesHidden(true)}>✕</button>
          </div>
        )}
        {!processing.job && batchItems && ImportBatchCard({ items: batchItems, running: !!importBatch?.running, namesAvailable: names.available, speechModelMissing, meetings, onOpen: onOpenImported, onSuggest: rows => { setBulkNaming(rows); clearImportBatch(); }, onDismiss: () => { onDismissError(); dismissImportBatch(); } })}
        {!processing.job && processing.stopped && !batchItems && <div id="meeting-processing-stopped" data-testid="meeting-processing-stopped" className="meeting-processing-card" role="status">
          <div className="meeting-processing-body"><span>Meeting processing stopped</span><span className="meeting-processing-detail">{processing.keptRecordingId != null ? "The recording is in your meetings. Re-transcribe it whenever you like." : "Saved meetings and original recordings are unchanged."}</span>
            {processing.keptRecordingId != null && <button id="meetings-stopped-open-btn" data-testid="meetings-stopped-open-btn" className="detail-tool-btn" type="button" onClick={() => { onDismissStopped(); onOpen(processing.keptRecordingId!); }}>Open recording</button>}
            {!!processing.preview?.paragraphs.length && <button id="meetings-stopped-read-transcript-btn" data-testid="meetings-stopped-read-transcript-btn" className="detail-tool-btn" type="button" onClick={onReadPreview}>Read partial transcript</button>}
            <button id="meetings-stopped-dismiss-btn" data-testid="meetings-stopped-dismiss-btn" className="detail-tool-btn" type="button" onClick={onDismissStopped}>Dismiss</button>
          </div>
        </div>}
        {actionError && (
          <div id="meetings-action-error" data-testid="meetings-action-error" className="meeting-processing-card meeting-processing-card--error" role="alert">
            <span className="meeting-processing-dot meeting-processing-dot--error" aria-hidden="true" />
            <div className="meeting-processing-body">
              <span className="meeting-processing-detail" title={actionError}>{actionError}</span>
            </div>
            <button id="meetings-dismiss-action-error-btn" data-testid="meetings-dismiss-action-error-btn" type="button" className="meeting-processing-dismiss" aria-label="Dismiss error" onClick={onDismissActionError}>
              <IconX size={12} />
            </button>
          </div>
        )}
        {failures.map((failure, index) => (
          <div id={index ? `meetings-processing-error-${failure.id}` : "meetings-processing-error"} data-testid="meetings-processing-error" key={failure.id} className="meeting-processing-card meeting-processing-card--error" role="alert">
            <span className="meeting-processing-dot meeting-processing-dot--error" aria-hidden="true" />
            <div className="meeting-processing-body">
              <span className="meeting-processing-label">{failure.message.startsWith("Meeting saved") ? "Meeting saved" : "Meeting processing failed"}</span>
              {failure.title && <h3 className="meeting-card-title">{failure.title}</h3>}
              <span className="meeting-processing-detail" title={failure.message}>{failure.message}</span>
              {!processing.job && index === failures.length - 1 && !!processing.preview?.paragraphs.length && <button id="meetings-error-read-transcript-btn" data-testid="meetings-error-read-transcript-btn" className="detail-tool-btn" type="button" onClick={onReadPreview}>Read partial transcript</button>}
            </div>
            <button id={index ? `meetings-dismiss-processing-error-btn-${failure.id}` : "meetings-dismiss-processing-error-btn"} data-testid="meetings-dismiss-processing-error-btn" type="button" className="meeting-processing-dismiss" aria-label="Dismiss processing error" onClick={() => onDismissError(failure.id)}>
              <IconX size={12} />
            </button>
          </div>
        ))}
        {!loaded && !loadError ? (
          <div className="meeting-list-skeleton" id="meetings-list-skeleton" data-testid="meetings-list-skeleton" role="status" aria-label="Loading meetings">
            {[0, 1, 2, 3, 4].map(i => <div key={i} className="meeting-skeleton-row library-skeleton" aria-hidden="true"><span /><span /></div>)}
          </div>
        ) : loadError && meetings.length === 0 ? (
          <div className="meeting-list-empty" id="meetings-load-error" data-testid="meetings-load-error" role="alert">
            <p>Couldn't load your meetings.</p>
            <span style={{ fontSize: "11px" }}>{loadError}</span>
            <button id="meetings-load-retry" data-testid="meetings-load-retry" type="button" className="turn-clip-btn" onClick={onRetry}>Try again</button>
          </div>
        ) : meetings.length === 0 && processing.job ? null : meetings.length === 0 ? (
          <div className="meeting-list-empty">
            <IconVideo size={28} style={{ opacity: 0.3 }} />
            <p>{platform !== "All" || searchQuery ? "No meetings match." : showArchived ? "No archived meetings." : "No meetings yet."}</p>
            {!(platform !== "All" || searchQuery) && <span style={{ fontSize: "11px" }}>
              {showArchived ? "Archive a meeting from its menu to hide it here without deleting it." : "Recorded and added meetings appear here."}
            </span>}
          </div>
        ) : groupByPlatform ? (
          Object.entries(grouped).map(([plat, groupList]) => {
            const meta = getPlatformMeta(plat);
            const isCollapsed = !!collapsedPlatforms[plat];
            return (
              <div key={plat} className="meeting-platform-group">
                <button type="button" id={`meeting-platform-${plat}`} data-testid={`meeting-platform-${plat}`} className="meeting-platform-group-header" aria-expanded={!isCollapsed}
                  onClick={() => setCollapsedPlatforms(prev => ({ ...prev, [plat]: !prev[plat] }))}>
                  <span className="platform-group-title-wrap">
                    <span className="platform-group-chevron">
                      <IconChevronRight size={13} className={`platform-group-chevron-icon${isCollapsed ? "" : " platform-group-chevron-icon--open"}`} />
                    </span>
                    <span className="platform-group-badge">{meta.label}</span>
                  </span>
                  <span className="platform-group-count">{groupList.length}</span>
                </button>
                {!isCollapsed && <div className="platform-group-cards">{groupList.map(card)}</div>}
              </div>
            );
          })
        ) : (
          meetings.flatMap((m, position) => {
            const bucket = dayBucket(m.created_at);
            const showBucket = position === 0 || dayBucket(meetings[position - 1].created_at) !== bucket;
            return [
              showBucket ? <div key={`bucket-${bucket}-${m.id}`} className="meeting-date-header">{bucket}</div> : null,
              card(m),
            ];
          })
        )}
        {canLoadMore && <button id="meetings-load-more-btn" data-testid="meetings-load-more-btn" type="button" className="meeting-load-more" disabled={loading} onClick={onLoadMore}>{loading ? "Loading…" : "Load more meetings"}</button>}
      </div>
      {!(loadError && meetings.length === 0) && <MeetingHistoryControls count={historyCount} label={countLabel} onSelect={onOpen} />}
    </aside>
  );
}

function ImportBatchCard({ items, running, namesAvailable, speechModelMissing, meetings, onOpen, onSuggest, onDismiss }: {
  items: NonNullable<ReturnType<typeof useImportBatch>>["items"];
  running: boolean;
  namesAvailable: boolean;
  speechModelMissing: boolean;
  meetings: MeetingSummaryRecord[];
  onOpen: (id: number) => void;
  onSuggest: (rows: { id: number; title: string }[]) => void;
  onDismiss: () => void;
}) {
  const counts = importBatchCounts(items);
  const reasons = !running && counts.failed > 0 ? importFailureReasons(items) : [];
  return (
    <div id="import-batch-card" data-testid="import-batch-card" className="meeting-processing-card" role="status" aria-live="polite">
      <div className="meeting-processing-body">
        <div className="meeting-processing-top-row">
          <span className="meeting-processing-label">{running ? "Importing meetings…" : "Import finished"}</span>
          <span className="meeting-processing-elapsed">{counts.done}/{counts.total}</span>
          {running && <button id="import-batch-stop-btn" data-testid="import-batch-stop-btn" className="detail-tool-btn" type="button" onClick={requestImportStop}>Stop</button>}
        </div>
        {!running && <span className="meeting-processing-detail">
          {[`${counts.done} imported`, counts.failed && `${counts.failed} failed`, counts.stopped && `${counts.stopped} not imported`].filter(Boolean).join(" · ")}
        </span>}
        {reasons.length > 0 && (
          <ul className="import-batch-reasons" id="import-batch-reasons" data-testid="import-batch-reasons" role="alert">
            {reasons.slice(0, 3).map(({ reason, count }) => <li key={reason} title={reason}>
              {reasons.length > 1 || count < counts.failed ? <strong>{count} failed: </strong> : null}{reason}
            </li>)}
            {reasons.length > 3 && <li>…and {reasons.length - 3} other problem{reasons.length === 4 ? "" : "s"} (hover a failed meeting to see why)</li>}
          </ul>
        )}
        <ImportBatchList items={items} percent={null} onOpen={onOpen} />
        {!running && <div className="bulk-names-footer">
          {namesAvailable && counts.done > 0 && <button id="import-batch-suggest-names-btn" data-testid="import-batch-suggest-names-btn" className="detail-tool-btn" type="button"
            onClick={() => onSuggest(items.filter(i => i.status === "done" && i.meetingId != null).map(i => ({ id: i.meetingId!, title: meetings.find(m => m.id === i.meetingId)?.title ?? i.title })))}>Suggest names</button>}
          {counts.failed > 0 && <button id="import-batch-retry-btn" data-testid="import-batch-retry-btn" className="detail-tool-btn" type="button"
            disabled={speechModelMissing} title={speechModelMissing ? "Download a speech model first" : "Open the import with the recordings that failed"}
            onClick={retryFailedImports}>Retry {counts.failed} failed</button>}
          <button id="import-batch-dismiss-btn" data-testid="import-batch-dismiss-btn" className="detail-tool-btn" type="button" onClick={onDismiss}
            title={counts.failed ? "Close this and forget the recordings that failed (the files themselves are untouched)" : undefined}>Dismiss</button>
        </div>}
      </div>
    </div>
  );
}
