import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";

let calls: { cmd: string; args: any }[] = [], reply: () => Promise<string> = async () => "Berkeley pricing follow-up", downloaded = true;
const core = { ...await import("@tauri-apps/api/core") };
mock.module("@tauri-apps/api/core", () => ({ ...core, invoke: async (cmd: string, args: any) => {
  calls.push({ cmd, args });
  if (cmd === "get_meeting_action_model_status") return { downloaded };
  if (cmd === "suggest_meeting_title") return reply();
} }));
const { useMeetingTitleSuggestion } = await import("../../../src/meetings/useMeetingTitleSuggestion");
beforeEach(() => { calls = []; downloaded = true; reply = async () => "Berkeley pricing follow-up"; });

test("a suggested name is offered, never applied by itself", async () => {
  const v = renderHook(() => useMeetingTitleSuggestion(80, true)); await v.settle();
  expect(v.handle.current.available).toBe(true);
  await v.handle.current.suggest(); await v.settle();
  expect(v.handle.current.suggestion).toEqual({ status: "ready", title: "Berkeley pricing follow-up" });
  expect(calls.find(c => c.cmd === "suggest_meeting_title")?.args).toMatchObject({ meetingId: 80, useGpu: true });
  expect(calls.some(c => c.cmd === "update_meeting_title")).toBe(false);
  v.handle.current.dismiss(); await v.settle();
  expect(v.handle.current.suggestion.status).toBe("idle");
});

test("the button is hidden until Taurscribe Actions is downloaded, and failures are shown", async () => {
  downloaded = false; reply = async () => { throw new Error("no transcript"); };
  const v = renderHook(() => useMeetingTitleSuggestion(80)); await v.settle();
  expect(v.handle.current.available).toBe(false);
  await v.handle.current.suggest(); await v.settle();
  expect(v.handle.current.suggestion).toMatchObject({ status: "error" });
});

test("cancelling stops the running request", async () => {
  let release!: (t: string) => void; const pending = new Promise<string>(r => { release = r; }); reply = () => pending;
  const v = renderHook(() => useMeetingTitleSuggestion(80)); await v.settle();
  const running = v.handle.current.suggest(); await v.settle();
  expect(v.handle.current.suggestion.status).toBe("busy");
  v.handle.current.cancel(); await v.settle();
  expect(calls.some(c => c.cmd === "cancel_meeting_action_generation")).toBe(true);
  release("Late name"); await running; await v.settle();
  expect(v.handle.current.suggestion.status).toBe("idle");
});
