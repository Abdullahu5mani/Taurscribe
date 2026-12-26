import "../dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { backend, installBackend } from "../backend";

await installBackend();
const { render, fireEvent, screen, waitFor, cleanup } = await import("@testing-library/react");
const { AppTab } = await import("../../../src/settings/AppTab");
const { PostProcessingTab } = await import("../../../src/settings/PostProcessingTab");

let autostart = false;
beforeEach(() => {
    backend.reset();
    autostart = false;
    backend.handlers.set("plugin:autostart|is_enabled", () => autostart);
    backend.handlers.set("plugin:autostart|enable", () => { autostart = true; return null; });
    backend.handlers.set("plugin:autostart|disable", () => { autostart = false; return null; });
});
afterEach(() => cleanup());

const appProps = (over: Record<string, unknown> = {}) => ({
    closeBehavior: "tray" as const, setCloseBehavior: () => {},
    soundVolume: 0.5, soundMuted: false, setSoundVolume: () => {}, setSoundMuted: () => {},
    ...over,
});

test("App: closing to quit is applied, saved and reported", async () => {
    const chosen: string[] = [];
    render(<AppTab {...appProps({ setCloseBehavior: (v: string) => chosen.push(v) })} />);
    fireEvent.click(screen.getByTestId("close-behavior-quit"));
    await waitFor(() => expect(backend.called("set_close_behavior").at(-1)?.args).toEqual({ behavior: "quit" }));
    expect(backend.settings.close_behavior).toBe("quit");
    expect(chosen).toEqual(["quit"]);
});

test("App: start hidden and the tray icon are saved; hiding the icon tells the backend", async () => {
    render(<AppTab {...appProps()} />);
    fireEvent.click(screen.getByTestId("app-start-hidden-toggle"));
    await waitFor(() => expect(backend.settings.start_hidden).toBe(true));
    fireEvent.click(screen.getByTestId("app-show-tray-icon-toggle"));
    await waitFor(() => expect(backend.settings.show_tray_icon).toBe(false));
    expect(backend.called("set_tray_icon_visible").at(-1)?.args).toEqual({ visible: false });
});

test("App: a failed tray change is shown and the setting is not saved", async () => {
    backend.handlers.set("set_tray_icon_visible", () => { throw new Error("tray unavailable"); });
    render(<AppTab {...appProps()} />);
    fireEvent.click(screen.getByTestId("app-show-tray-icon-toggle"));
    await waitFor(() => expect(screen.getByTestId("app-startup-error").textContent).toContain("tray unavailable"));
    expect("show_tray_icon" in backend.settings).toBe(false);
});

test("App: launch at login follows what the system reports", async () => {
    render(<AppTab {...appProps()} />);
    const toggle = screen.getByTestId("app-launch-at-login-toggle") as HTMLInputElement;
    fireEvent.click(toggle);
    await waitFor(() => expect(toggle.checked).toBe(true));
    expect(autostart).toBe(true);
});

const pp = (over: Record<string, unknown> = {}) => ({
    enableGrammarLM: false, setEnableGrammarLM: () => {}, llmStatus: "Not loaded",
    llmBackend: "gpu" as const, setLlmBackend: () => {}, transcriptionStyle: "Clean", setTranscriptionStyle: () => {},
    ...over,
});

test("Post-processing: turning on the grammar model is reported; styles wait until it is loaded", () => {
    const grammar: boolean[] = [];
    render(<PostProcessingTab {...pp({ setEnableGrammarLM: (v: boolean) => grammar.push(v) })} />);
    fireEvent.click(screen.getByTestId("grammar-llm-toggle"));
    expect(grammar).toEqual([true]);
    expect((screen.getByTestId("pp-style-btn-verbatim") as HTMLButtonElement).disabled).toBe(true);
});

test("Post-processing: with the model loaded the style buttons report the choice and the backend is locked", () => {
    const styles: string[] = [];
    render(<PostProcessingTab {...pp({ enableGrammarLM: true, llmStatus: "Loaded", setTranscriptionStyle: (v: string) => styles.push(v) })} />);
    fireEvent.click(screen.getByTestId("pp-style-btn-verbatim"));
    fireEvent.click(screen.getByTestId("pp-style-btn-formatted"));
    expect(styles).toEqual(["Verbatim", "Formatted"]);
    expect(screen.getByTestId("pp-style-btn-clean").getAttribute("aria-checked")).toBe("true");
    expect((screen.getByTestId("pp-llm-backend-cpu") as HTMLButtonElement).disabled).toBe(true);
});

test("Post-processing: a missing model cannot be switched on", () => {
    render(<PostProcessingTab {...pp({ llmStatus: "Not Downloaded" })} />);
    expect((screen.getByTestId("grammar-llm-toggle") as HTMLInputElement).disabled).toBe(true);
});

test("Post-processing: only loading or a failed load is shown as a status; Loaded says nothing", () => {
    const { rerender } = render(<PostProcessingTab {...pp({ enableGrammarLM: true, llmStatus: "Loaded" })} />);
    expect(screen.queryByTestId("pp-llm-status")).toBeNull();
    rerender(<PostProcessingTab {...pp({ enableGrammarLM: true, llmStatus: "Loading..." })} />);
    expect(screen.getByTestId("pp-llm-status").textContent).toBe("Loading…");
    rerender(<PostProcessingTab {...pp({ enableGrammarLM: true, llmStatus: "Error" })} />);
    expect(screen.getByTestId("pp-llm-status").textContent).toBe("Couldn’t load");
    rerender(<PostProcessingTab {...pp({ enableGrammarLM: false, llmStatus: "Error" })} />);
    expect(screen.queryByTestId("pp-llm-status")).toBeNull();
});
