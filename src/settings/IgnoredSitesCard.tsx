import { useEffect, useState } from 'react';
import { IconX } from '../shared/Icons';
import { loadIgnoredSites, onIgnoredSitesChange, saveIgnoredSites, siteOf } from '../meetings/ignoredSites';
import { log } from '../shared/log';

/** Settings → Meetings: websites whose microphone use is never a call. */
export function IgnoredSitesCard() {
    const [sites, setSites] = useState<string[]>([]);
    const [draft, setDraft] = useState('');
    const [error, setError] = useState<string | null>(null);

    useEffect(() => {
        let live = true;
        void loadIgnoredSites().then(list => { if (live) setSites(list); }).catch(() => {});
        const off = onIgnoredSitesChange(setSites);
        return () => { live = false; off(); };
    }, []);

    const save = async (next: string[]) => {
        try {
            setSites(await saveIgnoredSites(next));
            setError(null);
            return true;
        } catch (e) {
            log.error('Failed to save the ignored websites:', e);
            setError(`Couldn't save: ${e}`);
            return false;
        }
    };

    const add = async () => {
        const typed = draft.trim();
        if (!typed) return;
        const site = siteOf(typed.includes('://') ? typed : `https://${typed}`);
        if (!site) { setError(`"${typed}" isn't a website address, such as chatgpt.com.`); return; }
        if (sites.includes(site) || await save([...sites, site])) setDraft('');
    };

    return (
        <div className="setting-card" style={{ marginTop: '12px' }} data-testid="settings-ignored-sites">
            <div className="setting-card-header">
                <span className="setting-card-label">Ignored websites</span>
            </div>
            <p className="setting-card-desc">
                Using the microphone on these sites, like dictating into ChatGPT, is never taken for a call.
                Add one from the meeting banner, the menu bar, or a meeting's menu.
            </p>
            {sites.length > 0 && (
                <div className="vocab-tags-container" data-testid="settings-ignored-sites-list">
                    {sites.map(site => (
                        <span key={site} className="vocab-tag">
                            <span className="vocab-tag-text">{site}</span>
                            <button
                                type="button"
                                id={`ignored-site-remove-${site}`}
                                data-testid={`ignored-site-remove-${site}`}
                                className="vocab-tag-remove"
                                onClick={() => void save(sites.filter(s => s !== site))}
                                aria-label={`Detect calls on ${site} again`}
                                title="Detect calls on this site again"
                            >
                                <IconX size={12} />
                            </button>
                        </span>
                    ))}
                </div>
            )}
            <form onSubmit={e => { e.preventDefault(); void add(); }}>
                <input
                    id="ignored-site-input"
                    data-testid="ignored-site-input"
                    className="setting-text-input"
                    type="text"
                    placeholder="Add a website, e.g. chatgpt.com"
                    aria-label="Add a website to ignore"
                    value={draft}
                    spellCheck={false}
                    autoCapitalize="off"
                    onChange={e => { setDraft(e.target.value); setError(null); }}
                />
            </form>
            {error && <p id="ignored-site-error" className="setting-card-desc" role="alert" data-testid="ignored-site-error" style={{ color: 'var(--error)' }}>{error}</p>}
        </div>
    );
}
