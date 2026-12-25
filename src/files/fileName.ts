/** `name` with the characters no file name may hold taken out. A "/" in a title
 *  would otherwise make the save dialog look for a folder of that name. */
export function safeFileName(name: string, fallback: string): string {
  // Control characters are invalid in file names, so matching them is the point.
  // eslint-disable-next-line no-control-regex
  return name.replace(/[\\/:*?"<>|\u0000-\u001f]+/g, " ").replace(/\s+/g, " ").trim() || fallback;
}
