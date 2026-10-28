/** A title that is really a file name: "80-2026-10-19-09-43-30", "Recording 12.m4a". */
export function looksLikeFileName(title: string) {
  const t = title.trim();
  if (!t) return true;
  if (/\.(mp3|m4a|wav|opus|webm|ogg|oga|flac|aac|mp4|mov|caf|aiff?)$/i.test(t)) return true;
  if (/^(new )?(recording|audio|track|voice( memo)?|meeting|call)[\s_-]*\d*$/i.test(t)) return true;
  // No spaces and built around a date or a long number.
  return !/\s/.test(t) && (/(19|20)\d{2}[-_.]?\d{2}[-_.]?\d{2}/.test(t) || /\d{6,}/.test(t));
}
