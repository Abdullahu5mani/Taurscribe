import { useEffect, useRef, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { settingsStore } from "../../settings";
import { checkForUpdate, installUpdate, useUpdateStatus, type UpdateStatus } from "../../hooks/useUpdateStatus";

export const RELEASES_URL = "https://github.com/Abdullahu5mani/Taurscribe/releases/latest";

/** One line saying where the updater is. */
export function describeUpdate(status: UpdateStatus): string {
    switch (status.state) {
        case "idle": return "Taurscribe checks for updates a minute after it starts, then every six hours.";
        case "checking": return "Checking for updates…";
        case "up_to_date": return `Up to date (checked ${new Date(status.checked_at * 1000).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" })}).`;
        case "available": return `Version ${status.version} is available.`;
        case "downloading": return `Downloading ${status.version}${status.percent != null ? ` · ${status.percent}%` : "…"}`;
        case "ready": return status.installed
            ? `Version ${status.version} is installed. It starts the next time Taurscribe opens.`
            : `Version ${status.version} is downloaded. Restart to install it.`;
        case "error": return status.message;
        case "unsupported": return "This copy of Taurscribe can't update itself. Download the new version from the releases page.";
    }
}

/** Settings → About → Updates. */
export function UpdatesCard() {
    const status = useUpdateStatus();
    const [auto, setAuto] = useState(true);
    const [error, setError] = useState<string | null>(null);
    // One install at a time: a second press must not run the installer again.
    const [restarting, setRestarting] = useState(false);
    const restartingRef = useRef(false);

    useEffect(() => {
        settingsStore()
            .then(s => s.get<boolean>("auto_update"))
            .then(v => { if (typeof v === "boolean") setAuto(v); })
            .catch(() => {});
    }, []);

    // A newer updater state replaces a failed action's message.
    useEffect(() => { setError(null); }, [status]);

    const toggleAuto = async (on: boolean) => {
        setAuto(on);
        const store = await settingsStore();
        await store.set("auto_update", on);
        await store.save();
    };

    const busy = status.state === "checking" || status.state === "downloading";
    const run = async (action: () => Promise<unknown>) => {
        setError(null);
        try { await action(); } catch (e) { setError(String(e)); }
    };
    const restart = async () => {
        if (restartingRef.current) return;
        restartingRef.current = true;
        setRestarting(true);
        setError(null);
        try {
            await installUpdate();
        } catch (e) {
            setError(String(e));
            restartingRef.current = false;
            setRestarting(false);
        }
    };

    // Linux and portable Windows: no switch or check that would do nothing.
    if (status.state === "unsupported") {
        return (
            <div className="setting-card" style={{ marginTop: "12px" }} data-testid="updates-card">
                <div className="setting-card-header">
                    <div className="setting-card-label"><span>Updates</span></div>
                </div>
                <p className="setting-card-desc" data-testid="update-status-line">{error ?? describeUpdate(status)}</p>
                <div style={{ display: "flex", gap: 8 }}>
                    <button id="update-releases-btn" type="button" className="about-open-btn" data-testid="update-releases-btn"
                        onClick={() => { void run(() => openUrl(RELEASES_URL)); }}>Open releases page</button>
                </div>
            </div>
        );
    }

    return (
        <div className="setting-card" style={{ marginTop: "12px" }} data-testid="updates-card">
            <div className="setting-card-header">
                <div className="setting-card-label">
                    <span>Install updates automatically</span>
                </div>
                <label className="switch" htmlFor="auto-update-toggle">
                    <input id="auto-update-toggle" data-testid="auto-update-toggle" role="switch"
                        aria-checked={auto} aria-label="Install updates automatically" type="checkbox"
                        checked={auto} onChange={e => { void toggleAuto(e.target.checked); }} />
                    <span className="slider round" />
                </label>
            </div>
            <p className="setting-card-desc">
                New versions download in the background and are checked against Taurscribe's signing key
                before they install. Nothing installs while you're recording or a meeting is processing.
            </p>
            <p className="setting-card-desc" data-testid="update-status-line">{error ?? describeUpdate(status)}</p>
            <div style={{ display: "flex", gap: 8 }}>
                {status.state === "ready" ? (
                    <button id="update-install-btn" type="button" className="about-open-btn" data-testid="update-install-btn"
                        disabled={restarting} onClick={() => { void restart(); }}>Restart now</button>
                ) : (
                    <button id="update-check-btn" type="button" className="about-open-btn" data-testid="update-check-btn"
                        disabled={busy} onClick={() => { void run(checkForUpdate); }}>
                        {status.state === "available" ? `Download ${status.version}` : "Check now"}
                    </button>
                )}
            </div>
        </div>
    );
}
