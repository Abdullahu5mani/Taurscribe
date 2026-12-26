import { useRef, useState } from "react";
import type { useAppProfiles } from "../dictation/useAppProfiles";
import type { AppProfile, ProfileStyle } from "../dictation/appProfiles";
import { IconTrash } from "../shared/Icons";
import "../shared/LibraryTools.css";

export function AppProfilesSection({
  model,
}: {
  model: ReturnType<typeof useAppProfiles>;
}) {
  const [draft, setDraft] = useState<AppProfile[]>(model.profiles);
  const [busy, setBusy] = useState(false),
    [message, setMessage] = useState(""),
    [error, setError] = useState("");
  const guard = useRef(false);
  // Follow the saved list while rendering: an effect runs later, and would drop
  // a profile added in between.
  const [followed, setFollowed] = useState(model.profiles);
  if (followed !== model.profiles) {
    setFollowed(model.profiles);
    setDraft(model.profiles);
  }
  const update = (id: string, patch: Partial<AppProfile>) => {
    setDraft((rows) =>
      rows.map((row) => (row.id === id ? { ...row, ...patch } : row)),
    );
    setMessage("");
  };
  const add = (preset?: "Terminal" | "Mail") => {
    setMessage("");
    setDraft((rows) => [
      ...rows,
      {
        id: `profile-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`,
        name: preset ?? "New profile",
        pattern: preset ?? "",
        enabled: true,
        style:
          preset === "Terminal"
            ? "Original"
            : preset === "Mail"
              ? "Formatted"
              : "Default",
        vocabulary: [],
      },
    ]);
  };
  const save = async () => {
    if (guard.current) return;
    guard.current = true;
    setBusy(true);
    setError("");
    setMessage("");
    try {
      await model.save(draft);
      setMessage("Profiles saved. They apply to your next dictation.");
    } catch (e) {
      setError(String(e));
    } finally {
      guard.current = false;
      setBusy(false);
    }
  };
  const dirty = JSON.stringify(draft) !== JSON.stringify(model.profiles);
  const full = draft.length >= 50;
  const locked = busy || !model.loaded;
  return (
    <section className="profile-section" aria-labelledby="app-profiles-title">
      <h3 id="app-profiles-title" className="settings-section-title">
        App profiles
      </h3>
      <p className="setting-card-desc">
        Different cleanup and vocabulary per app. A profile applies when the
        app name or window title contains its text; the longest match wins.
        Cleanup styles need clean-up turned on.
      </p>
      {(error || model.error) && (
        <p
          className="library-error"
          id="profiles-error"
          data-testid="profiles-error"
          role="alert"
        >
          {error || model.error}
        </p>
      )}
      {message && (
        <p
          className="library-notice"
          id="profiles-status"
          data-testid="profiles-status"
          role="status"
        >
          {message}
        </p>
      )}
      {!model.loaded && model.error && (
        <button
          type="button"
          id="profile-retry"
          data-testid="profile-retry"
          className="vocab-preset-btn"
          onClick={model.retry}
        >
          Retry loading profiles
        </button>
      )}
      <form
        onSubmit={(e) => {
          e.preventDefault();
          void save();
        }}
      >
        {/* The box is there while profiles load, so the toolbar doesn't jump. */}
        {draft.length === 0 && (model.loaded || !model.error) && (
          <div className="profile-empty" aria-busy={!model.loaded}>
            {model.loaded ? "No profiles yet. Every app uses your global cleanup style." : "\u00a0"}
          </div>
        )}
        <div className="profile-list">
          {draft.map((profile) => (
            <fieldset
              className={`profile-card${profile.enabled ? "" : " profile-card--off"}`}
              key={profile.id}
              disabled={locked}
            >
              <legend className="library-sr-only">{profile.name || "Profile"}</legend>
              <header className="profile-card-header">
                <input
                  aria-label="Profile name"
                  id={`profile-name-${profile.id}`}
                  data-testid={`profile-name-${profile.id}`}
                  className="profile-name-input"
                  maxLength={60}
                  placeholder="Profile name"
                  value={profile.name}
                  onChange={(e) => update(profile.id, { name: e.target.value })}
                />
                <label
                  className="switch"
                  htmlFor={`profile-enabled-${profile.id}`}
                  title={profile.enabled ? "Enabled" : "Disabled"}
                >
                  <input
                    aria-label="Profile enabled"
                    id={`profile-enabled-${profile.id}`}
                    data-testid={`profile-enabled-${profile.id}`}
                    type="checkbox"
                    role="switch"
                    aria-checked={profile.enabled}
                    checked={profile.enabled}
                    onChange={(e) =>
                      update(profile.id, { enabled: e.target.checked })
                    }
                  />
                  <span className="slider round" />
                </label>
                <button
                  type="button"
                  id={`profile-remove-${profile.id}`}
                  data-testid={`profile-remove-${profile.id}`}
                  className="dict-delete"
                  title="Remove profile"
                  aria-label={`Remove ${profile.name} profile`}
                  onClick={() => {
                    setDraft((rows) =>
                      rows.filter((row) => row.id !== profile.id),
                    );
                    setMessage("");
                  }}
                >
                  <IconTrash size={14} />
                </button>
              </header>
              <div className="profile-fields">
                <label>
                  <span>When the app or title contains</span>
                  <input
                    id={`profile-pattern-${profile.id}`}
                    data-testid={`profile-pattern-${profile.id}`}
                    className="dict-input dict-input--inline"
                    maxLength={120}
                    value={profile.pattern}
                    placeholder="e.g. Visual Studio Code"
                    onChange={(e) =>
                      update(profile.id, { pattern: e.target.value })
                    }
                  />
                </label>
                <label>
                  <span>Cleanup</span>
                  <select
                    aria-label="Cleanup style"
                    id={`profile-style-${profile.id}`}
                    data-testid={`profile-style-${profile.id}`}
                    className="dict-input dict-input--inline"
                    value={profile.style}
                    onChange={(e) =>
                      update(profile.id, { style: e.target.value as ProfileStyle })
                    }
                  >
                    <option value="Default">Use global setting</option>
                    <option value="Original">Skip FlowScribe</option>
                    <option>Verbatim</option>
                    <option>Clean</option>
                    <option>Formatted</option>
                  </select>
                </label>
              </div>
              <label className="profile-vocab">
                <span>Vocabulary · one per line</span>
                <textarea
                  aria-label="Profile vocabulary"
                  id={`profile-vocabulary-${profile.id}`}
                  data-testid={`profile-vocabulary-${profile.id}`}
                  className="dict-input"
                  rows={2}
                  placeholder="Names, jargon, product terms…"
                  value={profile.vocabulary.join("\n")}
                  onChange={(e) =>
                    update(profile.id, { vocabulary: e.target.value.split("\n") })
                  }
                />
              </label>
            </fieldset>
          ))}
        </div>
        <div className="profile-toolbar">
          <button
            type="button"
            id="profile-add"
            data-testid="profile-add"
            className="vocab-preset-btn"
            disabled={locked || full}
            onClick={() => add()}
          >
            + Add profile
          </button>
          <button
            type="button"
            id="profile-preset-terminal"
            data-testid="profile-preset-terminal"
            className="vocab-preset-btn"
            disabled={locked || full}
            title="Terminal: keep dictation verbatim, skip FlowScribe"
            onClick={() => add("Terminal")}
          >
            Terminal preset
          </button>
          <button
            type="button"
            id="profile-preset-mail"
            data-testid="profile-preset-mail"
            className="vocab-preset-btn"
            disabled={locked || full}
            title="Mail: formatted cleanup"
            onClick={() => add("Mail")}
          >
            Mail preset
          </button>
          <span className="profile-toolbar-spacer" />
          {dirty && <span className="profile-dirty">Unsaved changes</span>}
          <button
            type="submit"
            id="profile-save"
            data-testid="profile-save"
            className="library-btn-primary"
            disabled={locked || !dirty}
          >
            {busy ? "Saving…" : "Save profiles"}
          </button>
        </div>
      </form>
    </section>
  );
}
