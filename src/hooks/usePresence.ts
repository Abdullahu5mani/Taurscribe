import { useEffect, useState } from "react";

/**
 * Keeps something mounted for `exitMs` after `show` turns false, so it can
 * animate out instead of vanishing. `leaving` is true during that time.
 */
export function usePresence(show: boolean, exitMs = 200) {
  const [mounted, setMounted] = useState(show);
  useEffect(() => {
    if (show) { setMounted(true); return; }
    if (!mounted) return;
    const timer = setTimeout(() => setMounted(false), exitMs);
    return () => clearTimeout(timer);
  }, [show, mounted, exitMs]);
  return { render: show || mounted, leaving: !show && mounted };
}
