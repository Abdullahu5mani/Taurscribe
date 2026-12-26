import { expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";
const core = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({ ...core, invoke: async (command: string, args: any) => {
    expect(command).toBe("list_transcript_history"); expect(args.kind).toBe("dictation");
    return ["dictation", "file", "meeting"].map((kind, index) => ({ id: index + 1, kind, transcript: `${kind} words`, created_at: "2026-10-26T12:00:00Z", engine: "granite" }));
} }));
const realEvent = { ...(await import("@tauri-apps/api/event")) };
mock.module("@tauri-apps/api/event", () => ({ ...realEvent, listen: async () => () => {} }));
const { TranscriptFeed } = await import("../../../src/dictation/TranscriptFeed");
const nodes = (root: any): any[] => !root || typeof root !== "object" ? [] : Array.isArray(root) ? root.flatMap(nodes) : [root, ...nodes(root.props?.children)];
test("the microphone feed refuses file and meeting transcripts", async () => {
    const h = renderHook(() => (TranscriptFeed as any).type({ refreshKey: 0 })); await h.settle();
    expect(nodes(h.handle.current).filter(n => n.props?.role === "article").map(n => n.props.id)).toEqual(["transcript-card-1"]);
    h.unmount();
});
