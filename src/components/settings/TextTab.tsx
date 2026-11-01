import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { DictEntry, SnippetEntry } from "../../hooks/usePersonalization";
import { IconBook, IconFileLightning, IconTrash, IconBolt, IconX } from "../Icons";
import { log } from "../../utils/log";

interface TextTabProps {
    dictionary: DictEntry[];
    loadError?: string | null;
    onRetryLoad?: () => void;
    addDictEntry: (entry: Omit<DictEntry, "id">) => void;
    updateDictEntry: (id: string, updates: Partial<Omit<DictEntry, "id">>) => void;
    removeDictEntry: (id: string) => void;
    /** Removes a learned correction and the vocabulary term it added. */
    forgetLearned?: (id: string) => void;
    snippets: SnippetEntry[];
    addSnippet: (entry: Omit<SnippetEntry, "id">) => void;
    updateSnippet: (id: string, updates: Partial<Omit<SnippetEntry, "id">>) => void;
    removeSnippet: (id: string) => void;
    // Custom Vocabulary & Jargon
    customVocabulary?: string[];
    contextBiasEnabled?: boolean;
    addVocabWord?: (word: string) => void;
    removeVocabWord?: (word: string) => void;
    addVocabPreset?: (category: "developer" | "medical" | "legal") => void;
    clearVocab?: () => void;
    setContextBiasEnabled?: (enabled: boolean) => void;
}

