import "../dom";
import { afterEach, beforeEach, expect, test } from "bun:test";
import { backend, installBackend } from "../backend";

await installBackend();
const { render, fireEvent, screen, waitFor, cleanup } = await import("@testing-library/react");
const { RecordingTab } = await import("../../../src/settings/RecordingTab");

beforeEach(() => {
    backend.reset();
    backend.handlers.set("list_input_devices", () => ["MacBook Air Microphone", "USB Mic"]);
    backend.handlers.set("get_hotkey", () => ({ keys: ["ControlLeft", "AltLeft"], mode: "hold" }));
});
afterEach(() => cleanup());

const props = (over: Partial<Record<string, unknown>> = {}) => ({
    enableOverlay: true, setEnableOverlay: () => {},
    enableDenoise: false, setEnableDenoise: () => {},
    muteBackgroundAudio: false, setMuteBackgroundAudio: () => {},
    ...over,
});

test("switching the hotkey to Press to toggle tells the backend and saves the binding", async () => {
    backend.settings.hotkey_binding = { keys: ["ShiftRight", "F12"], mode: "hold" };
    render(<RecordingTab {...props()} />);
    await waitFor(() => expect(screen.getByTestId("hotkey-mode-hold-btn").getAttribute("aria-checked")).toBe("true"));
    fireEvent.click(screen.getByTestId("hotkey-mode-toggle-btn"));
    await waitFor(() => expect((backend.settings.hotkey_binding as any)?.mode).toBe("toggle"));
    expect(backend.called("set_hotkey").at(-1)?.args).toEqual({ binding: { keys: ["ShiftRight", "F12"], mode: "toggle" } });
    expect(screen.getByTestId("hotkey-mode-toggle-btn").getAttribute("aria-checked")).toBe("true");
});

test("the hotkey is off only while you press a new one", async () => {
    render(<RecordingTab {...props()} />);
    await waitFor(() => expect(backend.called("get_hotkey").length).toBe(1));
    expect(backend.called("set_hotkey_suppressed")).toHaveLength(0);
    fireEvent.click(screen.getByTestId("hotkey-change-btn"));
    expect(backend.called("set_hotkey_suppressed").map((c) => c.args)).toEqual([{ suppressed: true }]);
    fireEvent.click(screen.getByTestId("hotkey-cancel-btn"));
    expect(backend.called("set_hotkey_suppressed").map((c) => c.args)).toEqual([{ suppressed: true }, { suppressed: false }]);
});

test("without a saved binding the backend's hotkey is shown", async () => {
    backend.handlers.set("get_hotkey", () => ({ keys: ["ShiftRight", "F12"], mode: "toggle" }));
    const { container } = render(<RecordingTab {...props()} />);
    await waitFor(() => {
        const chips = Array.from(container.querySelectorAll(".hotkey-chips .key-chip"), (el) => el.textContent);
        expect(chips).toEqual(["Shift R", "F12"]);
    });
    expect(screen.getByTestId("hotkey-mode-toggle-btn").getAttribute("aria-checked")).toBe("true");
    expect(backend.called("get_hotkey").length).toBe(1);
});

test("choosing a microphone saves it, and System default removes the saved one", async () => {
    render(<RecordingTab {...props()} />);
    const select = await screen.findByTestId("recording-device-select") as HTMLSelectElement;
    await waitFor(() => expect(select.disabled).toBe(false));
    expect(select.querySelectorAll("option").length).toBeGreaterThan(2);
    fireEvent.change(select, { target: { value: "USB Mic" } });
    await waitFor(() => expect(backend.settings.input_device).toBe("USB Mic"));
    expect(backend.called("set_input_device").at(-1)?.args).toEqual({ name: "USB Mic" });
    fireEvent.change(select, { target: { value: "" } });
    await waitFor(() => expect("input_device" in backend.settings).toBe(false));
    expect(backend.called("set_input_device").at(-1)?.args).toEqual({ name: null });
});

test("a saved microphone is selected and applied when the tab opens", async () => {
    backend.settings.input_device = "USB Mic";
    render(<RecordingTab {...props()} />);
    await waitFor(() => expect((screen.getByTestId("recording-device-select") as HTMLSelectElement).value).toBe("USB Mic"));
    expect(backend.called("set_input_device")[0]?.args).toEqual({ name: "USB Mic" });
});

test("the overlay, noise reduction and mute toggles report their new values", () => {
    const changes: [string, boolean][] = [];
    render(<RecordingTab {...props({
        setEnableOverlay: (v: boolean) => changes.push(["overlay", v]),
        setEnableDenoise: (v: boolean) => changes.push(["denoise", v]),
        setMuteBackgroundAudio: (v: boolean) => changes.push(["mute", v]),
    })} />);
    fireEvent.click(screen.getByTestId("recording-overlay-toggle"));
    fireEvent.click(screen.getByTestId("recording-denoise-toggle"));
    fireEvent.click(screen.getByTestId("recording-mute-bg-toggle"));
    expect(changes).toEqual([["overlay", false], ["denoise", true], ["mute", true]]);
});

test("the microphone select is in place, disabled, while devices load, so nothing moves when they arrive", async () => {
    let answer: (list: string[]) => void = () => {};
    backend.handlers.set("list_input_devices", () => new Promise<string[]>((resolve) => { answer = resolve; }));
    render(<RecordingTab {...props()} />);
    const select = screen.getByTestId("recording-device-select") as HTMLSelectElement;
    expect(select.disabled).toBe(true);
    expect(select.getAttribute("aria-busy")).toBe("true");
    answer(["USB Mic"]);
    await waitFor(() => expect(select.disabled).toBe(false));
    expect(screen.getByTestId("recording-device-select")).toBe(select);
    expect([...select.options].map((o) => o.textContent)).toEqual(["System default", "USB Mic"]);
});
