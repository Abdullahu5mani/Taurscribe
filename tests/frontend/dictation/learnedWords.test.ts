import { expect, test } from "bun:test";
import { checkLearnable, wordsUsed } from "../../../src/dictation/learnedWords";
import { OverlayPill } from "../../../src/OverlayApp";

test("names and misheard phrases are learnable; the name joins the vocabulary", () => {
    expect(checkLearnable("Jinesh", "Janesh")).toEqual({ ok: true, vocabulary: "Janesh" });
    expect(checkLearnable("tmu", "TMU")).toEqual({ ok: true, vocabulary: "TMU" });
    expect(checkLearnable("dollars loads", "downloads")).toEqual({ ok: true, vocabulary: null });
    expect(checkLearnable("super base", "Supabase")).toEqual({ ok: true, vocabulary: "Supabase" });
});

test("everyday words, numbers and rewrites are never learned", () => {
    for (const [heard, correct] of [["there", "their"], ["its", "it's"], ["to", "too"], ["Their", "There"], ["of the", "off the"]]) {
        const result = checkLearnable(heard, correct);
        expect(result.ok).toBe(false);
        if (!result.ok) expect(result.reason).toContain("everyday word");
    }
    expect(checkLearnable("2", "two").ok).toBe(false);
    expect(checkLearnable("we can go there tomorrow morning", "let us meet at noon").ok).toBe(false);
    expect(checkLearnable("same", "same").ok).toBe(false);
});

test("only names, acronyms and codes join the vocabulary", () => {
    expect(checkLearnable("Jinesh", "Jordan")).toEqual({ ok: true, vocabulary: "Jordan" });
    expect(checkLearnable("groseries", "groceries")).toEqual({ ok: true, vocabulary: null });
    expect(checkLearnable("gpt for", "GPT-4")).toEqual({ ok: true, vocabulary: "GPT-4" });
    expect(checkLearnable("wont", "want")).toEqual({ ok: true, vocabulary: null });
});

test("words used: replacements that fired, then vocabulary terms in the final text", () => {
    const dictionary = [{ soundsLike: "Jinesh", correct: "Janesh" }, { soundsLike: "tori", correct: "Tauri" }];
    expect(wordsUsed("ask jinesh about it", "Ask Janesh about it, TMU too.", dictionary, ["TMU", "Janesh", "Kubernetes"]))
        .toEqual(["Janesh", "TMU"]);
    // A replacement whose output grammar correction removed is not claimed.
    expect(wordsUsed("ask jinesh", "Ask him.", dictionary, [])).toEqual([]);
    // Whole words only: "API" is not found inside "rapid".
    expect(wordsUsed("rapid", "rapid", [], ["API"])).toEqual([]);
    expect(wordsUsed("a b c d e", "A B C D E", [], ["a", "b", "c", "d", "e"])).toHaveLength(4);
});

const nodes = (root: any): any[] => !root || typeof root !== "object" ? [] : Array.isArray(root) ? root.flatMap(nodes) : [root, ...nodes(root.props?.children)];
const byId = (root: any, id: string) => nodes(root).find(n => n.props?.["data-testid"] === id);

test("the overlay names the words a pasted dictation used, and only when pasted", () => {
    const done = OverlayPill({ phase: "done", elapsedMs: 0, latencyMs: 420, levels: [], words: ["Janesh", "TMU"] });
    expect(byId(done, "overlay-words").props.children).toBe("Janesh, TMU");
    // The latency gives way to the words; it stays in the accessible status.
    expect(byId(done, "overlay-time-label").props.children).toBe("");
    expect(byId(done, "overlay-label").props.title).toBe("Used your words: Janesh, TMU");
    expect(byId(done, "overlay-time-label").props["aria-label"]).toContain("Used your words: Janesh, TMU");
    const plain = OverlayPill({ phase: "done", elapsedMs: 0, latencyMs: 420, levels: [] });
    expect(byId(plain, "overlay-words")).toBeUndefined();
    // Done shows just "Pasted": no latency on the pill, only in the accessible status.
    expect(byId(plain, "overlay-time-label").props.children).toBe("");
    expect(byId(plain, "overlay-time-label").props["aria-label"]).toContain("Transcription finished in 420ms");
    const busy = OverlayPill({ phase: "transcribing", elapsedMs: 0, latencyMs: null, levels: [], words: ["Janesh"] });
    expect(byId(busy, "overlay-words")).toBeUndefined();
});
