import type { DictEntry, SnippetEntry } from "../dictation/usePersonalization";
import { IconBook, IconTrash } from "../shared/Icons";
import { VocabularySection } from "./VocabularySection";
import { DictionarySection } from "./DictionarySection";
import { SnippetsSection } from "./SnippetsSection";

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
    const learned = dictionary
        .filter(entry => entry.learned)
        .sort((a, b) => (b.learned!.at).localeCompare(a.learned!.at));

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
                {learned.length > 0 && (
                    <span className="vocab-count-badge" data-testid="learned-count">
                        {learned.length} {learned.length === 1 ? "correction" : "corrections"}
                    </span>
                )}
            </div>
            <div className="setting-card" id="learned-corrections" data-testid="learned-corrections">
                <p className="setting-card-desc">
                    A fix you choose Remember for is used in every later dictation, and a name or uncommon word also
                    joins your vocabulary. Everyday words like “its” are never learned. Removing one undoes both.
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
                                <button id={`learned-forget-${entry.id}`}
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

            <VocabularySection
                customVocabulary={customVocabulary} contextBiasEnabled={contextBiasEnabled}
                addVocabWord={addVocabWord} removeVocabWord={removeVocabWord} addVocabPreset={addVocabPreset}
                clearVocab={clearVocab} setContextBiasEnabled={setContextBiasEnabled}
            />
            <DictionarySection dictionary={dictionary} addDictEntry={addDictEntry} updateDictEntry={updateDictEntry} removeDictEntry={removeDictEntry} />
            <SnippetsSection snippets={snippets} addSnippet={addSnippet} updateSnippet={updateSnippet} removeSnippet={removeSnippet} />

        </div>
    );
}
