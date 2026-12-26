// Settings › App profiles with the real useAppProfiles hook over the fake
// settings.json: presets, the 50-profile limit, saving, and invalid saved data.
import "../dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { backend, installBackend } from "../backend";

await installBackend();
const { render, fireEvent, screen, cleanup, waitFor } = await import("@testing-library/react");
const { AppProfilesSection } = await import("../../../src/settings/AppProfilesSection");
const { useAppProfiles } = await import("../../../src/dictation/useAppProfiles");

function Profiles() {
    return <AppProfilesSection model={useAppProfiles()} />;
}
const profile = (i: number) => ({
    id: `p${i}`, name: `Profile ${i}`, pattern: `App ${i}`, enabled: true, style: "Default", vocabulary: [],
});
const cards = (container: HTMLElement) => [...container.querySelectorAll("fieldset.profile-card")] as HTMLFieldSetElement[];

beforeEach(() => backend.reset());
afterEach(() => cleanup());

test("the Terminal preset skips FlowScribe and the Mail preset formats; Save stores both", async () => {
    const { container } = render(<Profiles />);
    await waitFor(() => expect(screen.getByText(/No profiles yet/)).toBeDefined());
    fireEvent.click(screen.getByTestId("profile-preset-terminal"));
    fireEvent.click(screen.getByTestId("profile-preset-mail"));
    expect(screen.getByText("Unsaved changes")).toBeDefined();
    const [terminal, mail] = cards(container);
    expect((terminal.querySelector("select") as HTMLSelectElement).value).toBe("Original");
    expect((terminal.querySelector("[id^=profile-pattern-]") as HTMLInputElement).value).toBe("Terminal");
    expect((mail.querySelector("select") as HTMLSelectElement).value).toBe("Formatted");
    expect((mail.querySelector("[id^=profile-pattern-]") as HTMLInputElement).value).toBe("Mail");

    fireEvent.click(screen.getByTestId("profile-save"));
    await waitFor(() => expect(screen.getByTestId("profiles-status").textContent).toContain("apply to your next dictation"));
    const saved = backend.settings.app_profiles as any[];
    expect(saved.map((p) => [p.name, p.pattern, p.style, p.enabled])).toEqual([
        ["Terminal", "Terminal", "Original", true],
        ["Mail", "Mail", "Formatted", true],
    ]);
    expect(screen.queryByText("Unsaved changes")).toBeNull();
});

test("vocabulary is saved one entry per line, trimmed and without repeats", async () => {
    backend.settings.app_profiles = [profile(1)];
    render(<Profiles />);
    const box = await screen.findByTestId("profile-vocabulary-p1");
    fireEvent.change(box, { target: { value: " Kubernetes \nkubernetes\n\nTaurscribe" } });
    fireEvent.click(screen.getByTestId("profile-save"));
    await waitFor(() => expect(screen.getByTestId("profiles-status")).toBeDefined());
    expect((backend.settings.app_profiles as any[])[0].vocabulary).toEqual(["kubernetes", "Taurscribe"]);
});

test("at 50 profiles nothing more can be added", async () => {
    backend.settings.app_profiles = Array.from({ length: 49 }, (_, i) => profile(i));
    const { container } = render(<Profiles />);
    await waitFor(() => expect(cards(container)).toHaveLength(49));
    expect((screen.getByTestId("profile-add") as HTMLButtonElement).disabled).toBe(false);
    fireEvent.click(screen.getByTestId("profile-preset-mail"));
    expect(cards(container)).toHaveLength(50);
    for (const id of ["profile-add", "profile-preset-terminal", "profile-preset-mail"])
        expect((screen.getByTestId(id) as HTMLButtonElement).disabled).toBe(true);
});

test("a profile added the instant the list loads is kept", async () => {
    const { container } = render(<Profiles />);
    // Click as soon as the loaded list reaches the page, before React's effects run.
    await new Promise<void>(resolve => {
        const seen = new MutationObserver(() => {
            if (!screen.queryByText(/No profiles yet/)) return;
            seen.disconnect();
            screen.getByTestId("profile-add").click();
            resolve();
        });
        seen.observe(container, { childList: true, subtree: true, characterData: true, attributes: true });
    });
    await new Promise(resolve => setTimeout(resolve, 20));
    expect(cards(container)).toHaveLength(1);
});

test("a pattern shorter than two characters is refused with a message and not saved", async () => {
    const { container } = render(<Profiles />);
    await waitFor(() => expect(screen.getByText(/No profiles yet/)).toBeDefined());
    fireEvent.click(screen.getByTestId("profile-add"));
    const pattern = cards(container)[0].querySelector("[id^=profile-pattern-]") as HTMLInputElement;
    fireEvent.change(pattern, { target: { value: "x" } });
    fireEvent.click(screen.getByTestId("profile-save"));
    await waitFor(() => expect(screen.getByTestId("profiles-error").textContent).toContain("at least two characters"));
    expect(backend.settings.app_profiles).toBeUndefined();
});

test("invalid saved profiles are reported and replaced on the next Save", async () => {
    backend.settings.app_profiles = Array.from({ length: 51 }, (_, i) => profile(i));
    const { container } = render(<Profiles />);
    await waitFor(() => expect(screen.getByTestId("profiles-error").textContent).toContain("Saved profiles are invalid"));
    expect(cards(container)).toHaveLength(0);
    fireEvent.click(screen.getByTestId("profile-preset-terminal"));
    fireEvent.click(screen.getByTestId("profile-save"));
    await waitFor(() => expect((backend.settings.app_profiles as any[]).length).toBe(1));
    await waitFor(() => expect(!!screen.queryByTestId("profiles-error")).toBe(false));
});

test("a disabled profile stays saved but switched off", async () => {
    backend.settings.app_profiles = [profile(1)];
    render(<Profiles />);
    const toggle = await screen.findByTestId("profile-enabled-p1");
    fireEvent.click(toggle);
    fireEvent.click(screen.getByTestId("profile-save"));
    await waitFor(() => expect((backend.settings.app_profiles as any[])[0].enabled).toBe(false));
});
