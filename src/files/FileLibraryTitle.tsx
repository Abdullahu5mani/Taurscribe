import { useEffect, useState } from "react";

/**
 * A file's title in the library. Renaming (started from the ⋯ menu) edits it in
 * place; once renamed, the original file name is shown under it so the source
 * stays recognisable. The full path lives under Details.
 */
export function FileLibraryTitle({ title, originalName, editing, onEditingChange, onRename }: {
    title: string; originalName: string; editing: boolean;
    onEditingChange: (editing: boolean) => void;
    onRename: (title: string) => Promise<void>;
}) {
    const [draft, setDraft] = useState(title);
    const [saving, setSaving] = useState(false);
    const [error, setError] = useState("");
    useEffect(() => {
        if (!editing) { setDraft(title); setError(""); }
    }, [editing, title]);
    const renamed = title !== originalName.replace(/\.[^.\\/]+$/, "");
    if (!editing) {
        return <div className="file-library-title">
            <h2 title={originalName}>{title}</h2>
            {renamed && <p className="file-library-original">{`from ${originalName}`}</p>}
        </div>;
    }
    return <form className="file-title-editor" onSubmit={async event => {
        event.preventDefault();
        if (saving || !draft.trim()) return;
        setSaving(true); setError("");
        try { await onRename(draft.trim()); onEditingChange(false); }
        catch (e) { setError(`Could not rename: ${String(e)}`); }
        finally { setSaving(false); }
    }}>
        <input id="file-library-title-input" data-testid="file-library-title-input" aria-label="Title" autoFocus maxLength={200}
            value={draft} disabled={saving} onChange={e => setDraft(e.target.value)} onFocus={e => e.currentTarget.select()}
            onKeyDown={e => { if (e.key === "Escape" && !saving) { e.preventDefault(); onEditingChange(false); } }} />
        <button id="file-library-title-button-1" data-testid="file-library-title-button-1" type="submit" className="files-btn" disabled={saving || !draft.trim()}>{saving ? "Saving…" : "Save"}</button>
        <button id="file-library-title-button-2" data-testid="file-library-title-button-2" type="button" className="files-btn" disabled={saving} onClick={() => onEditingChange(false)}>Cancel</button>
        {error && <p id="file-library-title-p-3" data-testid="file-library-title-p-3" className="file-card-error" role="alert">{error}</p>}
    </form>;
}