export function TextTab({
    dictionary, loadError, onRetryLoad, addDictEntry, updateDictEntry, removeDictEntry, forgetLearned,
    snippets, addSnippet, updateSnippet, removeSnippet,
    customVocabulary = [], contextBiasEnabled = true,
    addVocabWord, removeVocabWord, addVocabPreset, clearVocab, setContextBiasEnabled,
}: TextTabProps) {
    const [newSoundsLike, setNewSoundsLike] = useState("");
    const [newCorrect, setNewCorrect] = useState("");
    const [newTrigger, setNewTrigger] = useState("");
    const [newExpansion, setNewExpansion] = useState("");
    const [newVocabTerm, setNewVocabTerm] = useState("");
    const [previewData, setPreviewData] = useState<{ active_window: string | null; assembled_prompt: string | null } | null>(null);
    const [loadingPreview, setLoadingPreview] = useState(false);

    const learned = dictionary
        .filter(entry => entry.learned)
        .sort((a, b) => (b.learned!.at).localeCompare(a.learned!.at));

    const handleAddVocab = () => {
        const term = newVocabTerm.trim();
        if (!term || !addVocabWord) return;
        addVocabWord(term);
        setNewVocabTerm("");
    };

    const handleRefreshPreview = async () => {
        setLoadingPreview(true);
        try {
            const res = await invoke<{
                active_window: string | null;
                assembled_prompt: string | null;
                custom_vocab_count: number;
            }>("get_active_context_preview", {
                customVocab: customVocabulary,
                includeWindow: contextBiasEnabled,
            });
            setPreviewData(res);
        } catch (err) {
            log.error("Failed to load context preview:", err);
        } finally {
            setLoadingPreview(false);
        }
    };

    const handleAddDict = () => {
        const sl = newSoundsLike.trim();
        const co = newCorrect.trim();
        if (!sl || !co) return;
        addDictEntry({ soundsLike: sl, correct: co });
        setNewSoundsLike(""); setNewCorrect("");
    };

    const handleAddSnippet = () => {
        const trigger = newTrigger.trim();
        const expansion = newExpansion.trim();
        if (!trigger || !expansion) return;
        addSnippet({ trigger, expansion });
        setNewTrigger(""); setNewExpansion("");
    };

    return (
        <div className="text-tab">
            {loadError && (
                <div id="dictionary-load-error" className="setting-card" role="alert" data-testid="dictionary-load-error">
                    <p>{loadError}</p>
                    {onRetryLoad && <button id="text-tab-button-2" data-testid="text-tab-button-2" type="button" className="ghost-btn" onClick={onRetryLoad}>Retry loading dictionary</button>}
                </div>
            )}

            {/* ── Learned from edited dictations ──────────────────── */}
            <div className="vocab-header-row">
                <h3 className="settings-section-title" style={{ margin: 0 }}>Learned from your edits</h3>
                <span className="vocab-count-badge" data-testid="learned-count">
                    {learned.length} {learned.length === 1 ? "correction" : "corrections"}
                </span>
            </div>
            <div className="setting-card" id="learned-corrections" data-testid="learned-corrections">
                <p className="setting-card-desc">
                    When you fix a dictation and choose Remember, the fix is used in every later dictation, and a name
                    or uncommon word is added to your vocabulary. Everyday words like “there” or “its” are never learned.
                    Removing one here undoes both.
                </p>
                {learned.length === 0 ? (
                    <div className="dict-empty" data-testid="learned-empty">
                        <span className="dict-empty-icon"><IconBook size={28} /></span>
                        <span>Nothing learned yet. Open a dictation, fix a word, and choose Remember.</span>
                    </div>
                ) : (
                    <div className="dict-list">
                        {learned.map(entry => (
                            <div key={entry.id} className="dict-entry" data-testid={`learned-entry-${entry.id}`}>
                                <span className="dict-input dict-input--inline" title="Heard as">{entry.soundsLike}</span>
                                <span className="dict-arrow-sm">→</span>
                                <span className="dict-input dict-input--inline" title="Written as">{entry.correct}</span>
                                <span className="vocab-count-badge" title={new Date(entry.learned!.at).toLocaleString()}>
                                    {entry.learned!.vocabulary ? "Replacement + vocabulary" : "Replacement"}
                                </span>
                                <button
                                    type="button"
                                    data-testid={`learned-forget-${entry.id}`}
                                    className="dict-delete"
                                    onClick={() => (forgetLearned ?? removeDictEntry)(entry.id)}
                                    aria-label={`Forget ${entry.soundsLike} → ${entry.correct}`}
                                >
                                    <IconTrash size={14} />
                                </button>
                            </div>
                        ))}
                    </div>
                )}
            </div>

            {/* ── Custom Vocabulary & Context Jargon Injection ─────────── */}
            <div className="vocab-header-row" style={{ marginTop: "36px" }}>
                <h3 className="settings-section-title" style={{ margin: 0 }}>
                    Custom vocabulary
                </h3>
                <span className="vocab-count-badge">
                    {customVocabulary.length} {customVocabulary.length === 1 ? "term" : "terms"}
                </span>
            </div>

            <div className="setting-card">
                <p className="setting-card-desc">Helps the engine spell names, acronyms and jargon.</p>

                {/* Context Bias Toggle */}
                <div className="setting-row" style={{ padding: "8px 0 16px 0", borderBottom: "1px solid rgba(255,255,255,0.06)" }}>
                    <div className="setting-info">
                        <span className="setting-label">Use the focused app for context</span>
                    </div>
                    <label className="switch" htmlFor="context-bias-toggle">
                        <input
                            type="checkbox"
                            id="context-bias-toggle"
                            data-testid="context-bias-toggle"
                            aria-label="Toggle active app contextual biasing"
                            checked={contextBiasEnabled}
                            onChange={(e) => setContextBiasEnabled?.(e.target.checked)}
                        />
                        <span className="slider"></span>
                    </label>
                </div>

                {/* Add Term Input */}
                <div className="dict-add-row" style={{ marginTop: "16px" }}>
                    <div className="dict-field" style={{ flex: 1 }}>
                        <label className="dict-field-label" htmlFor="vocab-input-term">Add a term or name</label>
                        <input
                            type="text"
                            id="vocab-input-term"
                            data-testid="vocab-input-term"
                            className="dict-input"
                            placeholder="e.g. Taurscribe, Kubernetes, Athenaïs, useCallback"
                            aria-label="Technical term or name"
                            value={newVocabTerm}
                            onChange={(e) => setNewVocabTerm(e.target.value)}
                            onKeyDown={(e) => { if (e.key === "Enter") handleAddVocab(); }}
                        />
                    </div>
                    <button
                        type="button"
                        id="vocab-add-btn"
                        data-testid="vocab-add-btn"
                        className="ghost-btn ghost-btn--confirm"
                        onClick={handleAddVocab}
                        disabled={!newVocabTerm.trim()}
                        aria-label="Add custom vocabulary term"
                    >
                        Add
                    </button>
                </div>

                {/* Preset Packs */}
                <div className="vocab-presets-section">
                    <span className="vocab-presets-label">Presets</span>
                    <div className="vocab-presets-row">
                        <button
                            type="button"
                            id="vocab-preset-developer"
                            data-testid="vocab-preset-developer"
                            className="vocab-preset-btn"
                            onClick={() => addVocabPreset?.("developer")}
                            title="Add Developer keywords (TypeScript, Rust, Docker, etc.)"
                        >
                            + Developer
                        </button>
                        <button
                            type="button"
                            id="vocab-preset-medical"
                            data-testid="vocab-preset-medical"
                            className="vocab-preset-btn"
                            onClick={() => addVocabPreset?.("medical")}
                            title="Add Medical keywords (hypertension, tachycardia, etc.)"
                        >
                            + Medical
                        </button>
                        <button
                            type="button"
                            id="vocab-preset-legal"
                            data-testid="vocab-preset-legal"
                            className="vocab-preset-btn"
                            onClick={() => addVocabPreset?.("legal")}
                            title="Add Legal keywords (affidavit, indemnification, etc.)"
                        >
                            + Legal
                        </button>
                        {customVocabulary.length > 0 && (
                            <button
                                type="button"
                                id="vocab-clear-all"
                                data-testid="vocab-clear-all"
                                className="vocab-preset-btn vocab-preset-btn--clear"
                                onClick={() => clearVocab?.()}
                                title="Remove all custom vocabulary terms"
                            >
                                Clear All
                            </button>
                        )}
                    </div>
                </div>

                {/* Vocabulary Tags Cloud */}
                {customVocabulary.length === 0 ? (
                    <div className="dict-empty" style={{ padding: "16px 0" }}>
                        <span className="dict-empty-icon"><IconBolt size={24} /></span>
                        <span>No custom terms configured. Add terms or pick a domain preset above.</span>
                    </div>
                ) : (
                    <div className="vocab-tags-container">
                        {customVocabulary.map((word) => (
                            <span key={word} className="vocab-tag">
                                <span className="vocab-tag-text">{word}</span>
                                <button
                                    type="button"
                                    id={`vocab-remove-${word}`}
                                    data-testid={`vocab-remove-${word}`}
                                    className="vocab-tag-remove"
                                    onClick={() => removeVocabWord?.(word)}
                                    aria-label={`Remove term ${word}`}
                                    title="Remove term"
                                >
                                    <IconX size={12} />
                                </button>
                            </span>
                        ))}
                    </div>
                )}

                {/* Live Context Prompt Preview */}
                <div className="vocab-preview-container">
                    <div className="vocab-preview-header">
                        <span className="vocab-preview-title">Decoder prompt preview</span>
                        <button
                            type="button"
                            id="vocab-preview-refresh"
                            data-testid="vocab-preview-refresh"
                            className="vocab-preview-refresh-btn"
                            onClick={handleRefreshPreview}
                            disabled={loadingPreview}
                        >
                            {loadingPreview ? "Reading…" : "Show prompt"}
                        </button>
                    </div>
                    {previewData && (
                        <div className="vocab-preview-body">
                            <div className="vocab-preview-item">
                                <span className="vocab-preview-key">Active Window:</span>
                                <span className="vocab-preview-val">{previewData.active_window || "(none detected)"}</span>
                            </div>
                            <div className="vocab-preview-item">
                                <span className="vocab-preview-key">Whisper Initial Prompt:</span>
                                <span className="vocab-preview-prompt">
                                    {previewData.assembled_prompt ? `"${previewData.assembled_prompt}"` : "(none - vocabulary empty & context disabled)"}
                                </span>
                            </div>
                        </div>
                    )}
                </div>
            </div>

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

        </div>
    );
}
