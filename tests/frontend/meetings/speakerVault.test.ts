import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";

// Speaker Vault: delete needs a confirming second click, rename / delete /
// sample-cycling failures are shown, and cycling updates the shown clip.
let vault: any[];
let failures: Record<string, string>;
let pendingList: Promise<any[]> | null = null;
const calls: { cmd: string; args: any }[] = [];
const realCore = { ...(await import("@tauri-apps/api/core")) };
mock.module("@tauri-apps/api/core", () => ({
    ...realCore,
    convertFileSrc: (p: string) => p,
    invoke: async (cmd: string, args: any) => {
        calls.push({ cmd, args });
        if (failures[cmd]) throw failures[cmd];
        switch (cmd) {
            case "get_download_status": return [{ id: "speaker-ecapa", downloaded: true }, ...args.modelIds.map((id: string) => ({ id, downloaded: true }))];
            case "list_speaker_vault": return pendingList ?? vault;
            case "delete_speaker_from_vault": vault = vault.filter((s) => s.id !== args.speakerId); return null;
            case "rename_vault_speaker": vault = vault.map((s) => s.id === args.speakerId ? { ...s, name: args.newName } : s); return null;
            case "cycle_vault_speaker_snippet": return ["/clips/alice-2.wav", 1];
            default: return null;
        }
    },
}));
const { SpeakerVaultModal } = await import("../../../src/meetings/SpeakerVaultModal");

const nodes = (root: any): any[] => {
    if (root == null || typeof root !== "object") return [];
    if (Array.isArray(root)) return root.flatMap(nodes);
    return [root, ...nodes(root.props?.children)];
};
const byTest = (root: any, id: string) => nodes(root).find((n) => n.props?.["data-testid"] === id);
const textOf = (root: any): string => {
    if (root == null || typeof root === "boolean") return "";
    if (typeof root !== "object") return String(root);
    if (Array.isArray(root)) return root.map(textOf).join(" ");
    return textOf(root.props?.children);
};
/** Text with JSX expression gaps removed: "Delete Alice?" not " Delete  Alice ?". */
const flat = (root: any) => textOf(root).replace(/\s+/g, " ").replace(/ ([?/])/g, "$1").replace(/([/]) /g, "$1").trim();

let updates: number;
beforeEach(() => {
    calls.length = 0;
    failures = {};
    pendingList = null;
    updates = 0;
    vault = [
        { id: "p1", name: "Alice", meeting_count: 3, last_seen: "2026-10-01T00:00:00Z", snippet_path: "/clips/alice-1.wav", candidate_snippets: ["/clips/alice-1.wav", "/clips/alice-2.wav"] },
        { id: "p2", name: "Sam", meeting_count: 1, last_seen: "2026-10-02T00:00:00Z", snippet_path: null, candidate_snippets: [] },
    ];
});
const open = async () => {
    const view = renderHook(() => SpeakerVaultModal({ isOpen: true, onClose: () => {}, onSpeakerUpdated: () => updates++ }));
    await view.settle();
    return view;
};
const deletes = () => calls.filter((c) => c.cmd === "delete_speaker_from_vault");

test("Delete asks first; Cancel keeps the person", async () => {
    const { handle, settle } = await open();
    byTest(handle.current, "speaker-vault-more-p1").props.onClick({ currentTarget: {} }); await settle(); await byTest(handle.current, "speaker-vault-delete-p1").props.onClick();
    await settle();
    expect(deletes()).toHaveLength(0);
    expect(flat(byTest(handle.current, "speaker-vault-delete-confirm-p1"))).toBe("Delete Alice?");
    byTest(handle.current, "speaker-vault-delete-cancel-p1").props.onClick();
    await settle();
    expect(byTest(handle.current, "speaker-vault-delete-confirm-p1")).toBeUndefined();
    expect(deletes()).toHaveLength(0);
});

test("confirming deletes that person only and refreshes the list", async () => {
    const { handle, settle } = await open();
    byTest(handle.current, "speaker-vault-more-p1").props.onClick({ currentTarget: {} }); await settle(); await byTest(handle.current, "speaker-vault-delete-p1").props.onClick();
    await settle();
    await byTest(handle.current, "speaker-vault-delete-confirm-p1").props.onClick();
    await settle();
    expect(deletes().map((c) => c.args)).toEqual([{ speakerId: "p1" }]);
    expect(textOf(handle.current)).not.toContain("Alice");
    expect(textOf(handle.current)).toContain("Sam");
    expect(updates).toBe(1);
});

