import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";

export type MacPermission = "accessibility" | "input_monitoring";
const DISMISSED_KEY = "taurscribe.permissionBannerDismissed";

const readDismissed = () => {
  try { return sessionStorage.getItem(DISMISSED_KEY) === "1"; } catch { return false; }
};

/**
 * Accessibility (pasting into other apps) and Input Monitoring (the global
 * shortcut) on macOS.
 *
 * - Checks again on focus and every 2 s while something is missing, so a grant
 *   made in System Settings clears the banner without a click.
 * - "Allow" clears Taurscribe's own stale entry first. An unsigned rebuild is a
 *   new app to macOS, so Settings can show the switch on while this copy is
 *   still refused; after the reset the switch the user turns on is for this copy.
 * - Dismissing lasts for this launch instead of coming back on the next focus.
 */
export function useMacPermissions(isMac: boolean) {
  const [missing, setMissing] = useState<{ accessibility: boolean; input_monitoring: boolean }>({ accessibility: false, input_monitoring: false });
  const [dismissed, setDismissed] = useState(readDismissed);
  const [asked, setAsked] = useState<MacPermission[]>([]);
  const [busy, setBusy] = useState<MacPermission | null>(null);
  const alive = useRef(true);

  const refresh = useCallback(async () => {
    if (!isMac) { setMissing({ accessibility: false, input_monitoring: false }); return; }
    const [accessibility, inputMonitoring] = await Promise.all([
      invoke<boolean>("check_accessibility_permission").catch(() => true),
      invoke<boolean>("check_input_monitoring_permission").catch(() => true),
    ]);
    if (!alive.current) return;
    setMissing(old => old.accessibility === !accessibility && old.input_monitoring === !inputMonitoring
      ? old : { accessibility: !accessibility, input_monitoring: !inputMonitoring });
  }, [isMac]);

  useEffect(() => {
    alive.current = true;
    void refresh();
    const onFocus = () => { void refresh(); };
    window.addEventListener("focus", onFocus);
    return () => { alive.current = false; window.removeEventListener("focus", onFocus); };
  }, [refresh]);

  const anyMissing = missing.accessibility || missing.input_monitoring;
  // Only while the banner can be seen: dismissed or with the window hidden it
  // asked macOS every 2 s for the rest of the launch (audit F26). Focus checks
  // again, and the tray's own "needs permission" comes from the hotkey listener.
  useEffect(() => {
    if (!isMac || !anyMissing || dismissed) return;
    const timer = setInterval(() => {
      if (typeof document !== "undefined" && document.visibilityState === "hidden") return;
      void refresh();
    }, 2000);
    return () => clearInterval(timer);
  }, [isMac, anyMissing, dismissed, refresh]);

  const allow = useCallback(async (kind: MacPermission) => {
    setBusy(kind);
    try {
      const granted = await invoke<boolean>("reset_macos_permission", { kind }).catch(() => false);
      if (!alive.current) return;
      setAsked(old => old.includes(kind) ? old : [...old, kind]);
      if (granted) setMissing(old => ({ ...old, [kind]: false }));
    } finally {
      if (alive.current) setBusy(null);
    }
  }, []);

  const dismiss = useCallback(() => {
    try { sessionStorage.setItem(DISMISSED_KEY, "1"); } catch { /* private storage: dismiss for this render only */ }
    setDismissed(true);
  }, []);

  return {
    accessibilityMissing: missing.accessibility,
    inputMonitoringMissing: missing.input_monitoring,
    visible: isMac && anyMissing && !dismissed,
    dismissedForLaunch: dismissed,
    asked, busy, allow, dismiss, refresh,
  };
}
