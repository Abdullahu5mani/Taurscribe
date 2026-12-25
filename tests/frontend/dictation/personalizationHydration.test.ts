import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";
const deferred = () => {
    let resolve!: () => void;
    const promise = new Promise<void>(r => { resolve = r; });
    return { resolve, promise };
};
let loadGate: Promise<void> | null = null;
let getGate: Promise<void> | null = null;
let setGate: Promise<void> | null = null;
let saved: Record<string, any> = {};
const store = {
    get: async (key: string) => { const value = saved[key] ?? null; if (getGate) await getGate; return value; },
    set: async (key: string, value: unknown) => { const gate = setGate; setGate = null; if (gate) await gate; saved[key] = value; },
    save: async () => {},
};
const realStore = { ...(await import("@tauri-apps/plugin-store")) };
mock.module("@tauri-apps/plugin-store", () => ({ ...realStore, Store: { load: async () => { if (loadGate) await loadGate; return store; } } }));
const { usePersonalization } = await import("../../../src/dictation/usePersonalization");
const { resetSettingsStore } = await import("../../../src/settings/store");
beforeEach(() => { loadGate = null; getGate = null; setGate = null; saved = {}; resetSettingsStore(); });

for (const phase of ["load", "get"] as const) {
    test(`edits during ${phase} hydrate over saved entries without losing either`, async () => {
        saved = { custom_dictionary: [{ id: "old", soundsLike: "old", correct: "Old" }], snippets: [], custom_vocabulary: ["Existing"], context_bias_enabled: true };
        const gate = deferred();
        if (phase === "load") loadGate = gate.promise; else getGate = gate.promise;
        const { handle, settle } = renderHook(() => usePersonalization());
        await settle();
        handle.current.addDictEntry({ soundsLike: "taur", correct: "Taur" });
        handle.current.addSnippet({ trigger: "sig", expansion: "Hello" });
        handle.current.addVocabWord("existing");
        handle.current.addVocabWord("New");
        handle.current.setContextBiasEnabled(false);
        await settle();
        const id = handle.current.dictionary[0].id;
        handle.current.updateDictEntry(id, { correct: "Taurscribe" });
        gate.resolve();
        await settle();
        expect(handle.current.dictionary.map(d => d.correct)).toEqual(["Old", "Taurscribe"]);
        expect(handle.current.snippets[0].expansion).toBe("Hello");
        expect(handle.current.customVocabulary).toEqual(["Existing", "New"]);
        expect(handle.current.contextBiasEnabled).toBe(false);
        expect(saved.custom_dictionary).toEqual(handle.current.dictionary);
        expect(saved.snippets).toEqual(handle.current.snippets);
        expect(saved.custom_vocabulary).toEqual(["Existing", "New"]);
        expect(saved.context_bias_enabled).toBe(false);
    });
}

test("clear before hydration stays cleared and later saves remain ordered", async () => {
    saved.custom_vocabulary = ["Old"];
    const gate = deferred(); getGate = gate.promise;
    const { handle, settle } = renderHook(() => usePersonalization());
    handle.current.clearVocab();
    gate.resolve(); await settle();
    expect(saved.custom_vocabulary).toEqual([]);
    const write = deferred(); setGate = write.promise;
    handle.current.addVocabWord("One"); await settle();
    handle.current.addVocabWord("Two"); await settle();
    write.resolve(); await settle();
    expect(saved.custom_vocabulary).toEqual(["One", "Two"]);
});

test("remembered corrections persist, update matching entries, and support capitalization",async()=>{
 const {handle,settle}=renderHook(()=>usePersonalization());await settle();
 await handle.current.rememberCorrection({soundsLike:"tori",correct:"Tauri"});await settle();
 await handle.current.rememberCorrection({soundsLike:"TORI",correct:"Taurscribe"});await settle();
 expect(saved.custom_dictionary).toHaveLength(1);expect(saved.custom_dictionary[0].correct).toBe("Taurscribe");
 await handle.current.rememberCorrection({soundsLike:"taurscribe",correct:"Taurscribe"});await settle();
 expect(saved.custom_dictionary).toHaveLength(2);
 await expect(handle.current.rememberCorrection({soundsLike:"same",correct:"same"})).rejects.toThrow();
});