test("confirming one person's delete never deletes another", async () => {
    const { handle, settle } = await open();
    byTest(handle.current, "speaker-vault-more-p1").props.onClick({ currentTarget: {} }); await settle(); await byTest(handle.current, "speaker-vault-delete-p1").props.onClick();
    await settle();
    byTest(handle.current, "speaker-vault-more-p2").props.onClick({ currentTarget: {} }); await settle(); await byTest(handle.current, "speaker-vault-delete-p2").props.onClick(); // switches the question to Sam
    await settle();
    expect(byTest(handle.current, "speaker-vault-delete-confirm-p1")).toBeUndefined();
    expect(byTest(handle.current, "speaker-vault-delete-confirm-p2")).toBeDefined();
    expect(deletes()).toHaveLength(0);
});

test("a failed delete is shown and the person stays", async () => {
    failures.delete_speaker_from_vault = "database is locked";
    const { handle, settle } = await open();
    byTest(handle.current, "speaker-vault-more-p1").props.onClick({ currentTarget: {} }); await settle(); await byTest(handle.current, "speaker-vault-delete-p1").props.onClick();
    await settle();
    await byTest(handle.current, "speaker-vault-delete-confirm-p1").props.onClick();
    await settle();
    expect(textOf(byTest(handle.current, "speaker-vault-error"))).toBe("Couldn't delete Alice: database is locked");
    expect(textOf(handle.current)).toContain("Alice");
});

test("rename saves the trimmed name; a failure is shown", async () => {
    const { handle, settle } = await open();
    byTest(handle.current, "speaker-vault-rename-p1").props.onClick();
    await settle();
    byTest(handle.current, "speaker-vault-rename-input-p1").props.onChange({ target: { value: "  Alicia  " } });
    await settle();
    await byTest(handle.current, "speaker-vault-save-name-p1").props.onClick();
    await settle();
    expect(calls.find((c) => c.cmd === "rename_vault_speaker")!.args).toEqual({ speakerId: "p1", newName: "Alicia" });
    expect(textOf(handle.current)).toContain("Alicia");

    failures.rename_vault_speaker = "name taken";
    byTest(handle.current, "speaker-vault-rename-p1").props.onClick();
    await settle();
    byTest(handle.current, "speaker-vault-rename-input-p1").props.onChange({ target: { value: "Bob" } });
    await settle();
    await byTest(handle.current, "speaker-vault-save-name-p1").props.onClick();
    await settle();
    expect(textOf(byTest(handle.current, "speaker-vault-error"))).toBe("Couldn't rename Alicia: name taken");
});

test("an unchanged or blank name is not saved", async () => {
    const { handle, settle } = await open();
    byTest(handle.current, "speaker-vault-rename-p1").props.onClick();
    await settle();
    await byTest(handle.current, "speaker-vault-save-name-p1").props.onClick();
    await settle();
    expect(calls.filter(call => call.cmd === "rename_vault_speaker")).toHaveLength(0);
    expect(textOf(handle.current)).toContain("Alice");
    byTest(handle.current, "speaker-vault-rename-p1").props.onClick();
    await settle();
    byTest(handle.current, "speaker-vault-rename-input-p1").props.onChange({ target: { value: "   " } });
    await settle();
    await byTest(handle.current, "speaker-vault-save-name-p1").props.onClick();
    await settle();
    expect(calls.filter(call => call.cmd === "rename_vault_speaker")).toHaveLength(0);
    expect(textOf(handle.current)).toContain("Alice");
});

