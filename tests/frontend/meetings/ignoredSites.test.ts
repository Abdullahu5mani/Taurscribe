import { expect, test } from "bun:test";
import { ignorableSite, isOnSite, siteOf } from "../../../src/meetings/ignoredSites";

test("a site is the bare lowercase host of an http(s) address", () => {
    expect(siteOf("https://chatgpt.com/")).toBe("chatgpt.com");
    expect(siteOf("https://WWW.ChatGPT.com:443/c/abc?x=1")).toBe("chatgpt.com");
    expect(siteOf("http://user@claude.ai#frag")).toBe("claude.ai");
    expect(siteOf("https://gemini.google.com/app")).toBe("gemini.google.com");
    expect(siteOf("")).toBeNull();
    expect(siteOf(null)).toBeNull();
    expect(siteOf("zoommtg://zoom.us/join")).toBeNull();
    expect(siteOf("file:///Users/me/a.html")).toBeNull();
    expect(siteOf("https:///nohost")).toBeNull();
});

test("subdomains of an ignored site match, lookalikes don't", () => {
    expect(isOnSite(["chatgpt.com"], "https://chatgpt.com/")).toBe(true);
    expect(isOnSite(["chatgpt.com"], "https://voice.chatgpt.com/x")).toBe(true);
    expect(isOnSite(["chatgpt.com"], "https://notchatgpt.com/")).toBe(false);
    expect(isOnSite(["chatgpt.com"], "https://chatgpt.com.evil.io/")).toBe(false);
    expect(isOnSite([], "https://chatgpt.com/")).toBe(false);
});

test("only calls the detector didn't recognise can be ignored", () => {
    expect(ignorableSite({ url: "https://chatgpt.com/", platform: "browser" })).toBe("chatgpt.com");
    expect(ignorableSite({ url: "https://meet.google.com/abc-defg-hij", platform: "meet" })).toBeNull();
    expect(ignorableSite({ url: "", platform: "browser" })).toBeNull();
    expect(ignorableSite(null)).toBeNull();
});
