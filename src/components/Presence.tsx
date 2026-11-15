import { createContext, useContext, useRef, type ReactNode } from "react";
import { EXIT_MS, usePresence } from "../hooks/usePresence";

const Leaving = createContext(false);

/** Inside a <Presence>: true while it plays its way out. */
export const useLeaving = () => useContext(Leaving);

/**
 * Keeps the last thing shown on screen for a moment after `show` turns false,
 * so a dialog or panel can animate out (it reads useLeaving() and adds
 * `is-leaving`; motion.css does the rest) instead of vanishing.
 */
export function Presence({ show, exitMs = EXIT_MS, children }: { show: boolean; exitMs?: number; children: ReactNode }) {
  const { render, leaving } = usePresence(show, exitMs);
  const last = useRef<ReactNode>(children);
  if (show) last.current = children;
  if (!render) return null;
  return <Leaving.Provider value={leaving}>{show ? children : last.current}</Leaving.Provider>;
}

/** `is-leaving` while a <Presence> plays out, for a component's root class. */
export const leavingClass = (leaving: boolean) => (leaving ? " is-leaving" : "");
