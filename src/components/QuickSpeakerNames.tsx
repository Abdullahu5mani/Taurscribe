import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { SpeakerNameSuggestion } from "../types/meetings";

export interface UnnamedSpeaker { speaker_id: string; name: string; sample: string; start_ms: number }

/**
 * Name every unnamed speaker in one go: each row shows something they said,
 * a name box, "Me", and the Speaker Vault's guess when it has one.
 */
export function QuickSpeakerNames({ meetingId, speakers, onSave, onPlay, disabled }: {
  meetingId: number;
  speakers: UnnamedSpeaker[];
  onSave: (names: { speakerId: string; name: string }[]) => Promise<void>;
  onPlay?: (ms: number) => void;
  disabled?: boolean;
}) {
  const [names, setNames] = useState<Record<string, string>>({});
  const [guesses, setGuesses] = useState<Record<string, SpeakerNameSuggestion>>({});
  const [saving, setSaving] = useState(false), [error, setError] = useState("");

  useEffect(() => {
    let current = true;
    setNames({}); setError("");
    invoke<SpeakerNameSuggestion[]>("suggest_speaker_names", { meetingId })
      .then(list => { if (current) setGuesses(Object.fromEntries((list ?? []).map(s => [s.speaker_id, s]))); })
      .catch(() => { if (current) setGuesses({}); });
    return () => { current = false; };
  }, [meetingId]);

  const filled = speakers.filter(s => names[s.speaker_id]?.trim());
  const usedMe = Object.values(names).some(n => n.trim().toLowerCase() === "you");
  const save = async () => {
    if (!filled.length || saving) return;
    setSaving(true); setError("");
    try { await onSave(filled.map(s => ({ speakerId: s.speaker_id, name: names[s.speaker_id].trim() }))); }
    catch (e) { setError(String(e)); }
    finally { setSaving(false); }
  };

  return <div className="quick-speaker-names" id="quick-speaker-names" data-testid="quick-speaker-names">
    {speakers.map(s => {
      const guess = guesses[s.speaker_id];
      const set = (value: string) => setNames(old => ({ ...old, [s.speaker_id]: value }));
      return <div className="quick-speaker-row" key={s.speaker_id} data-testid={`quick-speaker-${s.speaker_id}`}>
        <div className="quick-speaker-who">
          <strong>{s.name}</strong>
          {s.sample && <button type="button" className="quick-speaker-sample" id={`quick-speaker-play-${s.speaker_id}`} data-testid={`quick-speaker-play-${s.speaker_id}`}
            disabled={!onPlay} onClick={() => onPlay?.(s.start_ms)} title="Play this moment">▶ <q>{s.sample}</q></button>}
        </div>
        <div className="quick-speaker-input">
          <input type="text" id={`quick-speaker-name-${s.speaker_id}`} data-testid={`quick-speaker-name-${s.speaker_id}`} aria-label={`Name for ${s.name}`}
            placeholder="Name" maxLength={80} value={names[s.speaker_id] ?? ""} disabled={disabled || saving}
            onChange={e => set(e.target.value)} onKeyDown={e => { if (e.key === "Enter") void save(); }} />
          {guess && !names[s.speaker_id] && <button type="button" className="quick-speaker-chip" id={`quick-speaker-guess-${s.speaker_id}`} data-testid={`quick-speaker-guess-${s.speaker_id}`}
            disabled={disabled || saving} onClick={() => set(guess.person_name)} title={`Sounds like ${guess.person_name} (${Math.round(guess.similarity * 100)}% match)`}>{guess.person_name}?</button>}
          {!usedMe && !names[s.speaker_id] && <button type="button" className="quick-speaker-chip" id={`quick-speaker-me-${s.speaker_id}`} data-testid={`quick-speaker-me-${s.speaker_id}`}
            disabled={disabled || saving} onClick={() => set("You")}>Me</button>}
        </div>
      </div>;
    })}
    <div className="quick-speaker-footer">
      <button type="button" className="meeting-action-drafts-btn meeting-action-drafts-btn--primary" id="quick-speaker-save" data-testid="quick-speaker-save"
        disabled={disabled || saving || !filled.length} onClick={() => void save()}>{saving ? "Saving…" : filled.length === speakers.length ? "Save names" : `Save ${filled.length} of ${speakers.length}`}</button>
      {error && <span id="quick-speaker-names-error" data-testid="quick-speaker-names-error" className="detail-toolbar-error" role="alert">{error}</span>}
    </div>
  </div>;
}
