export type MeetingShortcut = "toggle" | "back" | "forward" | "rename";

type KeyLike = { key: string; metaKey?: boolean; ctrlKey?: boolean; altKey?: boolean; repeat?: boolean; target?: unknown };

/**
 * Meeting keys: Space or K play/pause, J back 10 s, L forward 10 s, E rename.
 * Ignored while typing, with a modifier held, or inside a dialog or menu.
 */
export function meetingShortcut(e: KeyLike): MeetingShortcut | null {
  if (e.metaKey || e.ctrlKey || e.altKey) return null;
  const el = e.target as { tagName?: string; isContentEditable?: boolean; closest?: (s: string) => unknown } | null;
  const tag = el?.tagName?.toUpperCase();
  if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || el?.isContentEditable) return null;
  if (el?.closest?.('[role="dialog"],[role="menu"],[role="listbox"]')) return null;
  // Space on a focused button activates that button instead.
  if (e.key === " " && (tag === "BUTTON" || tag === "A")) return null;
  switch (e.key) {
    case " ": case "k": case "K": return e.repeat ? null : "toggle";
    case "j": case "J": return "back";
    case "l": case "L": return "forward";
    case "e": case "E": return e.repeat ? null : "rename";
    default: return null;
  }
}

/** Keys closer together than this are someone typing words, not pressing a shortcut. */
export const TYPING_GAP_MS = 700;

/**
 * Wraps meetingShortcut so a key that comes straight after another character key
 * is not a shortcut. Typing "white label" with nothing focused would otherwise
 * hit E, select the whole title, and replace it with the rest of the words.
 */
export function createMeetingShortcutReader(now: () => number = () => Date.now()) {
  let lastCharAt = -Infinity;
  return (e: KeyLike): MeetingShortcut | null => {
    const t = now();
    const isChar = e.key.length === 1 && !e.metaKey && !e.ctrlKey && !e.altKey;
    const typing = isChar && !e.repeat && t - lastCharAt < TYPING_GAP_MS;
    if (isChar && !e.repeat) lastCharAt = t;
    return typing ? null : meetingShortcut(e);
  };
}
