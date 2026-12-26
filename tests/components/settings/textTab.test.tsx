import "../dom";
import { afterEach, expect, mock, test } from "bun:test";

const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({ ...realCore, invoke: async () => null }));
const { render, fireEvent, screen, cleanup } = await import("@testing-library/react");
afterEach(() => cleanup());
const { TextTab } = await import("../../../src/settings/TextTab");

const base = {
    addDictEntry: () => {}, updateDictEntry: () => {}, removeDictEntry: () => {},
    snippets: [], addSnippet: () => {}, updateSnippet: () => {}, removeSnippet: () => {},
};

test("learned corrections are listed newest first and Forget removes the one clicked", () => {
    const forgotten: string[] = [];
    const dictionary = [
        { id: "manual", soundsLike: "tor scribe", correct: "Taurscribe" },
        { id: "old", soundsLike: "Jinesh", correct: "Janesh", learned: { at: "2026-11-01T10:00:00Z", vocabulary: "Janesh" } },
        { id: "new", soundsLike: "dollars loads", correct: "downloads", learned: { at: "2026-11-10T10:00:00Z" } },
    ];
    render(<TextTab {...base} dictionary={dictionary} forgetLearned={(id) => forgotten.push(id)} />);
    const section = screen.getByTestId("learned-corrections");
    expect(screen.getByTestId("learned-count").textContent).toBe("2 corrections");
    const rows = section.querySelectorAll('[data-testid^="learned-entry-"]');
    expect([...rows].map((row) => row.getAttribute("data-testid"))).toEqual(["learned-entry-new", "learned-entry-old"]);
    expect(rows[1].textContent).toContain("Replacement + vocabulary");
    expect(rows[0].textContent).not.toContain("vocabulary");
    fireEvent.click(screen.getByTestId("learned-forget-old"));
    expect(forgotten).toEqual(["old"]);
});

test("with nothing learned the section explains how to teach it", () => {
    render(<TextTab {...base} dictionary={[{ id: "manual", soundsLike: "a b", correct: "AB" }]} />);
    expect(screen.getByTestId("learned-empty").textContent).toContain("choose Remember");
    // The empty message says it; no "0 corrections" beside the heading.
    expect(screen.queryByTestId("learned-count")).toBeNull();
});
