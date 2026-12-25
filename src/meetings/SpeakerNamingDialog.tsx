import { useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { invoke } from "@tauri-apps/api/core";
import { useDialogFocus } from "../shared/useDialogFocus";
import type { SpeakerNameSuggestion, SpeakerVaultRecord } from "../shared/types/meetings";
import { claimAudioPlayback, releaseAudioPlayback } from "../shared/audioPlayback";
import "./SpeakerNamingDialog.css";
import { isYouName, useMyName } from "./myName";
import { leavingClass, useLeaving } from "../shared/Presence";

export interface NamingTurn { speaker_id: string; speaker_name: string; start_ms: number; end_ms: number; text?: string; channel?: number }
export interface NamingSpeaker { speaker_id: string; name: string }

/** A speaker label nobody has named yet ("Speaker 2", "Unknown", "Remote participant"). */
export const isPlaceholderName = (name: string) => !name.trim() || /^(speaker\s*\d+|unknown|remote( participant| speaker)?)$/i.test(name.trim());

/** The label lines filed as noise carry; never someone's name. */
const isBackgroundName = (name: string) => /^background( noise)?$/i.test(name.trim());

/**
 * The turns worth playing to recognise a speaker, best first: long enough to
 * hear a voice (a couple of seconds), not so long the clip drags, with words.
 */
export function sampleTurns(turns: NamingTurn[], speakerId: string): NamingTurn[] {
    const own = turns.filter(t => t.speaker_id === speakerId && t.end_ms > t.start_ms);
    const score = (t: NamingTurn) => {
        const seconds = (t.end_ms - t.start_ms) / 1000;
        const words = (t.text ?? "").trim().split(/\s+/).filter(Boolean).length;
        return (seconds >= 1.5 ? 0 : 10) + Math.abs(Math.min(seconds, 12) - 5) - Math.min(words, 20) / 10;
    };
    return [...own].sort((a, b) => score(a) - score(b) || a.start_ms - b.start_ms);
}

/** The stretch of a turn played as its sample: a little lead-in, at most ~7 s. */
export function clipRange(turn: NamingTurn): [number, number] {
    const start = Math.max(0, turn.start_ms - 150);
    return [start, Math.min(turn.end_ms + 150, start + 7000)];
}

/**
 * Plays one stretch of the meeting's own audio. The meeting playback file is
 * used rather than the separate 16 kHz speaker snippets: snippets stayed silent
 * over Jump Desktop on a Mac while meeting playback was heard.
 */
export function useClipPlayer(audioUrl: string | null) {
    const audioRef = useRef<HTMLAudioElement | null>(null);
    const [playing, setPlaying] = useState(false);
    const stop = () => {
        const audio = audioRef.current;
        audioRef.current = null;
        if (audio) releaseAudioPlayback(audio);
        setPlaying(false);
    };
    const play = (startMs: number, endMs: number) => {
        stop();
        if (!audioUrl) return;
        const audio = new Audio(audioUrl);
        audioRef.current = audio;
        const done = () => { if (audioRef.current === audio) stop(); };
        audio.ontimeupdate = () => { if (audio.currentTime * 1000 >= endMs) done(); };
        audio.onended = done;
        audio.onerror = done;
        audio.onloadedmetadata = () => {
            audio.currentTime = startMs / 1000;
            claimAudioPlayback(audio, done);
            setPlaying(true);
            audio.play().catch(done);
        };
        audio.load();
    };
    useEffect(() => stop, [audioUrl]);
    return { play, stop, playing };
}

/**
 * Names a meeting's speakers one at a time without leaving where you are:
 * it plays something each said, offers names you've used before, and can
 * fetch another sample, skip, or file the voice under background noise (a
 * shared office, someone not in the meeting).
 */
export function SpeakerNamingDialog({ meetingId, speakers, turns, audioUrl, knownNames, people = [], startAt, onRename, onMerge, onBackground, onClose }: {
    meetingId: number;
    /** Speakers to go through, in order (placeholders first). */
    speakers: NamingSpeaker[];
    turns: NamingTurn[];
    /** The meeting's playback file as a webview URL, or null when it can't play. */
    audioUrl: string | null;
    /** Names to offer: people in the Speaker Vault and this meeting's named speakers. */
    knownNames: string[];
    /** This meeting's speakers who already have a name ("You" included): choosing one merges. */
    people?: NamingSpeaker[];
    /** Speaker to begin with (default: the first). */
    startAt?: string;
    /** `oneOff`: name them in this meeting only; their voice isn't remembered. */
    onRename: (speakerId: string, name: string, oneOff?: boolean) => Promise<void>;
    /** "Same person as …": this speaker's lines join theirs. */
    onMerge?: (speakerId: string, intoSpeakerId: string) => Promise<void>;
    onBackground: (speakerId: string) => Promise<void>;
    onClose: () => void;
}) {
    const leaving = useLeaving();
    // The list is fixed when the dialog opens: naming reloads the meeting, and a
    // speaker filed under background disappears from it.
    const [queue] = useState(speakers);
    const [index, setIndex] = useState(() => Math.max(0, queue.findIndex(s => s.speaker_id === startAt)));
    const [sampleIndex, setSampleIndex] = useState(0);
    const [name, setName] = useState("");
    const [oneOff, setOneOff] = useState(false);
    const [saving, setSaving] = useState(false), [error, setError] = useState("");
    const [guesses, setGuesses] = useState<Record<string, SpeakerNameSuggestion>>({});
    const [handled, setHandled] = useState<Record<string, string>>({});
    const [vaultNames, setVaultNames] = useState<string[]>([]);
    const player = useClipPlayer(audioUrl);
    const myName = useMyName();
    // Everyone in this meeting with a name, including those named in this dialog.
    const [named, setNamed] = useState<NamingSpeaker[]>(() => people.filter(p => p.speaker_id !== "background" && !isPlaceholderName(p.name)));
    const label = (n: string) => isYouName(n) ? (myName ? `Me (${myName})` : "Me") : n;
    const inputRef = useRef<HTMLInputElement>(null);

    const speaker = queue[index];
    const samples = useMemo(() => speaker ? sampleTurns(turns, speaker.speaker_id) : [], [turns, speaker]);
    const sample = samples.length ? samples[sampleIndex % samples.length] : null;
    const guess = speaker ? guesses[speaker.speaker_id] : undefined;
    const names = useMemo(() => Array.from(new Set([...knownNames, ...vaultNames].map(n => n.trim()).filter(n => n && !isPlaceholderName(n) && !isBackgroundName(n) && n.toLowerCase() !== "you"))).sort((a, b) => a.localeCompare(b)), [knownNames, vaultNames]);
    // Someone already in this meeting, by name: saving that name merges instead.
    const others = speaker ? named.filter(p => p.speaker_id !== speaker.speaker_id) : [];
    const sameAs = (value: string) => others.find(p => p.name.trim().toLowerCase() === value.trim().toLowerCase()
        || (isYouName(p.name) && !!myName && value.trim().toLowerCase() === myName.toLowerCase()));
    // "Guest", then "Guest 2", … so two one-off people in a meeting stay apart.
    const guestNames = new Set(named.map(p => p.name.trim().toLowerCase()));
    let guestN = 1;
    while (guestNames.has((guestN === 1 ? "guest" : `guest ${guestN}`))) guestN++;
    const nextGuest = guestN === 1 ? "Guest" : `Guest ${guestN}`;
    const pastNames = names.filter(n => !named.some(p => p.name.trim().toLowerCase() === n.toLowerCase())).slice(0, 8);

    useEffect(() => {
        let current = true;
        invoke<SpeakerNameSuggestion[]>("suggest_speaker_names", { meetingId })
            .then(list => { if (current) setGuesses(Object.fromEntries((list ?? []).map(s => [s.speaker_id, s]))); })
            .catch(() => { });
        invoke<SpeakerVaultRecord[]>("list_speaker_vault")
            .then(list => { if (current) setVaultNames((list ?? []).map(person => person.name)); })
            .catch(() => { });
        return () => { current = false; };
    }, [meetingId]);

    // Each speaker (and each new sample) plays as it comes up.
    const sampleKey = sample ? `${sample.speaker_id}:${sample.start_ms}` : "";
    useEffect(() => {
        if (!sample) return;
        const [start, end] = clipRange(sample);
        player.play(start, end);
    }, [sampleKey]); // eslint-disable-line react-hooks/exhaustive-deps -- plays once per sample, not on every render of the player
    useEffect(() => { setName(""); setOneOff(false); setError(""); setSampleIndex(0); inputRef.current?.focus(); }, [index]);
    useEffect(() => () => player.stop(), []); // eslint-disable-line react-hooks/exhaustive-deps -- stops playback on close only

    const dialog = useDialogFocus(onClose, !!speaker);

    const next = () => { if (index + 1 < queue.length) setIndex(index + 1); else onClose(); };
    const act = async (outcome: string, work: () => Promise<void>) => {
        if (!speaker || saving) return;
        setSaving(true); setError("");
        try { await work(); setHandled(old => ({ ...old, [speaker.speaker_id]: outcome })); player.stop(); next(); }
        catch (e) { setError(String(e)); }
        finally { setSaving(false); }
    };
    // Naming someone can give them a new id (their entry in the Speaker Vault),
    // so whoever has that name in the meeting now is meant.
    const currentId = (person: NamingSpeaker) => {
        const sameName = people.filter(p => p.name.trim().toLowerCase() === person.name.trim().toLowerCase());
        return (sameName.find(p => p.speaker_id === person.speaker_id) ?? sameName[0] ?? person).speaker_id;
    };
    const merge = (into: NamingSpeaker) => void act(`same as ${label(into.name)}`, () => onMerge!(speaker.speaker_id, currentId(into)));
    const save = () => {
        const value = name.trim();
        if (!value) return;
        // Typed as a name it means the same as the button: noise isn't a person.
        if (isBackgroundName(value)) { background(); return; }
        const existing = onMerge && !oneOff ? sameAs(value) : undefined;
        if (existing) { merge(existing); return; }
        void act(oneOff ? `${value} (this meeting only)` : value, async () => {
            await onRename(speaker.speaker_id, value, oneOff);
            setNamed(old => [...old.filter(p => p.speaker_id !== speaker.speaker_id), { speaker_id: speaker.speaker_id, name: value }]);
        });
    };
    const background = () => void act("Background", () => onBackground(speaker.speaker_id));
    if (!speaker) return null;

    const playing = player.playing;
    // On the page itself: the open meeting's own box would otherwise hold it in.
    const content = (
        <div className={`speaker-naming-overlay${leavingClass(leaving)}`} onClick={onClose}>
            <div ref={dialog} className="speaker-naming-modal" role="dialog" aria-modal="true" aria-labelledby="speaker-naming-title" id="speaker-naming-dialog" data-testid="speaker-naming-dialog" onClick={e => e.stopPropagation()}>
                <div className="speaker-naming-header">
                    <div>
                        <h2 id="speaker-naming-title">Who is speaking?</h2>
                        <p className="speaker-naming-step">{speaker.name} · {index + 1} of {queue.length}</p>
                    </div>
                    <button type="button" className="speaker-naming-close" id="speaker-naming-close" data-testid="speaker-naming-close" aria-label="Close" onClick={onClose}>✕</button>
                </div>

                <div className="speaker-naming-sample">
                    <button type="button" className={`speaker-naming-play${playing ? " speaker-naming-play--on" : ""}`} id="speaker-naming-play" data-testid="speaker-naming-play"
                        disabled={!sample || !audioUrl} aria-label={playing ? "Stop sample" : "Play sample"}
                        onClick={() => { if (playing) player.stop(); else if (sample) { const [s, e] = clipRange(sample); player.play(s, e); } }}>
                        {playing ? "■" : "▶"}
                    </button>
                    <div className="speaker-naming-quote">
                        {sample?.text?.trim() ? <q>{sample.text.trim()}</q> : <span className="speaker-naming-muted">No words were transcribed for this sample.</span>}
                        {!audioUrl && <span className="speaker-naming-muted">This meeting's audio isn't available to play.</span>}
                    </div>
                    <button type="button" className="speaker-naming-link" id="speaker-naming-another" data-testid="speaker-naming-another"
                        disabled={samples.length < 2} onClick={() => setSampleIndex(i => i + 1)}
                        title={samples.length < 2 ? "This speaker has only one passage" : "Play something else they said"}>Find another sample</button>
                </div>

                <label className="speaker-naming-label" htmlFor="speaker-naming-name">Name</label>
                <div className="speaker-naming-input-row">
                    <input ref={inputRef} data-autofocus type="text" id="speaker-naming-name" data-testid="speaker-naming-name" list="speaker-naming-known" maxLength={80}
                        placeholder="Type a name or pick one" value={name} disabled={saving}
                        onChange={e => setName(e.target.value)} onKeyDown={e => { if (e.key === "Enter") { e.preventDefault(); save(); } }} />
                    <datalist id="speaker-naming-known">{names.map(n => <option key={n} value={n} />)}</datalist>
                    <button type="button" className="speaker-naming-btn speaker-naming-btn--primary" id="speaker-naming-save" data-testid="speaker-naming-save"
                        disabled={saving || !name.trim()} onClick={save}>{saving ? "Saving…" : onMerge && sameAs(name) ? `Merge with ${label(sameAs(name)!.name)}` : index + 1 < queue.length ? "Save & next" : "Save"}</button>
                </div>
                <label className="speaker-naming-oneoff" htmlFor="speaker-naming-oneoff">
                    <input type="checkbox" id="speaker-naming-oneoff" data-testid="speaker-naming-oneoff" checked={oneOff} disabled={saving}
                        onChange={e => setOneOff(e.target.checked)} />
                    <span>One-off speaker: name them in this meeting only, and don't remember their voice</span>
                </label>
                {onMerge && others.length > 0 && (
                    <div className="speaker-naming-group" data-testid="speaker-naming-same-as">
                        <span className="speaker-naming-group-label">Same person as</span>
                        <div className="speaker-naming-chips">
                            {others.map(p => (
                                <button id={`speaker-naming-merge-${p.speaker_id}`} key={p.speaker_id} type="button" className="speaker-naming-chip speaker-naming-chip--merge" data-testid={`speaker-naming-merge-${p.speaker_id}`} disabled={saving}
                                    onClick={() => merge(p)} title={`${speaker.name}'s lines become ${label(p.name)}'s`}>{label(p.name)}</button>
                            ))}
                        </div>
                    </div>
                )}
                <div className="speaker-naming-group">
                    <span className="speaker-naming-group-label">Or name them</span>
                    <div className="speaker-naming-chips">
                        {guess && <button type="button" className="speaker-naming-chip speaker-naming-chip--guess" id="speaker-naming-guess" data-testid="speaker-naming-guess" disabled={saving}
                            onClick={() => setName(guess.person_name)} title={`Sounds like ${guess.person_name} (${Math.round(guess.similarity * 100)}% match)`}>{guess.person_name}?</button>}
                        <button type="button" className="speaker-naming-chip" id="speaker-naming-guest" data-testid="speaker-naming-guest" disabled={saving}
                            onClick={() => { setName(nextGuest); setOneOff(true); }} title="Someone who joined just this once">{nextGuest}</button>
                        {!named.some(p => isYouName(p.name)) && <button type="button" className="speaker-naming-chip" id="speaker-naming-me" data-testid="speaker-naming-me" disabled={saving} onClick={() => setName("You")}>{label("You")}</button>}
                        {pastNames.filter(n => n !== guess?.person_name).map(n => (
                            <button id={`speaker-naming-name-${n}`} key={n} type="button" className="speaker-naming-chip" data-testid={`speaker-naming-name-${n}`} disabled={saving} onClick={() => setName(n)}>{n}</button>
                        ))}
                    </div>
                </div>

                {error && <p id="speaker-naming-error" data-testid="speaker-naming-error" className="speaker-naming-error" role="alert">{error}</p>}

                <div className="speaker-naming-footer">
                    <button type="button" className="speaker-naming-btn speaker-naming-btn--background" id="speaker-naming-background" data-testid="speaker-naming-background" disabled={saving}
                        onClick={background} title="A shared office or someone outside the meeting: their lines move to Background noise and are left out of action items.">
                        Not a person in the meeting: background noise
                    </button>
                    <span className="speaker-naming-spacer" />
                    <button type="button" className="speaker-naming-btn" id="speaker-naming-skip" data-testid="speaker-naming-skip" disabled={saving} onClick={next}>
                        {index + 1 < queue.length ? "Skip" : "Done"}
                    </button>
                </div>
                {Object.keys(handled).length > 0 && (
                    <p className="speaker-naming-muted speaker-naming-done" data-testid="speaker-naming-done">
                        {queue.filter(s => handled[s.speaker_id]).map(s => `${s.name} → ${handled[s.speaker_id]}`).join(" · ")}
                    </p>
                )}
            </div>
        </div>
    );
    return typeof document !== "undefined" && document.body ? createPortal(content, document.body) : content;
}