test("closing the vault stops the clip it is playing", async () => {
    const clips: { paused: boolean; pauses: number }[] = [];
    const previousAudio = (globalThis as any).Audio;
    class VaultAudio {
        paused = true;
        pauses = 0;
        onended: (() => void) | undefined;
        onerror: (() => void) | undefined;
        onpause: ((event: unknown) => void) | undefined;
        onplay: ((event: unknown) => void) | undefined;
        constructor(public src: string) { clips.push(this); }
        pause() { this.paused = true; this.pauses += 1; this.onpause?.({}); }
        play() { this.paused = false; this.onplay?.({}); return Promise.resolve(); }
    }
    (globalThis as any).Audio = VaultAudio;
    try {
        let shown = true;
        const view = renderHook(() => SpeakerVaultModal({ isOpen: shown, onClose: () => { shown = false; }, onSpeakerUpdated: () => {} }));
        await view.settle();
        byTest(view.handle.current, "speaker-vault-play-p1").props.onClick();
        await view.settle();
        expect(textOf(byTest(view.handle.current, "speaker-vault-play-p1"))).toContain("Stop");
        expect(clips[0].src).toBe("/clips/alice-1.wav");
        expect(clips[0].paused).toBe(false);
        byTest(view.handle.current, "speaker-vault-play-p1").props.onClick();
        await view.settle();
        expect(clips[0].paused).toBe(true);
        expect(textOf(byTest(view.handle.current, "speaker-vault-play-p1"))).toContain("Play");
        expect(textOf(byTest(view.handle.current, "speaker-vault-play-p1"))).not.toContain("Stop");
        byTest(view.handle.current, "speaker-vault-play-p1").props.onClick();
        await view.settle();
        const pauses = clips.at(-1)!.pauses;
        shown = false;
        view.rerender();
        await view.settle();
        expect(clips.at(-1)!.paused).toBe(true);
        expect(clips.at(-1)!.pauses).toBeGreaterThan(pauses);
        view.unmount();
    } finally {
        (globalThis as any).Audio = previousAudio;
    }
});

test("cycling the sample shows the next clip; running out of clips is explained", async () => {
    const { handle, settle } = await open();
    expect(flat(byTest(handle.current, "speaker-vault-cycle-sample-p1"))).toBe("Clip 1/2");
    await byTest(handle.current, "speaker-vault-cycle-sample-p1").props.onClick();
    await settle();
    expect(flat(byTest(handle.current, "speaker-vault-cycle-sample-p1"))).toBe("Clip 2/2");

    failures.cycle_vault_speaker_snippet = "No other voice samples are available for this person";
    await byTest(handle.current, "speaker-vault-cycle-sample-p1").props.onClick();
    await settle();
    expect(textOf(byTest(handle.current, "speaker-vault-error"))).toContain("No other voice samples");
});

test("switching clips while one plays goes on to play the next one", async () => {
    const clips: { src: string; paused: boolean }[] = [];
    const previousAudio = (globalThis as any).Audio;
    (globalThis as any).Audio = class {
        paused = true;
        onpause: ((event: unknown) => void) | undefined;
        constructor(public src: string) { clips.push(this); }
        pause() { this.paused = true; this.onpause?.({}); }
        play() { this.paused = false; return Promise.resolve(); }
    };
    try {
        const view = await open();
        byTest(view.handle.current, "speaker-vault-play-p1").props.onClick();
        await view.settle();
        await byTest(view.handle.current, "speaker-vault-cycle-sample-p1").props.onClick();
        await view.settle();
        expect(clips.map(clip => [clip.src, clip.paused])).toEqual([["/clips/alice-1.wav", true], ["/clips/alice-2.wav", false]]);
        expect(textOf(byTest(view.handle.current, "speaker-vault-play-p1"))).toContain("Stop");
        // Nothing playing: the next clip is only picked, not started.
        byTest(view.handle.current, "speaker-vault-play-p1").props.onClick();
        await view.settle();
        await byTest(view.handle.current, "speaker-vault-cycle-sample-p1").props.onClick();
        await view.settle();
        expect(clips).toHaveLength(2);
        view.unmount();
    } finally {
        (globalThis as any).Audio = previousAudio;
    }
});

test("a people list that can't be read says so, not that nobody is saved", async () => {
    failures.list_speaker_vault = "database is locked";
    const view = await open();
    expect(textOf(view.handle.current)).not.toContain("No people saved yet");
    expect(textOf(view.handle.current)).toContain("Couldn't read the people list");
    expect(textOf(view.handle.current)).toContain("database is locked");
    delete failures.list_speaker_vault;
    byTest(view.handle.current, "speaker-vault-retry-btn").props.onClick();
    await view.settle();
    expect(textOf(view.handle.current)).toContain("Alice");
    expect(textOf(view.handle.current)).not.toContain("Couldn't read the people list");
});

test("while the list loads it shows placeholder rows, never \"No people saved yet\"", async () => {
    let finish!: (list: any[]) => void;
    pendingList = new Promise(resolve => { finish = resolve; });
    const view = await open();
    expect(byTest(view.handle.current, "speaker-vault-skeleton")).toBeDefined();
    expect(textOf(view.handle.current)).not.toContain("No people saved yet");
    finish([]);
    await view.settle();
    expect(byTest(view.handle.current, "speaker-vault-skeleton")).toBeUndefined();
    expect(textOf(view.handle.current)).toContain("No people saved yet");
});
