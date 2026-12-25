import { expect, test } from "bun:test";
import { captureFeedAnchor, restoreFeedAnchor } from "../../../src/dictation/feedScrollAnchor";

function scene(scrollTop = 200) {
    const viewport = { parentElement: null, scrollTop, getBoundingClientRect: () => ({ top: 0 }) };
    const offsets = [0, 220, 440];
    const articles = offsets.map((_, i) => ({ id: `transcript-card-${i}`, getBoundingClientRect: () => ({ top: offsets[i] - viewport.scrollTop, bottom: offsets[i] + 100 - viewport.scrollTop }) }));
    const root = { parentElement: viewport, querySelectorAll: () => articles } as unknown as HTMLElement;
    return { viewport, offsets, articles, root };
}
test("inserting a transcript keeps the passage being read at the same screen position", () => {
    const s = scene(); const anchor = captureFeedAnchor(s.root);
    s.offsets.forEach((value, index) => s.offsets[index] = value + 120);
    restoreFeedAnchor(s.root, anchor);
    expect(s.viewport.scrollTop).toBe(320);
    expect(s.articles[1].getBoundingClientRect().top).toBe(20);
});
test("browser scroll anchoring is not applied a second time", () => {
    const s = scene(); const anchor = captureFeedAnchor(s.root);
    s.offsets.forEach((value, index) => s.offsets[index] = value + 120);
    s.viewport.scrollTop += 120;
    restoreFeedAnchor(s.root, anchor);
    expect(s.viewport.scrollTop).toBe(320);
});
test("the top of the feed remains at the top for new dictations", () => {
    const s = scene(0);
    expect(captureFeedAnchor(s.root)).toBeNull();
    restoreFeedAnchor(s.root, null);
    expect(s.viewport.scrollTop).toBe(0);
});
