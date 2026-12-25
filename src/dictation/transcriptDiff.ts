export type DiffPart = { text: string; kind: "same" | "removed" | "added" };

/** Word/whitespace diff, with a bounded allocation for long imported transcripts. */
export function transcriptDiff(before: string, after: string): DiffPart[] {
  const a = before.match(/\s+|\S+/gu) ?? [],
    b = after.match(/\s+|\S+/gu) ?? [];
  let prefix = 0,
    suffix = 0;
  while (prefix < a.length && prefix < b.length && a[prefix] === b[prefix])
    prefix++;
  while (
    suffix < a.length - prefix &&
    suffix < b.length - prefix &&
    a[a.length - 1 - suffix] === b[b.length - 1 - suffix]
  )
    suffix++;
  const x = a.slice(prefix, a.length - suffix),
    y = b.slice(prefix, b.length - suffix);
  const out: DiffPart[] = [];
  const push = (text: string, kind: DiffPart["kind"]) => {
    if (!text) return;
    if (out[out.length - 1]?.kind === kind) out[out.length - 1].text += text;
    else out.push({ text, kind });
  };
  push(a.slice(0, prefix).join(""), "same");
  if ((x.length + 1) * (y.length + 1) > 250_000) {
    push(x.join(""), "removed");
    push(y.join(""), "added");
  } else {
    const width = y.length + 1,
      cells = new Uint32Array((x.length + 1) * width);
    for (let i = x.length - 1; i >= 0; i--)
      for (let j = y.length - 1; j >= 0; j--)
        cells[i * width + j] =
          x[i] === y[j]
            ? 1 + cells[(i + 1) * width + j + 1]
            : Math.max(cells[(i + 1) * width + j], cells[i * width + j + 1]);
    let i = 0,
      j = 0;
    while (i < x.length || j < y.length) {
      if (i < x.length && j < y.length && x[i] === y[j]) {
        push(x[i++], "same");
        j++;
      } else if (
        i < x.length &&
        (j === y.length ||
          cells[(i + 1) * width + j] >= cells[i * width + j + 1])
      )
        push(x[i++], "removed");
      else push(y[j++], "added");
    }
  }
  push(suffix ? a.slice(a.length - suffix).join("") : "", "same");
  return out;
}

export function correctionSuggestion(
  before: string,
  after: string,
): { soundsLike: string; correct: string } | null {
  const parts = transcriptDiff(before, after).filter(
    (part) => part.kind !== "same",
  );
  const soundsLike = parts
    .filter((p) => p.kind === "removed")
    .map((p) => p.text)
    .join(" ")
    .trim();
  const correct = parts
    .filter((p) => p.kind === "added")
    .map((p) => p.text)
    .join(" ")
    .trim();
  if (
    !soundsLike ||
    !correct ||
    soundsLike.length > 120 ||
    correct.length > 120 ||
    soundsLike === correct
  )
    return null;
  return { soundsLike, correct };
}
