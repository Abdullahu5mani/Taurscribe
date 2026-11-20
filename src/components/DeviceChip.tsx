import type { CSSProperties } from "react";
import { originOf, useSyncDevices } from "../utils/syncDevices";
import { deviceColorVar } from "../utils/deviceColors";
import "../deviceColors.css";

/** A laptop for Macs, a monitor for everything else. */
function DeviceGlyph({ platform }: { platform: string }) {
    return platform === "macos" ? (
        <svg width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
            <rect x="4" y="5" width="16" height="11" rx="1.5" /><path d="M2 19h20" />
        </svg>
    ) : (
        <svg width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
            <rect x="3" y="4" width="18" height="12" rx="1.5" /><path d="M9 20h6M12 16v4" />
        </svg>
    );
}

/**
 * Which computer made a meeting or dictation, like the engine badge beside it.
 * Shown only while syncing is on; names and colors come from Settings › Sync.
 * The colored dot tells computers apart at a glance, even when a long name
 * is cut short.
 */
export function DeviceChip({ origin, className = "feed-badge", plain = false }: {
    origin: string | null | undefined;
    className?: string;
    /** Just the name, as a line of metadata (no glyph). */
    plain?: boolean;
}) {
    const devices = useSyncDevices();
    const o = originOf(origin, devices);
    if (!o) return null;
    return (
        <span className={`${className} device-chip${o.here ? " device-chip--here" : ""}`} data-testid="device-chip"
            title={o.here ? `Made on this computer (${o.name})` : `Made on ${o.name}`}>
            <i className="device-dot" aria-hidden="true" style={{ "--dot": deviceColorVar(o.color) } as CSSProperties} />
            {!plain && <DeviceGlyph platform={o.platform} />}
            <span className="device-chip-name">{o.name}</span>
        </span>
    );
}
