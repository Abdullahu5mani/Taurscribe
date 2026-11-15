import { createPortal } from "react-dom";
import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useDialogFocus } from "../hooks/useDialogFocus";
import { IconCalendar, IconPlay, IconSearch, IconUser } from "./Icons";
import "./LibraryTools.css";
import { leavingClass, useLeaving } from "./Presence";
export type MeetingFocus = {
  id: number;
  startMs: number | null;
  request: number;
};
export type LibraryHit = {
  id: number;
  kind: "meeting" | "dictation" | "file";
  title: string;
  text: string;
  created_at: string;
  speaker: string | null;
  start_ms: number | null;
  end_ms: number | null;
};
export function passagePreview(text: string, query: string): string {
  const at = text.toLocaleLowerCase().indexOf(query.trim().toLocaleLowerCase());
  let start = Math.max(0, at - 90);
  // Start on a word boundary rather than mid-word.
  const space = start ? text.slice(start, Math.max(start, at)).search(/\s/) : -1;
  if (space >= 0) start += space + 1;
  const end = Math.min(text.length, start + 350);
  return `${start ? "…" : ""}${text.slice(start, end)}${end < text.length ? "…" : ""}`;
}
const KINDS = [
  ["all", "Everything"],
  ["meeting", "Meetings"],
  ["dictation", "Dictations"],
  ["file", "Files"],
] as const;
const KIND_LABEL: Record<LibraryHit["kind"], string> = {
  meeting: "Meeting",
  dictation: "Dictation",
  file: "File",
};
/** Wraps every case-insensitive occurrence of `query` in <mark>. */
function highlight(text: string, query: string): React.ReactNode {
  const needle = query.trim().toLocaleLowerCase();
  if (!needle) return text;
  const hay = text.toLocaleLowerCase();
  const parts: React.ReactNode[] = [];
  let at = 0;
  for (let hit = hay.indexOf(needle); hit >= 0; hit = hay.indexOf(needle, at)) {
    if (hit > at) parts.push(text.slice(at, hit));
    parts.push(<mark key={hit}>{text.slice(hit, hit + needle.length)}</mark>);
    at = hit + needle.length;
  }
  parts.push(text.slice(at));
  return parts;
}
export function LibrarySearch({
  onClose,
  onOpenMeeting,
  onOpenTranscript,
  onOpenFile,
}: {
  onClose: () => void;
  onOpenMeeting: (hit: MeetingFocus) => void;
  onOpenTranscript: (id: number) => void;
  /** File transcripts open in Files; without this they use the review dialog. */
  onOpenFile?: (id: number) => void;
}) {
    const leaving = useLeaving();
  const [text, setText] = useState("");
  const [kind, setKind] = useState("all");
  const [from, setFrom] = useState("");
  const [to, setTo] = useState("");
  const [speaker, setSpeaker] = useState("");
  const [hits, setHits] = useState<LibraryHit[]>([]);
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState("");
  const generation = useRef(0);
  const dialog = useDialogFocus(onClose);
  useEffect(() => {
    const current = ++generation.current;
    setBusy(true);
    setError("");
    const timer = setTimeout(() => {
      invoke<LibraryHit[]>("search_library", {
        query: {
          text,
          kind,
          from: from || null,
          to: to || null,
          speaker: speaker || null,
        },
      })
        .then((value) => {
          if (current === generation.current) setHits(value);
        })
        .catch((e) => {
          if (current === generation.current) {
            setHits([]);
            setError(String(e));
          }
        })
        .finally(() => {
          if (current === generation.current) setBusy(false);
        });
    }, 180);
    return () => {
      clearTimeout(timer);
      // eslint-disable-next-line react-hooks/exhaustive-deps -- a counter bumped on cleanup so late async results are ignored
      ++generation.current;
    };
  }, [text, kind, from, to, speaker]);
  const filtersActive = kind !== "all" || !!speaker || !!from || !!to;
  const clearFilters = () => {
    setKind("all");
    setSpeaker("");
    setFrom("");
    setTo("");
  };
  // Arrow keys walk the result list; Enter in the query opens the top hit.
  const moveFocus = (event: React.KeyboardEvent, from: number) => {
    if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
    const next = from + (event.key === "ArrowDown" ? 1 : -1);
    const target =
      next < 0
        ? document.getElementById("library-query")
        : document.getElementById(`library-hit-${next}`);
    if (target) {
      event.preventDefault();
      target.focus();
    }
  };
  const open = (hit: LibraryHit) =>
    hit.kind === "meeting"
      ? onOpenMeeting({
          id: hit.id,
          startMs: hit.start_ms,
          request: Date.now(),
        })
      : hit.kind === "file" && onOpenFile
        ? onOpenFile(hit.id)
        : onOpenTranscript(hit.id);
  const content = (
    <div
      className={`library-backdrop library-backdrop--top${leavingClass(leaving)}`}
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <section
        id="library-search-dialog"
        data-testid="library-search-dialog"
        className="library-dialog library-dialog--search"
        role="dialog"
        aria-modal="true"
        aria-labelledby="library-search-title"
        ref={dialog}
      >
        <h2 id="library-search-title" className="library-sr-only">
          Search your library
        </h2>
        <div className="library-search-bar">
          <IconSearch size={16} className="library-search-icon" aria-hidden="true" />
          <label htmlFor="library-query" className="library-sr-only">
            Search words or a meeting title
          </label>
          <input
            data-autofocus
            autoFocus
            aria-label="Search words or meeting title"
            aria-controls="library-search-results"
            id="library-query"
            data-testid="library-query"
            className="library-search-input"
            value={text}
            onChange={(e) => setText(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && hits[0]) {
                e.preventDefault();
                open(hits[0]);
              } else moveFocus(e, -1);
            }}
            placeholder="Search dictations, files and meetings…"
            maxLength={250}
            autoComplete="off"
            spellCheck={false}
          />
          {busy && <span className="library-spinner" aria-hidden="true" />}
          <button
            id="library-search-close"
            data-testid="library-search-close"
            type="button"
            className="library-icon-btn"
            onClick={onClose}
            aria-label="Close search"
            title="Close (Esc)"
          >
            <kbd>esc</kbd>
          </button>
        </div>
        <div className="library-filters">
          <div
            id="library-kind"
            data-testid="library-kind"
            className="library-segmented"
            role="radiogroup"
            aria-label="Search type"
          >
            {KINDS.map(([value, name]) => (
              <button
                key={value}
                type="button"
                role="radio"
                id={`library-kind-${value}`}
                data-testid={`library-kind-${value}`}
                aria-checked={kind === value}
                onClick={() => setKind(value)}
              >
                {name}
              </button>
            ))}
          </div>
          <label className="library-filter-field">
            <IconUser size={12} aria-hidden="true" />
            <input
              aria-label="Meeting speaker"
              id="library-speaker"
              data-testid="library-speaker"
              value={speaker}
              onChange={(e) => setSpeaker(e.target.value)}
              placeholder="Speaker"
              maxLength={60}
            />
          </label>
          <div className="library-filter-field library-filter-dates">
            <IconCalendar size={12} aria-hidden="true" />
            <input
              aria-label="From date"
              id="library-from"
              data-testid="library-from"
              type="date"
              value={from}
              max={to || undefined}
              onChange={(e) => setFrom(e.target.value)}
            />
            <span aria-hidden="true">–</span>
            <input
              aria-label="Through date"
              id="library-to"
              data-testid="library-to"
              type="date"
              value={to}
              min={from || undefined}
              onChange={(e) => setTo(e.target.value)}
            />
          </div>
          {filtersActive && (
            <button
              type="button"
              id="library-clear-filters"
              data-testid="library-clear-filters"
              className="library-link-btn"
              onClick={clearFilters}
            >
              Clear filters
            </button>
          )}
        </div>
        <div className="library-body">
          {error && (
            <p
              id="library-search-error"
              data-testid="library-search-error"
              className="library-error"
              role="alert"
            >
              {error}
            </p>
          )}
          <p
            id="library-search-status"
            data-testid="library-search-status"
            className="library-status"
            role="status"
          >
            {busy
              ? "Searching…"
              : hits.length
                ? `${hits.length}${hits.length === 100 ? "+" : ""} ${hits.length === 1 ? "passage" : "passages"}${hits.length === 100 ? " · Refine your search to see more" : ""}`
                : "No matches"}
          </p>
          {!busy && !error && hits.length === 0 && (
            <div className="library-empty">
              <IconSearch size={22} aria-hidden="true" />
              <strong>
                {text.trim() ? `Nothing matches “${text.trim()}”` : "Nothing here yet"}
              </strong>
              <span>
                {filtersActive
                  ? "Try clearing the filters or using fewer words."
                  : text.trim()
                    ? "Try fewer or different words."
                    : "Dictations, files and meetings you record show up here."}
              </span>
            </div>
          )}
          <div
            id="library-search-results"
            className={`library-search-results${busy ? " library-search-results--stale" : ""}`}
          >
            {hits.map((hit, index) => (
              <button
                type="button"
                id={`library-hit-${index}`}
                data-testid={`library-hit-${index}`}
                className="library-search-hit"
                key={`${hit.kind}-${hit.id}-${index}`}
                onKeyDown={(e) => moveFocus(e, index)}
                onClick={() => open(hit)}
              >
                <span className="library-hit-head">
                  <span className={`library-kind-badge library-kind-badge--${hit.kind}`}>
                    {KIND_LABEL[hit.kind]}
                  </span>
                  <strong>
                    {(() => {
                      const name = hit.title.split(/[\\/]/).pop() ?? "";
                      return name.toLowerCase() === hit.kind ? "" : name;
                    })()}
                  </strong>
                  <time dateTime={hit.created_at}>
                    {new Date(hit.created_at).toLocaleString(undefined, {
                      month: "short",
                      day: "numeric",
                      hour: "numeric",
                      minute: "2-digit",
                    })}
                  </time>
                </span>
                {(hit.speaker || hit.start_ms !== null) && (
                  <span className="library-hit-meta">
                    {hit.start_ms !== null && (
                      <span className="library-time-chip">
                        <IconPlay size={8} aria-hidden="true" />
                        {Math.floor(hit.start_ms / 60000)}:
                        {String(Math.floor(hit.start_ms / 1000) % 60).padStart(2, "0")}
                      </span>
                    )}
                    {hit.speaker && <span>{hit.speaker}</span>}
                  </span>
                )}
                <span className="library-hit-text">
                  {highlight(passagePreview(hit.text, text), text)}
                </span>
              </button>
            ))}
          </div>
        </div>
        <footer className="library-footer" aria-hidden="true">
          <span><kbd>↑</kbd><kbd>↓</kbd> move</span>
          <span><kbd>↵</kbd> open</span>
          <span><kbd>esc</kbd> close</span>
          <span className="library-footer-note">Dates use your local timezone</span>
        </footer>
      </section>
    </div>
  );
  return typeof document !== "undefined" && document.body
    ? createPortal(content, document.body)
    : content;
}
