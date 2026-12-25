import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { IconBolt, IconX } from "../shared/Icons";
import { log } from "../shared/log";
import "./VocabularySection.css";

export function VocabularySection({
    customVocabulary, contextBiasEnabled, addVocabWord, removeVocabWord, addVocabPreset, clearVocab, setContextBiasEnabled,
}: {
    customVocabulary: string[];
    contextBiasEnabled: boolean;
    addVocabWord?: (word: string) => void;
    removeVocabWord?: (word: string) => void;
    addVocabPreset?: (category: "developer" | "medical" | "legal") => void;
    clearVocab?: () => void;
    setContextBiasEnabled?: (enabled: boolean) => void;
}) {
    const [newVocabTerm, setNewVocabTerm] = useState("");
    const [previewData, setPreviewData] = useState<{ active_window: string | null; assembled_prompt: string | null } | null>(null);
    const [loadingPreview, setLoadingPreview] = useState(false);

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

    return (
        <>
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
                                <span className="vocab-tag-text" title={word}>{word}</span>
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
        </>
    );
}
