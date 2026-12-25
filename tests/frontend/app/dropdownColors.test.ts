// Windows draws a dropdown's list with the page's own colours: a list that is
// always black hides light mode's dark text.
import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";

test("dropdown lists follow the theme", () => {
    for (const file of ["src/App.css", "src/settings/SettingsModal.css"]) {
        const css = readFileSync(`${import.meta.dir}/../../../${file}`, "utf8").replace(/\/\*[\s\S]*?\*\//g, "");
        const lists = [...css.matchAll(/ option\s*\{([^}]*)\}/g)].map((m) => m[1]);
        expect(lists.length).toBeGreaterThan(0);
        for (const rule of lists) expect(rule).not.toContain("--black");
    }
});
