import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { IconBookmark, IconX } from "../shared/Icons";
import "../shared/LibraryTools.css";
type Bookmark = { id: string; at_ms: number; label: string };
export function MeetingBookmarks({
  meetingId,
  currentMs,
  onSeek,
  canPlay,
  onMarksChange,
}: {
  meetingId: number;
  currentMs: number;
  onSeek: (ms: number) => void;
  canPlay: boolean;
  /** The marks' positions in ms, for drawing them on the player's scrubber. */
  onMarksChange?: (positionsMs: number[]) => void;
}) {
  const [marks, setMarks] = useState<Bookmark[]>([]);
  const [label, setLabel] = useState("");
  const [error, setError] = useState("");
  // Loading the list failed: the add form is hidden and Retry is offered.
  const [loadError, setLoadError] = useState("");
  const [busy, setBusy] = useState(false);
  const alive = useRef(true);
  const pending = useRef(false);
  const load = async () => {
    const rows = await invoke<Bookmark[]>("list_meeting_bookmarks", {
      meetingId,
    });
    if (alive.current) {
      setMarks(rows);
      onMarksChange?.(rows.map((row) => row.at_ms));
    }
  };
  useEffect(() => {
    alive.current = true;
    setLoadError("");
    void load().catch((e) => {
      if (alive.current) setLoadError(String(e));
    });
    return () => {
      alive.current = false;
    };
  // eslint-disable-next-line react-hooks/exhaustive-deps -- reloads when the meeting changes; load is recreated every render
  }, [meetingId]);
  const retryLoad = async () => {
    setLoadError("");
    try {
      await load();
    } catch (e) {
      if (alive.current) setLoadError(String(e));
    }
  };
  const mutate = async (command: string, args: Record<string, unknown>) => {
    if (pending.current) return;
    pending.current = true;
    setBusy(true);
    setError("");
    try {
      await invoke(command, args);
      await load();
      if (alive.current) setLabel("");
    } catch (e) {
      if (alive.current) setError(String(e));
    } finally {
      pending.current = false;
      if (alive.current) setBusy(false);
    }
  };
  const clock = (ms: number) =>
    `${Math.floor(ms / 60000)}:${String(Math.floor(ms / 1000) % 60).padStart(2, "0")}`;
  // Without a recording there is nothing to mark or play: show saved marks only.
  if (!canPlay && marks.length === 0 && !error && !loadError) return null;
  return (
    <section className="meeting-bookmarks" aria-label="Meeting bookmarks">
      <div className="meeting-bookmarks-row">
        <h3 className="meeting-bookmarks-title" title="Press Ctrl+Shift+B while recording, or mark the playhead here.">
          <IconBookmark size={12} />
          Bookmarks
          {marks.length > 0 && (
            <span className="meeting-bookmarks-count">{marks.length}</span>
          )}
        </h3>
        {marks.length > 0 && (
          <ul className="bookmark-chips">
            {marks.map((mark, i) => (
              <li className="bookmark-chip" key={mark.id}>
                <button
                  id={`bookmark-seek-${i}`}
                  data-testid={`bookmark-seek-${i}`}
                  type="button"
                  className="bookmark-chip-seek"
                  disabled={!canPlay}
                  title={canPlay ? "Play from here" : "Recording unavailable"}
                  onClick={() => onSeek(mark.at_ms)}
                >
                  <span className="bookmark-chip-time">{clock(mark.at_ms)}</span>
                  <span className="bookmark-chip-label">
                    {mark.label || "Marked moment"}
                  </span>
                </button>
                <button
                  id={`bookmark-delete-${i}`}
                  data-testid={`bookmark-delete-${i}`}
                  type="button"
                  className="bookmark-chip-delete"
                  disabled={busy}
                  title="Remove bookmark"
                  aria-label={`Delete bookmark ${mark.label || i + 1}`}
                  onClick={() =>
                    void mutate("delete_meeting_bookmark", { id: mark.id })
                  }
                >
                  <IconX size={10} />
                </button>
              </li>
            ))}
          </ul>
        )}
        {!loadError && <form
          className="bookmark-add"
          onSubmit={(e) => {
            e.preventDefault();
            void mutate("add_meeting_bookmark", {
              meetingId,
              atMs: Math.round(currentMs),
              label,
            });
          }}
        >
          <input
            aria-label="Bookmark label"
            id="bookmark-label"
            data-testid="bookmark-label"
            placeholder="Label (optional)"
            maxLength={240}
            value={label}
            disabled={!canPlay}
            onChange={(e) => setLabel(e.target.value)}
          />
          <button
            id="bookmark-add"
            data-testid="bookmark-add"
            type="submit"
            disabled={busy || !canPlay}
            title="Bookmark the current playback position"
          >
            + Mark {clock(currentMs)}
          </button>
        </form>}
      </div>
      {loadError ? (
        <div
          id="bookmark-error"
          data-testid="bookmark-error"
          className="library-error library-error--inline bookmark-load-error"
          role="alert"
          title={loadError}
        >
          <span>Couldn’t load bookmarks. Your meeting and transcript are unaffected.</span>
          <button
            id="bookmark-retry"
            data-testid="bookmark-retry"
            type="button"
            onClick={() => void retryLoad()}
          >
            Retry
          </button>
        </div>
      ) : error && (
        <p
          id="bookmark-list-error"
          data-testid="bookmark-error"
          className="library-error library-error--inline"
          role="alert"
        >
          {error}
        </p>
      )}
    </section>
  );
}
