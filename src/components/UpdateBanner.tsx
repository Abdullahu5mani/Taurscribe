import { useState } from "react";
import { installUpdate, useUpdateStatus } from "../hooks/useUpdateStatus";
import "./UpdateBanner.css";

/**
 * "Taurscribe 0.2.1 is ready" once an update has downloaded. On macOS it is
 * already installed and only waits for a restart; on Windows the installer
 * runs when you press the button.
 */
export function UpdateBanner() {
    const status = useUpdateStatus();
    const [dismissed, setDismissed] = useState<string | null>(null);
    const [error, setError] = useState<string | null>(null);
    const [restarting, setRestarting] = useState(false);

    if (status.state !== "ready" || dismissed === status.version) return null;

    const restart = async () => {
        setError(null);
        setRestarting(true);
        try {
            await installUpdate();
        } catch (e) {
            setError(String(e));
            setRestarting(false);
        }
    };

    return (
        <div id="update-banner" className="update-banner" role="status" data-testid="update-banner">
            <span className="update-banner-text">
                <strong>Taurscribe {status.version}</strong> is ready.{" "}
                {status.installed ? "It starts the next time Taurscribe opens." : "Restart to install it."}
                {error && <span className="update-banner-error"> {error}</span>}
            </span>
            <span className="update-banner-actions">
                <button id="update-restart-btn" type="button" className="update-banner-btn" data-testid="update-restart-btn"
                    disabled={restarting} onClick={() => { void restart(); }}>
                    {restarting ? "Restarting…" : "Restart now"}
                </button>
                <button id="update-later-btn" type="button" className="update-banner-later" data-testid="update-later-btn"
                    onClick={() => setDismissed(status.version)}>Later</button>
            </span>
        </div>
    );
}
