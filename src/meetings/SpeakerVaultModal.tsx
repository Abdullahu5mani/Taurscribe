import { createPortal } from "react-dom";
import React, { useState, useEffect, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import { SpeakerVaultRecord } from "../shared/types/meetings";
import { IconX, IconPlay, IconStop, IconTrash, IconCheck, IconUsers, IconRefresh, IconSearch } from "../shared/Icons";
import { useDialogFocus } from "../shared/useDialogFocus";
import { useSpeakerModelInstalled } from "./useSpeakerModelInstalled";
import { toggleSnippetPlayback } from "./snippetPlayback";
import { VoiceBankPanel } from "./VoiceBankPanel";
import { Menu } from "../shared/Menu";

/** A steady colour per person (0–5), matching Meetings' speaker colours. */
function speakerTone(id: string): number {
    let hash = 0;
    for (let i = 0; i < id.length; i++) hash = (hash * 31 + id.charCodeAt(i)) >>> 0;
    return hash % 6;
}
import "./SpeakerVaultModal.css";
import { log } from "../shared/log";
import { leavingClass } from "../shared/Presence";
import { EXIT_MS, usePresence } from "../shared/usePresence";

interface SpeakerVaultModalProps {
    isOpen: boolean;
    onClose: () => void;
    onSpeakerUpdated?: () => void;
    /** Opens Settings → Models (where the speaker recognition model is downloaded). */
    onOpenModelSettings?: () => void;
}

export const SpeakerVaultModal: React.FC<SpeakerVaultModalProps> = ({
    isOpen,
    onClose,
    onSpeakerUpdated,
    onOpenModelSettings,
}) => {
    // The vault is voiceprints: it does not work without the speaker model.
    const { installed: speakerModelInstalled } = useSpeakerModelInstalled(isOpen);
    const [speakers, setSpeakers] = useState<SpeakerVaultRecord[]>([]);
    const [loading, setLoading] = useState(false);
    // False until the first read finishes, so "No people saved yet" never shows while loading.
    const [loaded, setLoaded] = useState(false);
    const [loadError, setLoadError] = useState("");
    const [editingSpeakerId, setEditingSpeakerId] = useState<string | null>(null);
    const [newName, setNewName] = useState("");
    const [playingSnippetId, setPlayingSnippetId] = useState<string | null>(null);
    /** The person whose Delete was clicked once and now awaits confirmation. */
    const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
    // The person whose ⋯ menu is open; its anchor is set by the button pressed.
    const [menuFor, setMenuFor] = useState<string | null>(null);
    const menuAnchorRef = useRef<HTMLElement | null>(null);
    const [actionError, setActionError] = useState("");
    /** The person whose voice-bank panel is open: find more samples, or their samples. */
    const [voiceBank, setVoiceBank] = useState<{ personId: string; mode: "find" | "samples" } | null>(null);

    const audioRef = useRef<HTMLAudioElement | null>(null);
    const playingRef = useRef(playingSnippetId);
    playingRef.current = playingSnippetId;

    const loadVault = async () => {
        setLoading(true);
        try {
            const list = await invoke<SpeakerVaultRecord[]>("list_speaker_vault");
            setSpeakers(list);
            setLoadError("");
        } catch (err) {
            log.error("Failed to load speaker vault:", err);
            setLoadError(String(err));
        } finally {
            setLoading(false);
            setLoaded(true);
        }
    };

    useEffect(() => {
        if (isOpen) {
            loadVault();
        } else {
            stopAudio();
        }
    }, [isOpen]);

    const stopAudio = () => {
        if (audioRef.current) {
            audioRef.current.pause();
            audioRef.current = null;
        }
        setPlayingSnippetId(null);
    };

    /** Plays the person's clip, or stops it when `playingId` is already them. */
    const handlePlaySnippet = (speaker: SpeakerVaultRecord, playingId = playingSnippetId) => {
        toggleSnippetPlayback({
            id: speaker.id,
            snippetPath: speaker.snippet_path,
            playingId,
            setPlayingId: setPlayingSnippetId,
            audioRef,
            stopAudio,
            onPlayError: (err) => {
                log.error("Failed to play audio snippet:", err);
                setPlayingSnippetId(null);
            },
            loadErrorMessage: "Failed to load snippet:",
        });
    };

    const handleStartRename = (speaker: SpeakerVaultRecord) => {
        setEditingSpeakerId(speaker.id);
        setNewName(speaker.name);
    };

    const handleSaveRename = async (speaker: SpeakerVaultRecord) => {
        if (!newName.trim() || newName.trim() === speaker.name) {
            setEditingSpeakerId(null);
            return;
        }

        try {
            await invoke("rename_vault_speaker", {
                speakerId: speaker.id,
                newName: newName.trim(),
            });
            setEditingSpeakerId(null);
            setActionError("");
            setSpeakers(previous => previous.map(person => person.id === speaker.id ? { ...person, name: newName.trim() } : person));
            onSpeakerUpdated?.();
        } catch (err) {
            log.error("Failed to rename speaker:", err);
            setActionError(`Couldn't rename ${speaker.name}: ${err}`);
        }
    };

    /** First click asks for confirmation; the second deletes. */
    const handleDeleteSpeaker = async (speaker: SpeakerVaultRecord) => {
        if (confirmDeleteId !== speaker.id) {
            setConfirmDeleteId(speaker.id);
            return;
        }
        setConfirmDeleteId(null);
        if (playingSnippetId === speaker.id) stopAudio();
        try {
            await invoke("delete_speaker_from_vault", { speakerId: speaker.id });
            setActionError("");
            loadVault();
            onSpeakerUpdated?.();
        } catch (err) {
            log.error("Failed to delete speaker from vault:", err);
            setActionError(`Couldn't delete ${speaker.name}: ${err}`);
        }
    };

    const handleCycleVaultSnippet = async (speaker: SpeakerVaultRecord) => {
        try {
            const [nextPath] = await invoke<[string, number]>("cycle_vault_speaker_snippet", {
                speakerId: speaker.id,
            });
            setSpeakers((prev) =>
                prev.map((s) => {
                    if (s.id === speaker.id) {
                        return {
                            ...s,
                            snippet_path: nextPath,
                        };
                    }
                    return s;
                })
            );
            if (playingRef.current === speaker.id) handlePlaySnippet({ ...speaker, snippet_path: nextPath }, null);
            setActionError("");
            onSpeakerUpdated?.();
        } catch (err) {
            log.error("Failed to cycle vault speaker snippet:", err);
            setActionError(String(err));
        }
    };

    // Escape backs out one step: a delete question or rename first, then the vault.
    const dialog = useDialogFocus(() => {
        if (confirmDeleteId) setConfirmDeleteId(null);
        else if (editingSpeakerId) setEditingSpeakerId(null);
        else onClose();
    }, isOpen);
    const presence = usePresence(isOpen, EXIT_MS);

    if (!presence.render) return null;

    const content = (
        <div className={`speaker-vault-overlay${leavingClass(presence.leaving)}`} onClick={onClose}>
            <div id="speaker-vault-modal" data-testid="speaker-vault-modal" ref={dialog} className="speaker-vault-modal" role="dialog" aria-modal="true" aria-labelledby="speaker-vault-title" onClick={(e) => e.stopPropagation()}>
                <div className="vault-header">
                    <div className="vault-title-wrap">
                        <IconUsers size={20} style={{ color: "var(--brand)" }} />
                        <h2 id="speaker-vault-title">Speaker Vault</h2>
                    </div>
                    <button type="button" id="speaker-vault-close-modal-btn" data-testid="speaker-vault-close-modal-btn" className="vault-close-btn" onClick={onClose} aria-label="Close modal">
                        <IconX size={18} />
                    </button>
                </div>

                <div className="vault-body">
                    {speakerModelInstalled === false ? (
                        <div id="speaker-vault-empty" data-testid="speaker-vault-empty" className="vault-empty vault-locked" role="status" aria-label="Speaker recognition model required">
                            <IconUsers size={32} style={{ opacity: 0.3 }} />
                            <p>Meeting speakers download required</p>
                            <span>
                                The Speaker Vault recognises people by their voice across meetings. It needs the
                                Meeting speakers download (227 MB), which runs on this computer. Until it is
                                downloaded, speaker names apply to a single meeting only.
                            </span>
                            {onOpenModelSettings && (
                                <button
                                    id="speaker-vault-download-btn"
                                    data-testid="speaker-vault-download-btn"
                                    type="button"
                                    className="vault-download-btn"
                                    onClick={() => {
                                        onClose();
                                        onOpenModelSettings();
                                    }}
                                >
                                    Open Settings → Models
                                </button>
                            )}
                        </div>
                    ) : (loading || !loaded) && speakers.length === 0 ? (
                        <div className="vault-skeleton" id="speaker-vault-skeleton" data-testid="speaker-vault-skeleton" role="status" aria-label="Loading people">
                            {[0, 1, 2].map(row => (
                                <div key={row} className="vault-skeleton-row">
                                    <span className="vault-skeleton-avatar" />
                                    <span className="vault-skeleton-name" />
                                    <span className="vault-skeleton-meta" />
                                </div>
                            ))}
                        </div>
                    ) : speakers.length === 0 && loadError ? (
                        <div id="speaker-vault-load-error" data-testid="speaker-vault-load-error" className="vault-empty" role="alert">
                            <p>Couldn't read the people list.</p>
                            <span>{loadError}</span>
                            <button id="speaker-vault-retry-btn" data-testid="speaker-vault-retry-btn" type="button" className="vault-download-btn" onClick={() => void loadVault()}>Try again</button>
                        </div>
                    ) : speakers.length === 0 ? (
                        <div className="vault-empty">
                            <IconUsers size={32} style={{ opacity: 0.3 }} />
                            <p>No people saved yet.</p>
                            <span>Name a participant in a meeting to add them here. After that they are recognised by voice in future meetings.</span>
                        </div>
                    ) : (
                        speakers.map((s) => {
                            const isEditing = editingSpeakerId === s.id;
                            const isPlaying = playingSnippetId === s.id;
                            const initials = (s.name || "S").slice(0, 2).toUpperCase();

                            const panel = voiceBank?.personId === s.id ? voiceBank.mode : null;
                            return (
                                <React.Fragment key={s.id}>
                                <div className="vault-item">
                                    <div className="vault-item-left">
                                        <div className="vault-avatar" data-tone={speakerTone(s.id)}>{initials}</div>
                                        <div className="vault-speaker-info">
                                            <div className="vault-speaker-name-row">
                                                {isEditing ? (
                                                    <input
                                                        aria-label="Speaker name"
                                                        id={`speaker-vault-rename-input-${s.id}`}
                                                        data-testid={`speaker-vault-rename-input-${s.id}`}
                                                        type="text"
                                                        className="vault-rename-input"
                                                        value={newName}
                                                        onChange={(e) => setNewName(e.target.value)}
                                                        onKeyDown={(e) => {
                                                            if (e.key === "Enter") handleSaveRename(s);
                                                            if (e.key === "Escape") setEditingSpeakerId(null);
                                                        }}
                                                        autoFocus
                                                    />
                                                ) : (
                                                    <span className="vault-speaker-name">{s.name}</span>
                                                )}
                                            </div>
                                            <div className="vault-speaker-meta">
                                                <span>{s.meeting_count} {s.meeting_count === 1 ? "call" : "calls"}</span>
                                                <span>•</span>
                                                <span>Last seen {new Date(s.last_seen).toLocaleDateString()}</span>
                                                <span>•</span>
                                                <button
                                                    type="button"
                                                    className="vault-samples-link"
                                                    id={`speaker-vault-samples-${s.id}`}
                                                    data-testid={`speaker-vault-samples-${s.id}`}
                                                    onClick={() => setVoiceBank(panel === "samples" ? null : { personId: s.id, mode: "samples" })}
                                                    aria-expanded={panel === "samples"}
                                                >
                                                    {`${s.sample_count} voice ${s.sample_count === 1 ? "sample" : "samples"}`}
                                                </button>
                                            </div>
                                        </div>
                                    </div>

                                    <div className="vault-item-actions">
                                        {s.clip_missing && !s.snippet_path && (
                                            <span className="vault-clip-missing" title="The voice clip file is gone; this person is still recognised by voice">Clip missing</span>
                                        )}
                                        {s.snippet_path && (
                                            <button
                                                type="button"
                                                id={`speaker-vault-play-${s.id}`}
                                                data-testid={`speaker-vault-play-${s.id}`}
                                                className={`vault-action-btn ${isPlaying ? "active" : ""}`}
                                                onClick={() => handlePlaySnippet(s)}
                                                title="Play 3-second voice snippet"
                                            >
                                                {isPlaying ? <IconStop size={13} /> : <IconPlay size={13} />}
                                                <span>{isPlaying ? "Stop" : "Play"}</span>
                                            </button>
                                        )}

                                        {s.candidate_snippets && s.candidate_snippets.length > 1 && (
                                            <button
                                                type="button"
                                                id={`speaker-vault-cycle-sample-${s.id}`}
                                                data-testid={`speaker-vault-cycle-sample-${s.id}`}
                                                className="vault-action-btn"
                                                onClick={() => handleCycleVaultSnippet(s)}
                                                title="Preview another existing clip (does not add a voiceprint)"
                                            >
                                                <IconRefresh size={13} />
                                                <span>
                                                    Clip {Math.max(1, (s.candidate_snippets.indexOf(s.snippet_path || "") + 1))}/{s.candidate_snippets.length}
                                                </span>
                                            </button>
                                        )}

                                        <button
                                            type="button"
                                            id={`speaker-vault-find-more-${s.id}`}
                                            data-testid={`speaker-vault-find-more-${s.id}`}
                                            className={`vault-action-btn ${panel === "find" ? "active" : ""}`}
                                            onClick={() => setVoiceBank(panel === "find" ? null : { personId: s.id, mode: "find" })}
                                            title={`Find more voice samples of ${s.name} in past meetings`}
                                            aria-expanded={panel === "find"}
                                        >
                                            <IconSearch size={13} />
                                            <span>Find more</span>
                                        </button>

                                        {isEditing ? (
                                            <button
                                                type="button"
                                                id={`speaker-vault-save-name-${s.id}`}
                                                data-testid={`speaker-vault-save-name-${s.id}`}
                                                className="vault-action-btn active"
                                                onClick={() => handleSaveRename(s)}
                                                title="Save name"
                                            >
                                                <IconCheck size={14} />
                                                <span>Save</span>
                                            </button>
                                        ) : confirmDeleteId === s.id ? (
                                            <>
                                                <button
                                                    type="button"
                                                    id={`speaker-vault-delete-confirm-${s.id}`}
                                                    data-testid={`speaker-vault-delete-confirm-${s.id}`}
                                                    className="vault-action-btn danger active"
                                                    onClick={() => handleDeleteSpeaker(s)}
                                                    title={`Forget ${s.name}'s voice`}
                                                >
                                                    <IconTrash size={13} />
                                                    <span>Delete {s.name}?</span>
                                                </button>
                                                <button
                                                    type="button"
                                                    id={`speaker-vault-delete-cancel-${s.id}`}
                                                    data-testid={`speaker-vault-delete-cancel-${s.id}`}
                                                    className="vault-action-btn"
                                                    onClick={() => setConfirmDeleteId(null)}
                                                >
                                                    <span>Cancel</span>
                                                </button>
                                            </>
                                        ) : (
                                            <button
                                                type="button"
                                                id={`speaker-vault-more-${s.id}`}
                                                data-testid={`speaker-vault-more-${s.id}`}
                                                className="vault-action-btn vault-more-btn"
                                                aria-haspopup="menu"
                                                aria-expanded={menuFor === s.id}
                                                aria-label={`More actions for ${s.name}`}
                                                onClick={event => { menuAnchorRef.current = event.currentTarget; setMenuFor(open => open === s.id ? null : s.id); }}
                                            >
                                                ⋯
                                            </button>
                                        )}
                                        <Menu anchorRef={menuAnchorRef} open={menuFor === s.id} onClose={() => setMenuFor(null)} label={`Actions for ${s.name}`}>
                                            <button type="button" role="menuitem" id={`speaker-vault-rename-${s.id}`} data-testid={`speaker-vault-rename-${s.id}`}
                                                onClick={() => { setMenuFor(null); handleStartRename(s); }}>Rename</button>
                                            <button id={`speaker-vault-modal-button-1-${s.id}`} data-testid={`speaker-vault-modal-button-1-${s.id}`} type="button" role="menuitem" onClick={() => { setMenuFor(null); setVoiceBank({ personId: s.id, mode: "samples" }); }}>Manage voice samples</button>
                                            <div id={`speaker-vault-modal-div-2-${s.id}`} data-testid={`speaker-vault-modal-div-2-${s.id}`} className="app-menu-separator" role="separator" />
                                            <button type="button" role="menuitem" className="app-menu-danger" id={`speaker-vault-delete-${s.id}`} data-testid={`speaker-vault-delete-${s.id}`}
                                                onClick={() => { setMenuFor(null); void handleDeleteSpeaker(s); }}>Forget {s.name}…</button>
                                        </Menu>
                                    </div>
                                </div>
                                {panel && (
                                    <VoiceBankPanel
                                        personId={s.id}
                                        personName={s.name}
                                        mode={panel}
                                        onChanged={() => { loadVault(); onSpeakerUpdated?.(); }}
                                        onClose={() => setVoiceBank(null)}
                                    />
                                )}
                                </React.Fragment>
                            );
                        })
                    )}
                </div>

                {(actionError || (loadError && speakers.length > 0)) && (
                    <p id="speaker-vault-error" data-testid="speaker-vault-error" className="vault-error" role="alert">
                        {actionError || `Couldn't read the people list: ${loadError}`}
                    </p>
                )}

                <div className="vault-footer">
                    <button type="button" id="speaker-vault-done-btn" data-testid="speaker-vault-done-btn" className="vault-done-btn" onClick={onClose}>
                        Done
                    </button>
                </div>
            </div>
        </div>
    );
    return typeof document !== "undefined" && document.body ? createPortal(content, document.body) : content;
};
