// The speech model picker: one flat list (a row per engine, the choices for
// this computer first under their plain names). A row with one model selects
// it, a row with none downloads it in place, and only an engine with several
// models on disk opens a second list.
import { expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";
const react = await import("react");
mock.module("react", () => ({ ...react, useLayoutEffect: react.useEffect }));
(globalThis as any).window = { addEventListener() {}, removeEventListener() {} };
(globalThis as any).document = { addEventListener() {}, removeEventListener() {} };
const { EnginePicker } = await import("../../../src/models/EnginePicker");
const nodes = (v: any): any[] => Array.isArray(v) ? v.flatMap(nodes) : v && typeof v === "object" ? [v,...nodes(v.props?.children)] : [];
const byTest = (v: any,id: string) => nodes(v).find(n=>n.props?.["data-testid"] === id);
const text = (v: any): string => Array.isArray(v) ? v.map(text).join("") : v == null || v === false ? "" : typeof v === "object" ? text(v.props?.children) : String(v);
const props: any = { activeEngine:"whisper", loadedEngine:"whisper", loadingTargetEngine:null,
  models:[{id:"tiny",display_name:"Tiny",size_mb:75}], currentModel:"tiny",
  graniteModels:[{id:"g",display_name:"Granite",size_mb:500}],currentGraniteModel:"g",
  cohere2Models:[],currentCohere2Model:null,
  downloadProgress:{},disabled:false,onSelectWhisperModel(){},onSelectGraniteModel(){},onSelectCohere2Model(){},onUnload(){},onOpenDownloads(){},onClose(){} };
const twoWhispers = [...props.models,{id:"base",display_name:"Base",size_mb:150}];
const catalog = (id: string, type: string, size: string) => ({ id, name: `${type} full name`, type, size, description: "", downloaded: false });
const nano = catalog("cohere-transcribe-2.0-nano", "Cohere", "528 MB");
const cohereOnDisk = [{id:"cohere-transcribe-2.0-nano",display_name:"Cohere Transcribe 2 Nano",size_mb:528}];

test("an engine with one model on disk is picked from the list itself: no second screen", async () => {
  const picked: string[] = [];
  const view=renderHook(()=>EnginePicker({...props,onSelectGraniteModel:(id: string)=>picked.push(id)}));
  const row = byTest(view.handle.current,"ep-engine-row-granite");
  expect(row.props["data-state"]).toBe("single");
  row.props.onClick(); await view.settle();
  expect(picked).toEqual(["g"]);
  expect(byTest(view.handle.current,"ep-back-btn")).toBeUndefined();
  expect(byTest(view.handle.current,"ep-model-row-g")).toBeUndefined();
});

test("an engine with nothing on disk downloads its model in place, with the catalog's size", async () => {
  const downloads: string[][] = [], opened: string[] = [];
  const view=renderHook(()=>EnginePicker({...props,moreModels:[nano],onDownload:(id: string,name: string)=>downloads.push([id,name]),onOpenDownloads:(e: string)=>opened.push(e)}));
  const row = byTest(view.handle.current,"ep-engine-row-cohere2");
  expect(row.props["data-state"]).toBe("missing");
  expect(row.props["aria-label"]).toContain("not downloaded, download 528 MB");
  expect(text(row)).toContain("528 MB");
  expect(text(byTest(view.handle.current,"ep-download-cohere2-btn"))).toBe("Get · 528 MB");
  row.props.onClick(); await view.settle();
  expect(downloads).toEqual([["cohere-transcribe-2.0-nano","Cohere full name"]]);
  expect(opened).toEqual([]);
});

test("without the catalog entry the row still leads to Settings", async () => {
  const opened: string[] = [];
  const view=renderHook(()=>EnginePicker({...props,onOpenDownloads:(e: string)=>opened.push(e)}));
  expect(text(byTest(view.handle.current,"ep-download-cohere2-btn"))).toBe("Get in Settings");
  byTest(view.handle.current,"ep-engine-row-cohere2").props.onClick(); await view.settle();
  expect(opened).toEqual(["cohere2"]);
});

test("a download in progress shows its percentage and can't be started twice", () => {
  const view=renderHook(()=>EnginePicker({...props,moreModels:[nano],onDownload(){},
    downloadProgress:{"cohere-transcribe-2.0-nano":{bytes:42,total:100,status:"downloading"}}}));
  const row = byTest(view.handle.current,"ep-engine-row-cohere2");
  expect(row.props["data-state"]).toBe("downloading");
  expect(row.props.disabled).toBe(true);
  expect(text(row)).toContain("Downloading 42%");
  expect(byTest(view.handle.current,"ep-download-cohere2-btn")).toBeUndefined();
});

test("the choices for this computer come first under their plain names, one marked recommended", () => {
  const choices = [
    { id:"fast", title:"Fast", engine:"granite", model:catalog("granite-speech-5","Granite","948 MB"), recommended:false },
    { id:"accurate", title:"Accurate", engine:"cohere2", model:nano, recommended:true },
    { id:"languages", title:"More languages", engine:"whisper", model:catalog("whisper-large-v3-turbo","Whisper","1.5 GB"), recommended:false },
  ];
  const view=renderHook(()=>EnginePicker({...props,choices,onDownload(){},
    models:[{id:"large-v3-turbo",display_name:"Large V3 Turbo",size_mb:1500}],currentModel:"large-v3-turbo",
    graniteModels:[{id:"granite-speech-5",display_name:"Granite",size_mb:948}],currentGraniteModel:"granite-speech-5",
    cohere2Models:cohereOnDisk,currentCohere2Model:"cohere-transcribe-2.0-nano"}));
  const rows = nodes(view.handle.current).filter(n=>String(n.props?.["data-testid"] ?? "").startsWith("ep-engine-row-"));
  expect(rows.map(r=>r.props["data-testid"])).toEqual(["ep-engine-row-granite","ep-engine-row-cohere2","ep-engine-row-whisper"]);
  expect(text(rows[0])).toContain("Fast");
  expect(text(rows[0])).not.toContain("Recommended");
  expect(text(rows[1])).toContain("Accurate");
  expect(text(rows[1])).toContain("Recommended");
  // The engine keeps its name in the label, after "Engine", for screen readers and the UI tests.
  expect(rows[0].props["aria-label"]).toStartWith("Engine Granite: Fast");
  expect(rows[1].props["aria-label"]).toStartWith("Engine Cohere Transcribe: Accurate, recommended for this computer");
  expect(rows[2].props["aria-label"]).toStartWith("Engine Whisper: More languages");
  expect(text(view.handle.current)).not.toContain("Experimental");
});

test("only the loaded engine says so, and unloading or a replacement loading removes it", () => {
  let loaded:any="whisper",loading:any=null;
  const view=renderHook(()=>EnginePicker({...props,loadedEngine:loaded,loadingTargetEngine:loading}));
  const label = (e: string) => byTest(view.handle.current,`ep-engine-row-${e}`).props["aria-label"];
  expect(label("whisper")).toContain("loaded");
  expect(label("granite")).not.toContain("loaded");
  expect(byTest(view.handle.current,"ep-unload-btn")).toBeDefined();
  loaded=null;view.rerender();
  expect(label("whisper")).not.toContain("loaded");
  expect(byTest(view.handle.current,"ep-unload-btn")).toBeUndefined();
  loaded="whisper";loading="granite";view.rerender();
  expect(label("whisper")).not.toContain("loaded");
});

test("several models on disk open a second list; remembered choices in unloaded engines have no loaded checkmark", async () => {
  const view=renderHook(()=>EnginePicker({...props,loadedEngine:"granite",models:twoWhispers}));
  const row = byTest(view.handle.current,"ep-engine-row-whisper");
  expect(row.props["data-state"]).toBe("several");
  row.props.onClick(); await view.settle();
  expect(byTest(view.handle.current,"ep-back-btn")).toBeDefined();
  expect(nodes(view.handle.current).some(n=>n.props?.className === "ep-model-check")).toBe(false);
  expect(byTest(view.handle.current,"ep-model-row-tiny").props["aria-checked"]).toBe(true);
});

test("in the second list only the resident model gets a check, and unloading or replacement loading removes it", async () => {
  let loaded:any="whisper",loading:any=null;
  const view=renderHook(()=>EnginePicker({...props,models:twoWhispers,loadedEngine:loaded,loadingTargetEngine:loading}));
  byTest(view.handle.current,"ep-engine-row-whisper").props.onClick(); await view.settle();
  expect(nodes(view.handle.current).filter(n=>n.props?.className === "ep-model-check").length).toBe(1);
  expect(byTest(view.handle.current,"ep-model-row-tiny").props["aria-label"]).toContain("loaded");
  loaded=null;view.rerender();expect(nodes(view.handle.current).some(n=>n.props?.className === "ep-model-check")).toBe(false);
  loaded="whisper";loading="granite";view.rerender();expect(nodes(view.handle.current).some(n=>n.props?.className === "ep-model-check")).toBe(false);
});

test("native resident id wins over a remembered selection", async () => {
  const view=renderHook(()=>EnginePicker({...props,models:twoWhispers,loadedModelId:"base"}));
  byTest(view.handle.current,"ep-engine-row-whisper").props.onClick(); await view.settle();
  expect(byTest(view.handle.current,"ep-model-row-base").props["aria-label"]).toContain("loaded");
  expect(byTest(view.handle.current,"ep-model-row-tiny").props["aria-label"]).not.toContain("loaded");
});

test("the idle-timeout chips are gone from the picker (Settings and the main bar have them); a link to Settings stays", () => {
  const view=renderHook(()=>EnginePicker(props));
  expect(byTest(view.handle.current,"engine-picker-auto-unload-options")).toBeUndefined();
  expect(byTest(view.handle.current,"ep-manage-btn")).toBeDefined();
});

const choiceList = [
  { id:"fast", title:"Fast", engine:"granite", model:catalog("granite-speech-5","Granite","948 MB"), recommended:true },
  { id:"languages", title:"More languages", engine:"whisper", model:catalog("whisper-large-v3-turbo-q5_0","Whisper","547 MB"), recommended:false },
];

test("a choice that isn't on disk gets it in place: Get · size, using the catalog download", async () => {
  const downloads: string[] = [], opened: string[] = [];
  const view=renderHook(()=>EnginePicker({...props,choices:choiceList,graniteModels:[],models:[{id:"large-v3-turbo-q5_0",display_name:"Large V3 Turbo",size_mb:547}],currentModel:"large-v3-turbo-q5_0",
    onDownload:(id: string)=>downloads.push(id),onOpenDownloads:(e: string)=>opened.push(e)}));
  const fast = byTest(view.handle.current,"ep-engine-row-granite");
  expect(fast.props["data-state"]).toBe("missing");
  expect(text(byTest(view.handle.current,"ep-download-granite-btn"))).toBe("Get · 948 MB");
  fast.props.onClick(); await view.settle();
  expect(downloads).toEqual(["granite-speech-5"]);
  expect(opened).toEqual([]);
  // The Whisper choice is on disk (as its list id), so it is picked directly.
  expect(byTest(view.handle.current,"ep-engine-row-whisper").props["data-state"]).toBe("single");
});

test("only the choices and models on disk are listed; an engine with nothing on disk waits in Settings", () => {
  const empty=renderHook(()=>EnginePicker({...props,choices:choiceList,moreModels:[nano],onDownload(){},graniteModels:[],models:[]}));
  expect(byTest(empty.handle.current,"ep-engine-row-cohere2")).toBeUndefined();
  // With a Cohere model on disk, its row stays.
  const view=renderHook(()=>EnginePicker({...props,choices:choiceList,moreModels:[nano],onDownload(){},graniteModels:[],models:[],cohere2Models:cohereOnDisk}));
  expect(byTest(view.handle.current,"ep-engine-row-cohere2").props["data-state"]).toBe("single");
});

test("a user on an older model keeps it: it has its own row, selected, while the choice offers the current build", async () => {
  const picked: string[] = [];
  const view=renderHook(()=>EnginePicker({...props,choices:choiceList,onDownload(){},onSelectWhisperModel:(id: string)=>picked.push(id),
    models:[{id:"tiny.en",display_name:"Tiny English",size_mb:75}],currentModel:"tiny.en"}));
  const choice = byTest(view.handle.current,"ep-engine-row-whisper");
  expect(choice.props["data-state"]).toBe("missing");
  expect(choice.props["aria-label"]).not.toContain("active");
  const older = byTest(view.handle.current,"ep-installed-row-tiny.en");
  expect(text(older)).toContain("Whisper Tiny English");
  expect(older.props["aria-label"]).toContain("active");
  expect(older.props["aria-label"]).toContain("loaded");
  older.props.onClick(); await view.settle();
  expect(picked).toEqual(["tiny.en"]);
});

test("a download in progress can be cancelled from the picker", () => {
  const cancelled: string[] = [];
  const view=renderHook(()=>EnginePicker({...props,moreModels:[nano],onDownload(){},onCancelDownload:(id: string)=>cancelled.push(id),
    downloadProgress:{"cohere-transcribe-2.0-nano":{bytes:42,total:100,status:"downloading"}}}));
  expect(text(byTest(view.handle.current,"ep-engine-row-cohere2"))).toContain("Downloading 42%");
  byTest(view.handle.current,"ep-cancel-cohere2-btn").props.onClick();
  expect(cancelled).toEqual(["cohere-transcribe-2.0-nano"]);
});

test("normal states stay quiet: no Loaded or Selected tag, and a row never repeats its own name", () => {
  const choices = [{ id:"accurate", title:"Accurate", engine:"cohere2", model:nano, recommended:true },
    { id:"languages", title:"More languages", engine:"whisper", model:catalog("whisper-large-v3-turbo","Whisper","1.5 GB"), recommended:false }];
  const view=renderHook(()=>EnginePicker({...props,choices,onDownload(){},loadedEngine:"cohere2",activeEngine:"cohere2",
    cohere2Models:cohereOnDisk,currentCohere2Model:"cohere-transcribe-2.0-nano",models:[{id:"tiny.en",display_name:"Tiny English",size_mb:75}]}));
  const row = byTest(view.handle.current,"ep-engine-row-cohere2");
  expect(text(row)).not.toContain("Loaded");
  expect(row.props["aria-label"]).toContain("loaded");
  expect(text(row)).toContain("Cohere Transcribe · 14 languages · 528 MB");
  const older = byTest(view.handle.current,"ep-installed-row-tiny.en");
  expect(text(older)).not.toContain("On this computer");
  expect(older.props["aria-label"]).toContain("on this computer");
});
