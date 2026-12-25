import { useState } from "react";
import type { DictEntry } from "../dictation/usePersonalization";
import { IconBook, IconTrash } from "../shared/Icons";
import "./DictionarySection.css";

export function DictionarySection({
    dictionary, addDictEntry, updateDictEntry, removeDictEntry,
}: {
    dictionary: DictEntry[];
    addDictEntry: (entry: Omit<DictEntry, "id">) => void;
    updateDictEntry: (id: string, updates: Partial<Omit<DictEntry, "id">>) => void;
    removeDictEntry: (id: string) => void;
}) {
    const [newSoundsLike, setNewSoundsLike] = useState("");
    const [newCorrect, setNewCorrect] = useState("");

    const handleAddDict = () => {
        const slike = newSoundsLike.trim();
        const co = newCorrect.trim();
        if (!slike || !co) return;
        addDictEntry({ soundsLike: slike, correct: co });
        setNewSoundsLike(""); setNewCorrect("");
    };

    return (
        <>
            {/* ── Custom Dictionary ───────────────────────────────── */}
            <h3 className="settings-section-title" style={{ marginTop: '36px' }}>Replacements</h3>

            <div className="setting-card">
                <p className="setting-card-desc">Fix words the engine keeps getting wrong. Runs before grammar correction.</p>

                <div className="dict-add-row">
                    <div className="dict-add-fields">
                        <div className="dict-field">
                            <label className="dict-field-label" htmlFor="dict-input-sounds-like">Sounds like</label>
                            <input
                                type="text"
                                id="dict-input-sounds-like"
                                data-testid="dict-input-sounds-like"
                                className="dict-input"
                                placeholder="e.g. tor scribe"
                                aria-label="Sounds like word or phrase"
                                value={newSoundsLike}
                                onChange={e => setNewSoundsLike(e.target.value)}
                                onKeyDown={e => { if (e.key === 'Enter') handleAddDict(); }}
                            />
                        </div>
                        <span className="dict-arrow">→</span>
                        <div className="dict-field">
                            <label className="dict-field-label" htmlFor="dict-input-correct">Correct spelling</label>
                            <input
                                type="text"
                                id="dict-input-correct"
                                data-testid="dict-input-correct"
                                className="dict-input"
                                placeholder="e.g. Taurscribe"
                                aria-label="Correct spelling word or phrase"
                                value={newCorrect}
                                onChange={e => setNewCorrect(e.target.value)}
                                onKeyDown={e => { if (e.key === 'Enter') handleAddDict(); }}
                            />
                        </div>
                    </div>
                    <button
                        type="button"
                        id="dict-add-btn"
                        data-testid="dict-add-btn"
                        className="ghost-btn ghost-btn--confirm"
                        onClick={handleAddDict}
                        disabled={!newSoundsLike.trim() || !newCorrect.trim()}
                        aria-label="Add dictionary entry"
                    >+ Add</button>
                </div>

                {dictionary.length === 0 ? (
                    <div className="dict-empty">
                        <span className="dict-empty-icon"><IconBook size={28} /></span>
                        <span>No entries yet — add words the AI keeps getting wrong.</span>
                    </div>
                ) : (
                    <div className="dict-list">
                        {dictionary.map(entry => (
                            <div key={entry.id} className="dict-entry" id={`dict-entry-${entry.id}`} data-testid={`dict-entry-${entry.id}`}>
                                <input
                                    type="text"
                                    id={`dict-entry-sounds-like-${entry.id}`}
                                    data-testid={`dict-entry-sounds-like-${entry.id}`}
                                    aria-label={`Sounds like for ${entry.soundsLike}`}
                                    className="dict-input dict-input--inline"
                                    value={entry.soundsLike}
                                    onChange={e => updateDictEntry(entry.id, { soundsLike: e.target.value })}
                                    title="What it sounds like"
                                />
                                <span className="dict-arrow-sm">→</span>
                                <input
                                    type="text"
                                    id={`dict-entry-correct-${entry.id}`}
                                    data-testid={`dict-entry-correct-${entry.id}`}
                                    aria-label={`Correct spelling for ${entry.correct}`}
                                    className="dict-input dict-input--inline"
                                    value={entry.correct}
                                    onChange={e => updateDictEntry(entry.id, { correct: e.target.value })}
                                    title="Correct spelling"
                                />
                                <button
                                    type="button"
                                    id={`dict-delete-btn-${entry.id}`}
                                    data-testid={`dict-delete-btn-${entry.id}`}
                                    className="dict-delete"
                                    onClick={() => removeDictEntry(entry.id)}
                                    aria-label={`Remove ${entry.soundsLike} → ${entry.correct}`}
                                >
                                    <IconTrash size={14} />
                                </button>
                            </div>
                        ))}
                    </div>
                )}
            </div>
        </>
    );
}
