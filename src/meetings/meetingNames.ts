/** A title that is really a file name: "80-2026-10-19-09-43-30", "Recording 12.m4a". */
export function looksLikeFileName(title: string) {
  const t = title.trim();
  if (!t) return true;
  if (/\.(mp3|m4a|wav|opus|webm|ogg|oga|flac|aac|mp4|mov|caf|aiff?)$/i.test(t)) return true;
  if (/^(new )?(recording|audio|track|voice( memo)?|meeting|call)[\s_-]*\d*$/i.test(t)) return true;
  // No spaces and built around a date or a long number.
  return !/\s/.test(t) && (/(19|20)\d{2}[-_.]?\d{2}[-_.]?\d{2}/.test(t) || /\d{6,}/.test(t));
}

const BROWSER_NAMES = "Google Chrome|Chromium|Microsoft Edge|Safari|Mozilla Firefox|Firefox|Brave|Arc|Opera|Vivaldi|Orion|Zen Browser";
/** " - Google Chrome", " — Mozilla Firefox", Edge's " - Personal - Microsoft Edge", Chrome's " - Google Chrome - Work". */
const BROWSER_SUFFIX = new RegExp(`\\s+[-–—|]\\s+(?:(?:Personal|Work|Default|Profile \\d+)\\s+[-–—]\\s+)?(?:${BROWSER_NAMES})(?:\\s+[-–—]\\s+[^-–—|]{1,24})?\\s*$`, "i");
/** Sites that put their own name first in a tab title ("ChatGPT - Microphone recording"). */
const KNOWN_SITES = new Set([
  "chatgpt", "claude", "gemini", "youtube", "gmail", "google meet", "meet", "zoom", "microsoft teams", "teams",
  "slack", "discord", "notion", "figma", "google docs", "google drive", "webex", "whereby", "jitsi meet",
  "linkedin", "github", "reddit", "x", "twitter", "loom", "miro", "outlook", "around", "gather",
]);

/**
 * How a meeting title is shown in lists: a browser tab's title without the
 * browser's name, and the site last ("Microphone recording · ChatGPT").
 * Display only: the stored title is never changed.
 */
export function displayMeetingTitle(title: string): string {
  // Edge puts a zero-width space inside "Microsoft\u200b Edge".
  let t = title.replace(/[\u200b-\u200d\ufeff]/g, "").trim();
  const stripped = t.replace(BROWSER_SUFFIX, "").trim();
  if (stripped) t = stripped;
  const parts = t.split(/\s+[-–—|]\s+/);
  if (parts.length === 2) {
    const [a, b] = parts.map(p => p.trim());
    const aSite = KNOWN_SITES.has(a.toLowerCase()), bSite = KNOWN_SITES.has(b.toLowerCase());
    if (aSite && !bSite && b) return `${b} · ${a}`;
    if (bSite && !aSite && a) return `${a} · ${b}`;
  }
  return t || title;
}
