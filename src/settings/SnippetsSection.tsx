import { useState } from "react";
import type { SnippetEntry } from "../dictation/usePersonalization";
import { IconFileLightning, IconTrash } from "../shared/Icons";
import "./SnippetsSection.css";

export function SnippetsSection({
    snippets, addSnippet, updateSnippet, removeSnippet,
}: {
    snippets: SnippetEntry[];
    addSnippet: (entry: Omit<SnippetEntry, "id">) => void;
    updateSnippet: (id: string, updates: Partial<Omit<SnippetEntry, "id">>) => void;
    removeSnippet: (id: string) => void;
}) {
    const [newTrigger, setNewTrigger] = useState("");
    const [newExpansion, setNewExpansion] = useState("");

    const handleAddSnippet = () => {
        const trigger = newTrigger.trim();
        const expansion = newExpansion.trim();
        if (!trigger || !expansion) return;
        addSnippet({ trigger, expansion });
        setNewTrigger(""); setNewExpansion("");
    };

    return (
        <>
            {/* ── Text Snippets ───────────────────────────────────── */}
            <h3 className="settings-section-title" style={{ marginTop: '36px' }}>Text snippets</h3>

            <div className="setting-card">
                <p className="setting-card-desc">Say a trigger phrase to insert longer text. Expands after grammar correction.</p>

                <div className="snippet-add-section">
                    <div className="snippet-add-row">
                        <div className="dict-field">
                            <label className="dict-field-label" htmlFor="snippet-input-trigger">Trigger phrase</label>
                            <input
                                type="text"
                                id="snippet-input-trigger"
                                data-testid="snippet-input-trigger"
                                className="dict-input"
                                placeholder="e.g. ty"
                                aria-label="Snippet trigger phrase"
                                value={newTrigger}
                                onChange={e => setNewTrigger(e.target.value)}
                            />
                        </div>
                        <span className="dict-arrow">→</span>
                        <div className="dict-field snippet-expansion-field">
                            <label className="dict-field-label" htmlFor="snippet-input-expansion">Expands to</label>
                            <textarea
                                id="snippet-input-expansion"
                                data-testid="snippet-input-expansion"
                                className="snippet-textarea"
                                placeholder="e.g. Thank you for your time!"
                                aria-label="Snippet expands to text"
                                value={newExpansion}
                                onChange={e => setNewExpansion(e.target.value)}
                                rows={2}
                            />
                        </div>
                    </div>
                    <button
                        type="button"
                        id="snippet-add-btn"
                        data-testid="snippet-add-btn"
                        className="ghost-btn ghost-btn--confirm"
                        onClick={handleAddSnippet}
                        disabled={!newTrigger.trim() || !newExpansion.trim()}
                        aria-label="Add snippet entry"
                    >+ Add</button>
                </div>

                {snippets.length === 0 ? (
                    <div className="dict-empty">
                        <span className="dict-empty-icon"><IconFileLightning size={28} /></span>
                        <span>No snippets yet — create shortcuts for text you repeat often.</span>
                    </div>
                ) : (
                    <div className="snippet-list">
                        {snippets.map(snippet => (
                            <div key={snippet.id} className="snippet-entry" id={`snippet-entry-${snippet.id}`} data-testid={`snippet-entry-${snippet.id}`}>
                                <div className="snippet-entry-top">
                                    <div className="snippet-trigger-wrap">
                                        <span className="snippet-label">Say:</span>
                                        <input
                                            type="text"
                                            id={`snippet-entry-trigger-${snippet.id}`}
                                            data-testid={`snippet-entry-trigger-${snippet.id}`}
                                            aria-label={`Trigger phrase for ${snippet.trigger}`}
                                            className="dict-input dict-input--inline snippet-trigger-input"
                                            value={snippet.trigger}
                                            onChange={e => updateSnippet(snippet.id, { trigger: e.target.value })}
                                            title="Trigger phrase"
                                        />
                                    </div>
                                    <button
                                        type="button"
                                        id={`snippet-delete-btn-${snippet.id}`}
                                        data-testid={`snippet-delete-btn-${snippet.id}`}
                                        className="dict-delete"
                                        onClick={() => removeSnippet(snippet.id)}
                                        aria-label={`Remove snippet: ${snippet.trigger}`}
                                    >
                                        <IconTrash size={14} />
                                    </button>
                                </div>
                                <div className="snippet-expansion-wrap">
                                    <span className="snippet-label">Get:</span>
                                    <textarea
                                        id={`snippet-entry-expansion-${snippet.id}`}
                                        data-testid={`snippet-entry-expansion-${snippet.id}`}
                                        aria-label={`Expansion text for ${snippet.trigger}`}
                                        className="snippet-textarea snippet-textarea--inline"
                                        value={snippet.expansion}
                                        onChange={e => updateSnippet(snippet.id, { expansion: e.target.value })}
                                        rows={2}
                                        title="Expansion text"
                                    />
                                </div>
                            </div>
                        ))}
                    </div>
                )}
            </div>
        </>
    );
}
