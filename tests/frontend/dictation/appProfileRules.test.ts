// App profile matching and validation rules (src/dictation/appProfiles.ts) not
// covered by libraryFeatures.test.ts: ties, window-title matches and limits.
import { expect, test } from "bun:test";
import { matchAppProfile, validateProfiles, type AppProfile } from "../../../src/dictation/appProfiles";

const p = (over: Partial<AppProfile>): AppProfile => ({
    id: "id", name: "Name", pattern: "Code", enabled: true, style: "Default", vocabulary: [], ...over,
});

test("a pattern matches anywhere in the app name or window title, ignoring case", () => {
    const profiles = [p({ id: "slack", pattern: "slack" })];
    expect(matchAppProfile(profiles, "Slack — #general")?.id).toBe("slack");
    expect(matchAppProfile(profiles, "Chrome — Slack | Taurscribe team")?.id).toBe("slack");
    expect(matchAppProfile(profiles, "Messages")).toBeNull();
    expect(matchAppProfile(profiles, "   ")).toBeNull();
});

test("the longest match wins; equal lengths keep the saved order", () => {
    const profiles = [
        p({ id: "code", pattern: "Code" }),
        p({ id: "vscode", pattern: "Visual Studio Code" }),
        p({ id: "term", pattern: "Term" }),
        p({ id: "mail", pattern: "Mail" }),
    ];
    expect(matchAppProfile(profiles, "main.rs — Visual Studio Code")?.id).toBe("vscode");
    // "Term" and "Mail" are both four letters: the earlier one wins.
    expect(matchAppProfile(profiles, "Terminal — Mail log")?.id).toBe("term");
    expect(matchAppProfile([...profiles].reverse(), "Terminal — Mail log")?.id).toBe("mail");
});

test("up to 50 profiles are accepted, 51 are not", () => {
    const many = (n: number) => Array.from({ length: n }, (_, i) => p({ id: `p${i}` }));
    expect(validateProfiles(many(50))).toHaveLength(50);
    expect(() => validateProfiles(many(51))).toThrow("Use up to 50 app profiles.");
});

test("every cleanup style is accepted, and names and patterns are bounded", () => {
    for (const style of ["Default", "Original", "Verbatim", "Clean", "Formatted"] as const)
        expect(validateProfiles([p({ style })])[0].style).toBe(style);
    expect(() => validateProfiles([p({ name: "n".repeat(61) })])).toThrow("1–60 characters");
    expect(() => validateProfiles([p({ name: "   " })])).toThrow("1–60 characters");
    expect(() => validateProfiles([p({ pattern: " a " })])).toThrow("at least two characters");
    expect(() => validateProfiles([p({ pattern: "x".repeat(121) })])).toThrow();
    expect(() => validateProfiles([p({ vocabulary: Array(201).fill("w") })])).toThrow("up to 200");
    expect(() => validateProfiles([p({ enabled: "yes" as any })])).toThrow("Invalid profile settings.");
});
