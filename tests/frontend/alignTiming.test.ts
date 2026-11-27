import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "./hookHarness";
import { wordAt, wordsForTurn, interpolateWords } from "../../src/utils/meetingTimeline";

const turn = { speaker_id: "a", speaker_name: "A", channel: 1, text: "Hello world", start_ms: 1000, end_ms: 3000 };
const measured = [{ text: "Hello", start_ms: 1100, end_ms: 1500, refined: true }, { text: "world", start_ms: 2100, end_ms: 2600, refined: true }];
test("word highlighting stops at the word end and stays off through silence", () => {
  expect(wordAt(measured, 1100)).toBe(0);
  for (const at of [999, 1500, 1800, 2600, 3000]) expect(wordAt(measured, at)).toBe(-1);
  expect(wordAt(measured, 2100)).toBe(1);
  // Previous start-only selection incorrectly left Hello highlighted at 1800.
  expect(measured.filter(w => w.start_ms <= 1800).length - 1).toBe(0);
});
test("saved word timing requires exact text, order and valid source ranges", () => {
  expect(wordsForTurn(turn, measured)).toBe(measured);
  for (const bad of [measured.slice(0, 1), [{ ...measured[0], text: "Edited" }, measured[1]],
    [{ ...measured[0], start_ms: NaN }, measured[1]],
    [{ ...measured[0], end_ms: 2200 }, measured[1]],
    [measured[0], { ...measured[1], end_ms: 4000 }]]) {
    expect(wordsForTurn(turn, bad)).toEqual(interpolateWords(turn.text, 1000, 3000));
  }
});
function deferred<T>() { let resolve!: (v:T) => void, reject!: (e:Error) => void; const promise = new Promise<T>((a,b) => {resolve=a;reject=b;}); return {promise,resolve,reject}; }
let status: any = { supported:true, enabled:true, downloaded:true };
let calls: {cmd:string,args:any}[] = [];
let work = deferred<any>();
let handlers = new Map<string, (e:any) => void>();
const core = {...await import("@tauri-apps/api/core")};
mock.module("@tauri-apps/api/core", () => ({...core, invoke: async (cmd:string,args:any) => {
  calls.push({cmd,args});
  if (cmd === "get_align_status") return {...status};
  if (cmd === "set_align_enabled") {status.enabled=args.enabled;return;}
  if (cmd === "refine_meeting_word_timing") return work.promise;
  if (cmd === "cancel_align_word_timing") return;
  throw new Error(cmd);
}}));
const events = {...await import("@tauri-apps/api/event")};
mock.module("@tauri-apps/api/event", () => ({...events, listen: async (name:string,fn:any) => {handlers.set(name,fn);return () => handlers.delete(name);}}));
const { AlignMeetingTiming } = await import("../../src/components/AlignMeetingTiming");
const { AlignSettings } = await import("../../src/components/AlignSettings");
const nodes = (x:any):any[] => !x || typeof x !== "object" ? [] : Array.isArray(x) ? x.flatMap(nodes) : [x,...nodes(x.props?.children)];
const by = (v:any,id:string) => nodes(v.handle.current).find(n => n.props?.["data-testid"] === id);
beforeEach(() => { status={supported:true,enabled:true,downloaded:true};calls=[];work=deferred();handlers=new Map(); });
test("settings describe the bundled model honestly and never offer a download", async () => {
  status={supported:true,enabled:true,downloaded:true,model_bytes:1_007_616,languages:["en"]} as any;
  const v=renderHook(() => AlignSettings());await v.settle();
  const text=JSON.stringify(nodes(v.handle.current).map(n => n.props?.children));
  expect(text).toContain("1.0 MB");expect(text).toContain("English only");
  // Named as Taurscribe's own model, with its size, in the card's header.
  expect(JSON.stringify(by(v,"align-tick-badge")?.props.children)).toContain("Tick");
  expect(text).toContain("Taurscribe’s own word timing model");
  expect(text).not.toMatch(/Desert ?Ant|Download|[Ll]icens/);
  expect(by(v,"align-download")).toBeUndefined();
  expect(calls.every(c => c.cmd === "get_align_status")).toBe(true);
});
test("the settings switch turns the meeting button off and on", async () => {
  const v=renderHook(() => AlignSettings());await v.settle();
  by(v,"align-enable").props.onChange({target:{checked:false}});await v.settle();
  expect(calls.find(c=>c.cmd==="set_align_enabled")?.args.enabled).toBe(false);
  expect(by(v,"align-enable").props.checked).toBe(false);
});
test("refinement reports real refined counts and refreshes the meeting only on success", async () => {
  let complete=0;
  const v=renderHook(() => AlignMeetingTiming({meetingId:7,blocked:false,hasTimings:false,onComplete:()=>complete++}));await v.settle();
  by(v,"align-refine").props.onClick();await v.settle();
  const job=calls.find(c => c.cmd === "refine_meeting_word_timing")!;
  expect(job.args.meetingId).toBe(7);expect(job.args.language).toBe("en");
  handlers.get("align-word-timing-progress")?.({payload:{request_id:"another",stage:"Wrong meeting"}});await v.settle();
  expect(by(v,"align-refine").props.children).not.toBe("Wrong meeting");
  handlers.get("align-word-timing-progress")?.({payload:{request_id:job.args.requestId,stage:"Refining word timing 1/3"}});await v.settle();
  expect(by(v,"align-refine").props.children).toBe("Refining word timing 1/3");
  work.resolve([{turn_id:1,words:[{refined:true},{refined:false}]}]);await v.settle();
  expect(complete).toBe(1);expect(by(v,"align-result").props.children).toContain("Tick refined 1 of 2");
});
test("leaving a meeting cancels its exact job and ignores a late success", async () => {
  let complete=0;
  const v=renderHook(() => AlignMeetingTiming({meetingId:7,blocked:false,hasTimings:true,onComplete:()=>complete++}));await v.settle();
  by(v,"align-refine").props.onClick();await v.settle();v.unmount();
  const job=calls.find(c => c.cmd === "refine_meeting_word_timing")!;
  expect(calls.find(c => c.cmd === "cancel_align_word_timing")?.args.requestId).toBe(job.args.requestId);
  work.resolve([]);await v.settle();expect(complete).toBe(0);
});
test("model failure leaves saved timings available and never reloads stale results", async () => {
  let complete=0;
  const v=renderHook(() => AlignMeetingTiming({meetingId:7,blocked:false,hasTimings:true,onComplete:()=>complete++}));await v.settle();
  by(v,"align-refine").props.onClick();await v.settle();work.reject(new Error("Model unavailable"));await v.settle();
  expect(complete).toBe(0);expect(by(v,"align-error").props.children).toContain("Model unavailable");
  expect(by(v,"align-refine").props.disabled).toBe(false);
});
test("a meeting offers a one-click turn-on when refinement is switched off, with no download", async () => {
  status={supported:true,enabled:false,downloaded:true};
  const v=renderHook(()=>AlignMeetingTiming({meetingId:7,blocked:false,hasTimings:false,onComplete:()=>{}}));await v.settle();
  expect(by(v,"align-refine")).toBeUndefined();
  const click=by(v,"align-meeting-enable").props.onClick;click();click();await v.settle();
  expect(calls.filter(c=>c.cmd==="set_align_enabled").length).toBe(1);
  expect(calls.some(c=>c.cmd==="download_align_model")).toBe(false);
  expect(by(v,"align-refine")).toBeDefined();
});
test("the bundled Tick model's size reads in KB below a megabyte", async () => {
  const { alignModelSize } = await import("../../src/components/AlignSettings");
  expect(alignModelSize({ supported: true, enabled: true, downloaded: true, model_bytes: 100_352 })).toBe("100 KB");
  expect(alignModelSize({ supported: true, enabled: true, downloaded: true, model_bytes: 1_007_616 })).toBe("1.0 MB");
});