const {useAppProfiles}=await import("../../../src/dictation/useAppProfiles");
test("app profiles persist and reload, with invalid saved data recoverable by an explicit save",async()=>{
 saved.app_profiles={malformed:true};const h=renderHook(()=>useAppProfiles());await h.settle();expect(h.handle.current.loaded).toBe(true);expect(h.handle.current.error).toContain("invalid");
 const profiles=[{id:"mail",name:"Mail",pattern:"Mail",enabled:true,style:"Formatted" as const,vocabulary:["Taurscribe"]}];
 await h.handle.current.save(profiles);await h.settle();expect(saved.app_profiles).toEqual(profiles);h.unmount();
 const next=renderHook(()=>useAppProfiles());await next.settle();expect(next.handle.current.profiles).toEqual(profiles);expect(next.handle.current.error).toBe("");next.unmount();
});

for (const phase of ["load", "get"] as const) {
    test(`dictionary edits retry a failed ${phase} and merge with saved settings`, async () => {
        saved = { custom_dictionary: [{ id: "old", soundsLike: "old", correct: "Old" }], custom_vocabulary: ["Existing"] };
        const failure = Promise.reject(new Error("temporary settings read failure"));
        if (phase === "load") loadGate = failure; else getGate = failure;
        const view = renderHook(() => usePersonalization()); await view.settle();
        expect(view.handle.current.loaded).toBe(false);
        expect(view.handle.current.loadError).toContain("not saved");
        loadGate = getGate = null;
        view.handle.current.addDictEntry({ soundsLike: "tori", correct: "Tauri" });
        view.handle.current.addVocabWord("Taurscribe");
        view.handle.current.addSnippet({ trigger: "/sig", expansion: "Abdullah" });
        await view.settle();
        expect(view.handle.current.loaded).toBe(true);
        expect(view.handle.current.loadError).toBeNull();
        expect(view.handle.current.dictionary.map(d => d.correct)).toEqual(["Old", "Tauri"]);
        expect(saved.custom_dictionary).toEqual(view.handle.current.dictionary);
        expect(saved.custom_vocabulary).toEqual(["Existing", "Taurscribe"]);
        expect(saved.snippets).toEqual(view.handle.current.snippets);
        view.unmount();
        const reopened = renderHook(() => usePersonalization()); await reopened.settle();
        expect(reopened.handle.current.dictionary.map(d => d.correct)).toEqual(["Old", "Tauri"]);
        reopened.unmount();
    });
}

test("an explicit dictionary retry preserves edits through repeated load failures", async () => {
    loadGate = Promise.reject(new Error("offline"));
    const view = renderHook(() => usePersonalization()); await view.settle();
    view.handle.current.addVocabWord("Pending"); await view.settle();
    expect(view.handle.current.loaded).toBe(false);
    expect(view.handle.current.loadError).toContain("offline");
    expect(saved.custom_vocabulary).toBeUndefined();
    saved.custom_vocabulary = ["Existing"];
    loadGate = null;
    view.handle.current.retryLoad(); await view.settle();
    expect(saved.custom_vocabulary).toEqual(["Existing", "Pending"]);
    expect(view.handle.current.loadError).toBeNull();
    await view.handle.current.rememberCorrection({ soundsLike: "tori", correct: "Tauri" });
    expect(saved.custom_dictionary[0].correct).toBe("Tauri");
    view.unmount();
});

test("remembering a name adds it to the vocabulary; forgetting removes both, and everyday words are refused", async () => {
    saved = { custom_dictionary: [], snippets: [], custom_vocabulary: ["TMU"], context_bias_enabled: true };
    const { handle, settle, unmount } = renderHook(() => usePersonalization());
    await settle();
    expect(await handle.current.rememberCorrection({ soundsLike: "Jinesh", correct: "Janesh" })).toEqual({ vocabulary: "Janesh" });
    await settle();
    expect(saved.custom_vocabulary).toEqual(["TMU", "Janesh"]);
    expect(saved.custom_dictionary[0].learned.vocabulary).toBe("Janesh");
    expect(handle.current.vocabularyRef.current).toEqual(["TMU", "Janesh"]);
    // A term already in the vocabulary is not claimed, so forgetting keeps it.
    await handle.current.rememberCorrection({ soundsLike: "tmu", correct: "TMU" }); await settle();
    const tmu = saved.custom_dictionary.find((e: any) => e.soundsLike === "tmu");
    expect(tmu.learned.vocabulary).toBeUndefined();
    await expect(handle.current.rememberCorrection({ soundsLike: "there", correct: "their" })).rejects.toThrow("everyday word");
    expect(saved.custom_dictionary).toHaveLength(2);
    handle.current.forgetLearned(saved.custom_dictionary[0].id); await settle();
    expect(saved.custom_dictionary.map((e: any) => e.soundsLike)).toEqual(["tmu"]);
    expect(saved.custom_vocabulary).toEqual(["TMU"]);
    handle.current.forgetLearned(tmu.id); await settle();
    expect(saved.custom_vocabulary).toEqual(["TMU"]);
    unmount();
});
