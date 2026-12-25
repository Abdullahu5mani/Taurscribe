import { useEffect, useState } from "react";

/** How long things take to animate out (motion.css uses the same). */
export const EXIT_MS = 110;

/** True when the system asks for less motion; exits then happen at once. */
export const prefersReducedMotion = () =>
  typeof globalThis.matchMedia === "function" && globalThis.matchMedia("(prefers-reduced-motion: reduce)").matches;

/**
 * Keeps something mounted for `exitMs` after `show` turns false, so it can
 * animate out instead of vanishing. `leaving` is true during that time.
 */
export function usePresence(show: boolean, exitMs = EXIT_MS) {
  const [mounted, setMounted] = useState(show);
  const wait = prefersReducedMotion() ? 0 : exitMs;
  useEffect(() => {
    if (show) { setMounted(true); return; }
    if (!mounted) return;
    if (wait <= 0) { setMounted(false); return; }
    const timer = setTimeout(() => setMounted(false), wait);
    return () => clearTimeout(timer);
  }, [show, mounted, wait]);
  return { render: show || mounted, leaving: !show && mounted };
}
