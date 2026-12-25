// Recording permissions: what blocks a call recording and what it says, the
// request flow before a call starts, and the setup card's live rechecks.
import { afterEach, beforeEach, expect, jest, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";

let answers: Record<string, () => unknown> = {};
let calls: { cmd: string; args: any }[] = [];
const core = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({ ...core, invoke: async (cmd: string, args: any) => {
    calls.push({ cmd, args });
    const answer = answers[cmd];
    if (!answer) throw new Error(`Unexpected command ${cmd}`);
    return answer();
} }));
const { meetingPermissionProblem, ensureMeetingPermissions } = await import("../../../src/meetings/meetingPermissions");
const { microphonePermission } = await import("../../../src/shared/microphonePermission");
const { useMacPermissions } = await import("../../../src/settings/useMacPermissions");
const { useMicrophonePermission } = await import("../../../src/dictation/useMicrophonePermission");

const g = globalThis as any;
const saved = { window: Object.getOwnPropertyDescriptor(g, "window"), document: Object.getOwnPropertyDescriptor(g, "document"), sessionStorage: Object.getOwnPropertyDescriptor(g, "sessionStorage") };
beforeEach(() => {
    answers = {}; calls = [];
    const target = { addEventListener() {}, removeEventListener() {} };
    Object.defineProperty(g, "window", { configurable: true, value: target });
    Object.defineProperty(g, "document", { configurable: true, value: { ...target, visibilityState: "visible" } });
    const store = new Map<string, string>();
    Object.defineProperty(g, "sessionStorage", { configurable: true, value: { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => { store.set(k, v); } } });
});
afterEach(() => {
    jest.useRealTimers();
    // Unmount while window and document still exist (their cleanups use them).
    for (const unmount of [...(g.__hookHarnessMounted ?? [])] as (() => void)[]) unmount();
    for (const [key, previous] of Object.entries(saved)) {
        if (previous) Object.defineProperty(g, key, previous); else delete g[key];
    }
});
const count = (cmd: string) => calls.filter(c => c.cmd === cmd).length;

test("a call recording is blocked with a reason the user can act on", () => {
    expect(meetingPermissionProblem({ microphone: "granted", system_audio: "granted" })).toBeNull();
    expect(meetingPermissionProblem({ microphone: "granted", system_audio: "not_required" })).toBeNull();
    // Anything the app can't read is not taken as a grant.
    for (const p of [null, { microphone: "granted", system_audio: "weird" }, { microphone: "error", system_audio: "granted" }]) {
        expect(meetingPermissionProblem(p as any)).toMatchObject({ code: "meeting_permission_check_failed", message: expect.stringContaining("Could not verify") });
    }
    expect(meetingPermissionProblem({ microphone: "granted", system_audio: "unsupported" })?.code).toBe("meeting_capture_unsupported");
    expect(meetingPermissionProblem({ microphone: "restricted", system_audio: "granted" })?.message).toContain("administrator");
    expect(meetingPermissionProblem({ microphone: "denied", system_audio: "granted" })?.code).toBe("mic_permission_denied");
    // A microphone alone can't record the other people on the call.
    expect(meetingPermissionProblem({ microphone: "granted", system_audio: "denied" })).toMatchObject({
        code: "system_audio_permission_denied", message: expect.stringContaining("other participants") });
});

test("before a call recording, undecided permissions are asked for and the answer is waited for", async () => {
    let mic = "undetermined", audio = "undetermined", reads = 0;
    answers = {
        check_meeting_permissions: () => { reads++; if (reads === 3) audio = "granted"; return { microphone: mic, system_audio: audio }; },
        request_microphone_permission: () => { mic = "granted"; return null; },
        request_system_audio_permission: () => null,
    };
    await ensureMeetingPermissions(() => true);
    expect(calls.map(c => c.cmd)).toEqual(["check_meeting_permissions", "request_microphone_permission", "check_meeting_permissions",
        "request_system_audio_permission", "check_meeting_permissions"]);
});

test("a refusal stops the recording, and a cancelled start stops asking", async () => {
    answers = { check_meeting_permissions: () => ({ microphone: "denied", system_audio: "granted" }) };
    await expect(ensureMeetingPermissions(() => true)).rejects.toMatchObject({ code: "mic_permission_denied" });
    expect(count("request_microphone_permission")).toBe(0); // macOS won't ask again after a denial
    calls = [];
    let current = true;
    answers = {
        check_meeting_permissions: () => ({ microphone: "undetermined", system_audio: "granted" }),
        request_microphone_permission: () => { current = false; return null; },
    };
    await ensureMeetingPermissions(() => current); // the user cancelled while macOS asked: no error, no more reads
    expect(calls.map(c => c.cmd)).toEqual(["check_meeting_permissions", "request_microphone_permission"]);
});

test("an unrecognised microphone answer reads as an error, never a grant", () => {
    expect(microphonePermission("granted")).toBe("granted");
    expect(microphonePermission("authorized")).toBe("error");
    expect(microphonePermission(undefined)).toBe("error");
});

test("the setup card says when it could not verify microphone access", async () => {
    answers = { check_microphone_permission: () => "???" };
    const h = renderHook(() => useMicrophonePermission(true)); await h.settle();
    expect(h.handle.current.status).toBe("error");
    expect(h.handle.current.error).toContain("Could not verify microphone access");
    // A later good read clears it.
    answers.check_microphone_permission = () => "granted";
    await h.handle.current.refresh(); await h.settle();
    expect(h.handle.current).toMatchObject({ status: "granted", error: "" });
    // A read that fails outright is the same "could not verify".
    answers.check_microphone_permission = () => { throw new Error("bridge down"); };
    await h.handle.current.refresh(); await h.settle();
    expect(h.handle.current.status).toBe("error");
    expect(h.handle.current.error).toContain("Could not verify");
});

test("the shortcut and pasting rows recheck every 2 s while something is missing, then stop", async () => {
    jest.useFakeTimers();
    const granted = { accessibility: false, input_monitoring: true };
    answers = {
        check_accessibility_permission: () => granted.accessibility,
        check_input_monitoring_permission: () => granted.input_monitoring,
    };
    const h = renderHook(() => useMacPermissions(true)); await h.settle();
    expect(h.handle.current.accessibilityMissing).toBe(true);
    const before = count("check_accessibility_permission");
    jest.advanceTimersByTime(2000); await h.settle();
    expect(count("check_accessibility_permission")).toBe(before + 1);
    // Switched on in System Settings: picked up by the next check, no click needed.
    granted.accessibility = true;
    jest.advanceTimersByTime(2000); await h.settle();
    expect(h.handle.current.visible).toBe(false);
    const after = count("check_accessibility_permission");
    jest.advanceTimersByTime(10_000); await h.settle();
    expect(count("check_accessibility_permission")).toBe(after);
});

test("a permission check that fails doesn't put up the setup card", async () => {
    answers = {
        check_accessibility_permission: () => { throw new Error("no TCC"); },
        check_input_monitoring_permission: () => { throw new Error("no TCC"); },
    };
    const h = renderHook(() => useMacPermissions(true)); await h.settle();
    expect(h.handle.current).toMatchObject({ visible: false, accessibilityMissing: false, inputMonitoringMissing: false });
});
