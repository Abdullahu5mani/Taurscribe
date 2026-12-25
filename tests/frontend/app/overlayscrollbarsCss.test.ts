import { expect, test } from "bun:test";
import { readFileSync } from "fs";
import { join } from "path";
import { dropSubtreeRestyleSelector } from "../../../scripts/overlayscrollbars-css";

const root = join(import.meta.dir, "../../..");
const css = readFileSync(join(root, "node_modules/overlayscrollbars/styles/overlayscrollbars.css"), "utf8");

// Selectors that pair the viewport attribute OverlayScrollbars rewrites on
// every resize with a combinator and a bare `*`: each attribute change then
// restyles the whole scroll area (the Meetings transcript, the Mic feed).
const subtreeSelectors = (text: string) => text
  .replace(/\/\*[\s\S]*?\*\//g, "")
  .split(/[{}]/)
  .filter((_, i) => i % 2 === 0)
  .flatMap(list => list.split(","))
  .map(s => s.trim())
  .filter(s => /\[data-overlayscrollbars-viewport[^\]]*\][^,]*[>\s+~]\s*\*/.test(s));

test("the installed OverlayScrollbars stylesheet still has the selector the build drops", () => {
  // If this fails after an upgrade, check whether the new version restyles
  // the subtree some other way and update scripts/overlayscrollbars-css.ts.
  expect(subtreeSelectors(css).length).toBeGreaterThan(0);
  expect(dropSubtreeRestyleSelector(css).removed).toBe(1);
});

test("the stylesheet the app ships has no whole-subtree viewport selector", () => {
  const { code } = dropSubtreeRestyleSelector(css);
  expect(subtreeSelectors(code)).toEqual([]);
});

test("only that selector is dropped: its ::before and ::after siblings keep their rule", () => {
  const { code } = dropSubtreeRestyleSelector(css);
  expect(code).toContain("[data-overlayscrollbars-viewport~=noContent]:not(#osFakeId)::before,\n[data-overlayscrollbars-viewport~=noContent]:not(#osFakeId)::after {");
  expect(css.length - code.length).toBeLessThan(90);
  expect(code.split("{").length).toBe(css.split("{").length);
});

test("text without the selector passes through unchanged", () => {
  expect(dropSubtreeRestyleSelector(".a > * { color: red }")).toEqual({ code: ".a > * { color: red }", removed: 0 });
});
