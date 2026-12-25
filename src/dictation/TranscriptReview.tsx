import { createPortal } from "react-dom";
import { useEffect, useMemo, useRef, useState } from "react";
import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import type { TranscriptRecord } from "../shared/types/transcript";
import { correctionSuggestion, transcriptDiff } from "./transcriptDiff";
import { checkLearnable } from "./learnedWords";
import {
  claimAudioPlayback,
  releaseAudioPlayback,
} from "../shared/audioPlayback";
import { useDialogFocus } from "../shared/useDialogFocus";
import { IconBook, IconCopy, IconRetry, IconX } from "../shared/Icons";
import "../shared/LibraryTools.css";
import { copyText } from "../shared/clipboard";
import { leavingClass, useLeaving } from "../shared/Presence";

type Correction = { soundsLike: string; correct: string };
/** What would lose unsaved edits, and the question asked before it does. */
const LOSES_EDITS = {
  close: "Close without saving your edits?",
  original: "Replace your edits with the original version?",
  cleaned: "Replace your edits with the cleaned version?",
  retranscribe: "Replace your edits with a new transcription?",
};
type LosesEdits = keyof typeof LOSES_EDITS;
export function TranscriptReview({
  id,
  onClose,
  onChanged,
  onRemember,
}: {
  id: number;
  onClose: () => void;
  onChanged?: () => void;
  /** Resolves to the vocabulary term it added, if any. */
  onRemember?: (entry: Correction) => Promise<{ vocabulary: string | null } | void>;
}) {
    const leaving = useLeaving();
  const [record, setRecord] = useState<TranscriptRecord | null>(null);
  const [draft, setDraft] = useState("");
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState(false);
  const [audioMissing, setAudioMissing] = useState(false);
  const [retranscribing, setRetranscribing] = useState(false);
  const busyRef = useRef(false);
  const [rememberOpen, setRememberOpen] = useState(false);
  const [correction, setCorrection] = useState<Correction>({
    soundsLike: "",
    correct: "",
  });
  const audio = useRef<HTMLAudioElement>(null);
  const alive = useRef(true);
  // With unsaved edits, these ask first; Esc then means "keep editing".
  const [asking, setAsking] = useState<LosesEdits | null>(null);
  const dirty = !!record && draft !== record.transcript;
  const requestClose = () => {
    if (!dirty) onClose();
    else setAsking((open) => (open ? null : "close"));
  };
  const dialog = useDialogFocus(requestClose);
  useEffect(() => {
    alive.current = true;
    let active = true;
    invoke<TranscriptRecord>("get_transcript_history", { id })
      .then((row) => {
        if (active) {
          setRecord(row);
          setDraft(row.transcript);
        }
      })
      .catch((e) => {
        if (active) setError(String(e));
      });
    return () => {
      active = false;
      alive.current = false;
      if (audio.current) {
        audio.current.pause();
        releaseAudioPlayback(audio.current);
      }
    };
  }, [id]);
  const diff = useMemo(
    () =>
      transcriptDiff(
        record?.original_transcript ?? record?.transcript ?? "",
        record?.cleaned_transcript ?? record?.transcript ?? "",
      ),
    [record],
  );
  const revise = async (revision: "edited" | "original" | "cleaned") => {
    if (!record || busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const value = await invoke<string>("revise_transcript_history", {
        id,
        revision,
        text: revision === "edited" ? draft : null,
      });
      // Saved even if this window has closed: the list behind still shows the old text.
      onChanged?.();
      if (!alive.current) return;
      const suggestion =
        revision === "edited"
          ? correctionSuggestion(record.transcript, value)
          : null;
      // Only offer a rule that is safe for every later dictation.
      const check = suggestion
        ? checkLearnable(suggestion.soundsLike, suggestion.correct)
        : null;
      if (suggestion && check?.ok) {
        setCorrection(suggestion);
        setRememberOpen(true);
      }
      setRecord({ ...record, transcript: value });
      setDraft(value);
      setNotice(
        revision !== "edited"
          ? "Saved version restored. Copy it when you are ready."
          : check && !check.ok
            ? `Edits saved. ${check.reason}`
            : suggestion
              ? "Edits saved. You can remember a spelling below."
              : "Edits saved.",
      );
    } catch (e) {
      if (alive.current) setError(String(e));
    } finally {
      busyRef.current = false;
      if (alive.current) setBusy(false);
    }
  };
  /** Transcribes the kept recording again with the loaded model and saves it. */
  const retranscribe = async () => {
    if (!record || busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    setRetranscribing(true);
    setError("");
    setNotice("");
    try {
      const result = await invoke<{ transcript: string; engine: string; model_id: string }>(
        "retranscribe_transcript_history",
        { id },
      );
      onChanged?.();
      if (!alive.current) return;
      setRecord({
        ...record,
        transcript: result.transcript,
        original_transcript: result.transcript,
        cleaned_transcript: null,
        engine: result.engine,
        model_id: result.model_id,
      });
      setDraft(result.transcript);
      setNotice(`Re-transcribed with ${result.model_id} and saved.`);
    } catch (e) {
      if (alive.current) setError(String(e));
    } finally {
      busyRef.current = false;
      if (alive.current) {
        setBusy(false);
        setRetranscribing(false);
      }
    }
  };
  const run = (action: LosesEdits) => {
    setAsking(null);
    if (action === "close") onClose();
    else if (action === "retranscribe") void retranscribe();
    else void revise(action);
  };
  const unlessUnsaved = (action: LosesEdits) => {
    if (dirty) setAsking(action);
    else run(action);
  };
  const remember = async () => {
    if (!onRemember || busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    setError("");
    setNotice("");
    try {
      const check = checkLearnable(correction.soundsLike, correction.correct);
      if (!check.ok) throw new Error(check.reason);
      const result = await onRemember(correction);
      const vocabulary = result ? result.vocabulary : null;
      if (alive.current) {
        setRememberOpen(false);
        setNotice(
          `Remembered “${correction.soundsLike.trim()}” → “${correction.correct.trim()}”` +
            (vocabulary
              ? `, and added “${vocabulary}” to your vocabulary so Whisper models listen for it.`
              : ".") +
            " See it under Settings → Dictionary → Learned from your edits.",
        );
      }
    } catch (e) {
      if (alive.current) setError(e instanceof Error ? e.message : String(e));
    } finally {
      busyRef.current = false;
      if (alive.current) setBusy(false);
    }
  };
  useEffect(() => setAudioMissing(false), [record?.id]);
  const audioPath =
    record?.review_audio_path ||
    (record?.kind === "file" ? record.source_path : null);
  const version = !record
    ? null
    : record.transcript === record.original_transcript
      ? "original"
      : record.cleaned_transcript != null &&
          record.transcript === record.cleaned_transcript
        ? "cleaned"
        : "edited";
  const words = draft.trim() ? draft.trim().split(/\s+/).length : 0;
  const content = (
    <div
      className={`library-backdrop${leavingClass(leaving)}`}
      onClick={(e) => {
        if (e.target !== e.currentTarget || busy) return;
        unlessUnsaved("close");
      }}
    >
      <div
        id="transcript-review-dialog"
        data-testid="transcript-review-dialog"
        ref={dialog}
        className="library-dialog library-dialog--review"
        role="dialog"
        aria-modal="true"
        aria-labelledby="transcript-review-title"
      >
        <header className="library-heading">
          <div>
            <h2 id="transcript-review-title">Review transcript</h2>
            <p className="library-meta">
              {record ? (
                <>
                  <span>
                    {new Date(record.created_at).toLocaleString(undefined, {
                      dateStyle: "medium",
                      timeStyle: "short",
                    })}
                  </span>
                  <span>{record.engine === "qwen3" ? "Qwen3-ASR" : record.engine === "cohere2" ? "Cohere Transcribe" : record.engine.charAt(0).toUpperCase() + record.engine.slice(1)}</span>
                  {record.processing_time_ms != null && record.kind !== "file" && <span>Response time: {record.processing_time_ms} ms</span>}
                  {record.grammar_llm_used && <span>Cleanup applied</span>}
                  {record.kind === "file" && <span className="library-pill">File</span>}
                  {record.profile_name && (
                    <span className="library-pill">{record.profile_name}</span>
                  )}
                </>
              ) : (
                "Loading transcript…"
              )}
            </p>
          </div>
          <button
            type="button"
            id="review-close"
            data-testid="review-close"
            className="library-icon-btn"
            aria-label="Close transcript review"
            title="Close (Esc)"
            onClick={() => unlessUnsaved("close")}
          >
            <IconX size={14} />
          </button>
        </header>
        <div className="library-body">
          {error && (
            <p
              className="library-error"
              id="review-error"
              data-testid="review-error"
              role="alert"
            >
              {error}
            </p>
          )}
          {notice && (
            <p
              className="library-notice"
              id="review-status"
              data-testid="review-status"
              role="status"
            >
              {notice}
            </p>
          )}
          {!record && !error && (
            <div className="library-skeleton" aria-hidden="true">
              <span />
              <span />
              <span />
            </div>
          )}
          {record && (
            <>
              {audioPath && audioMissing ? (
                <p className="review-audio-missing" data-testid="review-audio-missing">
                  The original recording is no longer on disk. The transcript is still saved.
                </p>
              ) : audioPath ? (
                <div className="review-audio">
                  <audio
                    ref={node => {const previous=audio.current;if(previous && previous!==node){previous.pause();releaseAudioPlayback(previous);}audio.current=node;}}
                    controls
                    preload="metadata"
                    src={convertFileSrc(audioPath)}
                    aria-label="Replay original recording"
                    onPlay={(e) => claimAudioPlayback(e.currentTarget, () => {})}
                    onError={() => setAudioMissing(true)}
                  />
                </div>
              ) : null}
              {record.original_transcript != null ? (
                <section className="review-section" aria-label="Cleanup changes">
                  <div className="review-section-head">
                    <h3>Cleanup changes</h3>
                    <span className="diff-legend">
                      <span className="diff-swatch diff-swatch--removed" /> Removed
                      <span className="diff-swatch diff-swatch--added" /> Added
                    </span>
                  </div>
                  <div className="transcript-diff">
                    {diff.map((part, index) =>
                      part.kind === "removed" ? (
                        <del key={index}>{part.text}</del>
                      ) : part.kind === "added" ? (
                        <ins key={index}>{part.text}</ins>
                      ) : (
                        <span key={index}>{part.text}</span>
                      ),
                    )}
                  </div>
                  <div className="review-version">
                    <span className="review-version-label">Keep</span>
                    <div id="transcript-review-div-1" data-testid="transcript-review-div-1" className="library-segmented" role="group" aria-label="Saved version">
                      <button
                        type="button"
                        id="review-original"
                        data-testid="review-original"
                        aria-pressed={version === "original"}
                        disabled={
                          busy || record.transcript === record.original_transcript
                        }
                        onClick={() => unlessUnsaved("original")}
                      >
                        Original
                      </button>
                      <button
                        type="button"
                        id="review-cleaned"
                        data-testid="review-cleaned"
                        aria-pressed={version === "cleaned"}
                        disabled={
                          busy ||
                          record.cleaned_transcript == null ||
                          record.transcript === record.cleaned_transcript
                        }
                        onClick={() => unlessUnsaved("cleaned")}
                      >
                        Cleaned
                      </button>
                      {version === "edited" && (
                        <button id="transcript-review-button-2" data-testid="transcript-review-button-2" type="button" aria-pressed disabled>
                          Your edit
                        </button>
                      )}
                    </div>
                  </div>
                </section>
              ) : (
                <p className="library-muted">
                  The original version was not retained for this older entry.
                </p>
              )}
              <section className="review-section">
                <div className="review-section-head">
                  <h3>
                    <label htmlFor="review-edit">Saved transcript</label>
                  </h3>
                  <span className="library-muted">
                    {dirty ? "Unsaved changes · " : ""}
                    {words} {words === 1 ? "word" : "words"}
                  </span>
                </div>
                <textarea
                  aria-label="Saved transcript"
                  id="review-edit"
                  data-testid="review-edit"
                  rows={6}
                  value={draft}
                  onChange={(e) => setDraft(e.target.value)}
                  disabled={busy}
                />
              </section>
              {onRemember && (
                <details
                  className="remember-correction"
                  open={rememberOpen}
                  onToggle={(e) => setRememberOpen(e.currentTarget.open)}
                >
                  <summary>
                    <IconBook size={12} aria-hidden="true" />
                    Remember a spelling
                    {correction.soundsLike && correction.correct && (
                      <span className="library-pill">
                        {correction.soundsLike} → {correction.correct}
                      </span>
                    )}
                  </summary>
                  <form
                    onSubmit={(e) => {
                      e.preventDefault();
                      void remember();
                    }}
                  >
                    <p className="library-muted">
                      Adds a replacement for future dictations, and adds a name
                      or uncommon word to your vocabulary. Everyday words are
                      never saved as a rule. Check the pair before saving.
                    </p>
                    <div className="remember-fields">
                      <label>
                        Heard as
                        <input
                          aria-label="Heard as"
                          id="review-heard"
                          data-testid="review-heard"
                          value={correction.soundsLike}
                          maxLength={120}
                          onChange={(e) =>
                            setCorrection({
                              ...correction,
                              soundsLike: e.target.value,
                            })
                          }
                        />
                      </label>
                      <span className="remember-arrow" aria-hidden="true">→</span>
                      <label>
                        Write as
                        <input
                          aria-label="Write as"
                          id="review-correct"
                          data-testid="review-correct"
                          value={correction.correct}
                          maxLength={120}
                          onChange={(e) =>
                            setCorrection({
                              ...correction,
                              correct: e.target.value,
                            })
                          }
                        />
                      </label>
                      <button
                        type="submit"
                        id="review-remember"
                        data-testid="review-remember"
                        disabled={
                          busy ||
                          !correction.soundsLike.trim() ||
                          !correction.correct.trim()
                        }
                      >
                        Remember
                      </button>
                    </div>
                  </form>
                </details>
              )}
            </>
          )}
        </div>
        {record && asking && dirty ? (
          <footer
            key="ask" // not the other footer's buttons, so autoFocus works
            className="library-footer library-footer--actions"
            id="review-close-confirm"
            data-testid="review-close-confirm"
            role="alert"
          >
            <span className="library-footer-question">{LOSES_EDITS[asking]}</span>
            <span className="library-footer-spacer" />
            <button
              type="button"
              id="review-close-discard"
              data-testid="review-close-discard"
              onClick={() => run(asking)}
            >
              Discard edits
            </button>
            <button
              type="button"
              id="review-close-keep"
              data-testid="review-close-keep"
              className="library-btn-primary"
              // The button that asked may be gone with the footer.
              autoFocus={asking !== "close"}
              onClick={() => setAsking(null)}
            >
              Keep editing
            </button>
          </footer>
        ) : record && (
          <footer className="library-footer library-footer--actions">
            <button
              type="button"
              id="review-copy"
              data-testid="review-copy"
              disabled={!draft.trim()}
              onClick={() => {
                void copyText(draft)
                  .then(() => setNotice("Copied."))
                  .catch((e) => setError(String(e)));
              }}
            >
              <IconCopy size={12} aria-hidden="true" />
              Copy text
            </button>
            {audioPath && !audioMissing && (
              <button
                type="button"
                id="review-retranscribe"
                data-testid="review-retranscribe"
                disabled={busy}
                title="Transcribe this recording again with the model that is loaded now"
                onClick={() => unlessUnsaved("retranscribe")}
              >
                <IconRetry size={12} aria-hidden="true" />
                {retranscribing ? "Re-transcribing…" : "Re-transcribe"}
              </button>
            )}
            <span className="library-footer-spacer" />
            {dirty && (
              <button
                type="button"
                id="review-discard"
                data-testid="review-discard"
                disabled={busy}
                onClick={() => setDraft(record.transcript)}
              >
                Discard
              </button>
            )}
            <button
              type="button"
              id="review-save"
              data-testid="review-save"
              className="library-btn-primary"
              disabled={busy || !draft.trim() || draft === record.transcript}
              onClick={() => void revise("edited")}
            >
              {busy ? "Saving…" : "Save edits"}
            </button>
          </footer>
        )}
      </div>
    </div>
  );
  return typeof document !== "undefined" && document.body
    ? createPortal(content, document.body)
    : content;
}
