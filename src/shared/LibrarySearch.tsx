import { createPortal } from "react-dom";
import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useDialogFocus } from "./useDialogFocus";
import { IconCalendar, IconChevronDown, IconPlay, IconSearch, IconUser } from "./Icons";
import { Menu } from "./Menu";
import { stripExt } from "../files/fileText";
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
/** "Any time ▾": presets set the same from/to filter the date fields do. */
type DatePreset = "any" | "today" | "week" | "month" | "year" | "custom";
const DATE_PRESETS: [Exclude<DatePreset, "custom">, string][] = [
  ["any", "Any time"],
  ["today", "Today"],
  ["week", "Past 7 days"],
  ["month", "Past 30 days"],
  ["year", "This year"],
];
/** `yyyy-mm-dd` in local time (the search reads dates in the local timezone). */
function localDay(date: Date): string {
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}
/** The first day a preset covers; it runs through today. */
export function presetStart(preset: Exclude<DatePreset, "any" | "custom">, now = new Date()): string {
  const day = new Date(now.getFullYear(), now.getMonth(), now.getDate());
  if (preset === "week") day.setDate(day.getDate() - 6);
  if (preset === "month") day.setDate(day.getDate() - 29);
  if (preset === "year") day.setMonth(0, 1);
  return localDay(day);
}
function shortDay(value: string): string {
  const [y, m, d] = value.split("-").map(Number);
  return new Date(y, m - 1, d).toLocaleDateString(undefined, { month: "short", day: "numeric" });
}
/** The button's label for a custom range: "Oct 1 – Oct 31", "From Oct 1", "Through Oct 31". */
function rangeLabel(from: string, to: string): string {
  if (from && to) return `${shortDay(from)} – ${shortDay(to)}`;
  if (from) return `From ${shortDay(from)}`;
  if (to) return `Through ${shortDay(to)}`;
  return "Custom range";
}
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
  const [datePreset, setDatePreset] = useState<DatePreset>("any");
  const [dateMenuOpen, setDateMenuOpen] = useState(false);
  const dateAnchor = useRef<HTMLButtonElement>(null);
  const closeDateMenu = useCallback(() => setDateMenuOpen(false), []);
  const chooseDatePreset = (preset: DatePreset) => {
    setDateMenuOpen(false);
    setDatePreset(preset);
    if (preset === "custom") return;
    setFrom(preset === "any" ? "" : presetStart(preset));
    setTo("");
  };
  const dateLabel = datePreset === "custom"
    ? rangeLabel(from, to)
    : DATE_PRESETS.find(([value]) => value === datePreset)?.[1] ?? "Any time";
  const [hits, setHits] = useState<LibraryHit[]>([]);
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState("");
  const generation = useRef(0);
  // Enter was pressed before the results for what was typed arrived.
  const openWhenReady = useRef(false);
  const openHit = useRef<(hit: LibraryHit) => void>(() => {});
  const dialog = useDialogFocus(onClose);
  useEffect(() => {
    const current = ++generation.current;
    openWhenReady.current = false;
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
          if (current !== generation.current) return;
          setHits(value);
          if (openWhenReady.current && value[0]) openHit.current(value[0]);
          openWhenReady.current = false;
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
    setDatePreset("any");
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
  openHit.current = open;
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
            aria-label="Search words or meeting title"
            aria-controls="library-search-results"
            id="library-query"
            data-testid="library-query"
            className="library-search-input"
            value={text}
            onChange={(e) => setText(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && (busy || hits[0])) {
                e.preventDefault();
                // The list may still be for the text before this one.
                if (busy) openWhenReady.current = true;
                else open(hits[0]);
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
          <button
            ref={dateAnchor}
            type="button"
            id="library-date-btn"
            data-testid="library-date-btn"
            className="library-filter-field library-date-btn"
            aria-haspopup="menu"
            aria-expanded={dateMenuOpen}
            aria-label={`Date: ${dateLabel}`}
            onClick={() => setDateMenuOpen((open) => !open)}
          >
            <IconCalendar size={12} aria-hidden="true" />
            <span>{dateLabel}</span>
            <IconChevronDown size={11} className="library-date-caret" aria-hidden="true" />
          </button>
          <Menu
            anchorRef={dateAnchor}
            open={dateMenuOpen}
            onClose={closeDateMenu}
            label="Date"
            id="library-date-menu"
            testId="library-date-menu"
            className="library-date-menu"
          >
            {DATE_PRESETS.map(([value, name]) => (
              <button
                key={value}
                type="button"
                role="menuitemradio"
                aria-checked={datePreset === value}
                id={`library-date-${value}`}
                data-testid={`library-date-${value}`}
                onClick={() => chooseDatePreset(value)}
              >
                <span>{name}</span>
                {datePreset === value && <span className="app-menu-hint" aria-hidden="true">✓</span>}
              </button>
            ))}
            <div className="app-menu-separator" role="separator" />
            <button
              type="button"
              role="menuitemradio"
              aria-checked={datePreset === "custom"}
              id="library-date-custom"
              data-testid="library-date-custom"
              onClick={() => chooseDatePreset("custom")}
            >
              <span>Custom range…</span>
              {datePreset === "custom" && <span className="app-menu-hint" aria-hidden="true">✓</span>}
            </button>
          </Menu>
          {datePreset === "custom" && <div className="library-filter-field library-filter-dates">
            <input
              aria-label="From date"
              id="library-from"
              data-testid="library-from"
              type="date"
              autoFocus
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
          </div>}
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
            className={`library-status${hits.length === 0 && (busy || !error) ? " library-sr-only" : ""}`}
            role="status"
          >
            {busy
              ? "Searching…"
              : hits.length
                ? `${hits.length}${hits.length === 100 ? "+" : ""} ${hits.length === 1 ? "passage" : "passages"}${hits.length === 100 ? " · Refine your search to see more" : ""}`
                : "No matches"}
          </p>
          {busy && !error && hits.length === 0 && (
            <div className="library-skeleton" aria-hidden="true"><span /><span /><span /><span /></div>
          )}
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
              {text.trim() && (
                <button
                  type="button"
                  id="library-clear-search"
                  data-testid="library-clear-search"
                  className="library-link-btn"
                  onClick={() => {
                    setText("");
                    document.getElementById("library-query")?.focus();
                  }}
                >
                  Clear search
                </button>
              )}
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
                      if (name.toLowerCase() === hit.kind) return "";
                      return hit.kind === "file" ? stripExt(name) : name;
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
        </footer>
      </section>
    </div>
  );
  return typeof document !== "undefined" && document.body
    ? createPortal(content, document.body)
    : content;
}
