import { expect, test } from "bun:test";
import { isYouName, shownName } from "../../../src/meetings/myName";

test("your name replaces You only when you've set one", () => {
    expect(shownName("You", "Abdullah")).toBe("Abdullah");
    expect(shownName(" you ", "Abdullah")).toBe("Abdullah");
    expect(shownName("You", "")).toBe("You");
    expect(shownName("Grace", "Abdullah")).toBe("Grace");
    expect(isYouName("YOU")).toBe(true);
    expect(isYouName("Yousef")).toBe(false);
    expect(isYouName(null)).toBe(false);
});
