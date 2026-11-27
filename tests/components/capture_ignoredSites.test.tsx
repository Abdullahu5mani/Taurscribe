// Ignored websites: the Settings → Meetings list and a saved meeting's menu item.
import "./dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { backend, installBackend } from "./backend";

await installBackend();
const { render, fireEvent, screen, cleanup, act } = await import("@testing-library/react");
const { IgnoredSitesCard } = await import("../../src/components/settings/IgnoredSitesCard");
const { MeetingMenu } = await import("../../src/components/MeetingMenu");
const { MEETING_KEYS } = await import("../../src/components/settings/types");

beforeEach(() => {
    backend.reset();
    backend.handlers.set("set_ignored_meeting_sites", ({ sites }: { sites: string[] }) => sites);
});
afterEach(() => cleanup());

const flush = () => act(async () => { for (let i = 0; i < 20; i++) await Promise.resolve(); });
const shown = () => [...document.querySelectorAll("[data-testid=settings-ignored-sites-list] .vocab-tag-text")].map(e => e.textContent);

test("Settings lists the ignored websites; one can be removed, and a typed address is added as its site", async () => {
    backend.settings[MEETING_KEYS.ignoredSites] = ["chatgpt.com", "claude.ai"];
    render(<IgnoredSitesCard />);
    await flush();
    expect(shown()).toEqual(["chatgpt.com", "claude.ai"]);

    fireEvent.click(screen.getByTestId("ignored-site-remove-chatgpt.com"));
    await flush();
    expect(shown()).toEqual(["claude.ai"]);
    expect(backend.settings[MEETING_KEYS.ignoredSites]).toEqual(["claude.ai"]);

    const input = screen.getByTestId("ignored-site-input") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "https://www.Gemini.google.com/app" } });
    fireEvent.submit(input.form!);
    await flush();
    expect(shown()).toEqual(["claude.ai", "gemini.google.com"]);
    expect(backend.called("set_ignored_meeting_sites").at(-1)?.args).toEqual({ sites: ["claude.ai", "gemini.google.com"] });
    expect(input.value).toBe("");
});

test("something that isn't a website is refused with a reason", async () => {
    render(<IgnoredSitesCard />);
    await flush();
    const input = screen.getByTestId("ignored-site-input") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "not a site" } });
    fireEvent.submit(input.form!);
    await flush();
    expect(screen.getByTestId("ignored-site-error").textContent).toContain("isn't a website address");
    expect(backend.called("set_ignored_meeting_sites")).toHaveLength(0);
});

test("a meeting from an unrecognised website offers to stop recording that site, or to record it again", () => {
    const actions: string[] = [];
    const menu = (site: string | null, siteIgnored: boolean) => (
        <MeetingMenu variant="detail" page="main" onPage={() => {}} hasAudio hasLink hasSummary fileManager="Finder"
            run={act => () => act()} site={site} siteIgnored={siteIgnored}
            on={{ copyTranscript() {}, copySummary() {}, copyLink() {}, exportAs() {}, rename() {}, reveal() {}, remove() {}, ignoreSite: () => actions.push("ignore") }} />
    );
    const view = render(menu("chatgpt.com", false));
    const item = screen.getByTestId("meetings-menu-ignore-site");
    expect(item.textContent).toBe("Don't record meetings from chatgpt.com");
    fireEvent.click(item);
    expect(actions).toEqual(["ignore"]);
    view.rerender(menu("chatgpt.com", true));
    expect(screen.getByTestId("meetings-menu-ignore-site").textContent).toBe("Record meetings from chatgpt.com again");
    view.rerender(menu(null, false));
    expect(screen.queryByTestId("meetings-menu-ignore-site")).toBeNull();
});

test("a backend that answers without the list still saves and shows the cleaned-up sites", async () => {
    backend.handlers.set("set_ignored_meeting_sites", () => null);
    render(<IgnoredSitesCard />);
    await flush();
    const input = screen.getByTestId("ignored-site-input") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "WWW.ChatGPT.com/c/1" } });
    fireEvent.submit(input.form!);
    await flush();
    expect(shown()).toEqual(["chatgpt.com"]);
    expect(backend.settings[MEETING_KEYS.ignoredSites]).toEqual(["chatgpt.com"]);
});
