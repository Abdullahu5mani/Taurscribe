import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "./hookHarness";
import type { ActionItem } from "../../src/types/meetings";
if (!globalThis.window) (globalThis as any).window = {addEventListener(){},removeEventListener(){}};
const deferred = () => {let resolve!:(x:any)=>void,reject!:(x:any)=>void;const promise=new Promise((r,j)=>{resolve=r;reject=j;});return {promise,resolve,reject};};
let downloaded=true, calls:{cmd:string;args:any}[]=[], work=deferred(), handlers=new Map<string,(x:any)=>void>();
const core={...await import("@tauri-apps/api/core")};
mock.module("@tauri-apps/api/core",()=>({...core,invoke:async(cmd:string,args:any)=>{
  calls.push({cmd,args});
  if(cmd==="get_meeting_action_model_status")return {downloaded};
  if(cmd==="generate_meeting_action_items")return work.promise;
  if(cmd==="cancel_meeting_action_generation")return;
  throw new Error(cmd);
}}));
const events={...await import("@tauri-apps/api/event")};
mock.module("@tauri-apps/api/event",()=>({...events,listen:async(name:string,fn:any)=>{handlers.set(name,fn);return()=>handlers.delete(name);}}));
const { MeetingActionDrafts, mergeActionDrafts, groupDrafts, draftOrigin, unnamedSpeakers, loadSavedDrafts, saveDrafts }=await import("../../src/components/MeetingActionDrafts");
const nodes=(x:any):any[]=>!x||typeof x!=="object"?[]:Array.isArray(x)?x.flatMap(nodes):[x,...nodes(x.props?.children)];
const by=(v:any,id:string)=>nodes(v.handle.current).find(n=>n.props?.["data-testid"]===id);
const draft:ActionItem={id:"nu_1",task:"Send proposal",assignee:"Sam",status:"todo",evidence:{model:"taurscribe-actions-4b-q4",turn_id:9,start_ms:5000,quote:"I'll send the proposal.",deadline:null,kind:"committed",needs_review:true}};
const props=()=>({meetingId:7,blocked:false,onAccept:async(_:ActionItem[])=>{},onSeek:()=>{},canPlay:true});
beforeEach(()=>{downloaded=true;calls=[];work=deferred();handlers=new Map();});
test("missing model routes to download and never starts inference",async()=>{
 downloaded=false;let opened=false;
 const v=renderHook(()=>MeetingActionDrafts({...props(),onOpenModels:()=>{opened=true;}}));await v.settle();
 expect(by(v,"actions-generate")).toBeUndefined();by(v,"actions-open-models").props.onClick();expect(opened).toBe(true);
 expect(calls.every(c=>c.cmd==="get_meeting_action_model_status")).toBe(true);
});
test("while Taurscribe Actions downloads, its link shows the download's progress",async()=>{
 downloaded=false;
 const v=renderHook(()=>MeetingActionDrafts({...props(),onOpenModels:()=>{}}));await v.settle();
 expect(by(v,"actions-open-models")).toBeDefined();
 handlers.get("download-progress")?.({payload:{model_id:"taurscribe-actions-4b-q4",status:"downloading",downloaded_bytes:45,total_bytes:100}});await v.settle();
 expect(by(v,"actions-open-models")).toBeUndefined();
 const bar=by(v,"actions-model-download");expect(bar.props["aria-valuenow"]).toBe(45);
 expect([bar.props.children].flat().join("")).toContain("45%");
 handlers.get("download-progress")?.({payload:{model_id:"other-model",status:"downloading",downloaded_bytes:90,total_bytes:100}});await v.settle();
 expect(by(v,"actions-model-download").props["aria-valuenow"]).toBe(45);
 handlers.get("download-progress")?.({payload:{model_id:"taurscribe-actions-4b-q4",status:"error",downloaded_bytes:0,total_bytes:0}});await v.settle();
 expect(by(v,"actions-model-download")).toBeUndefined();expect(by(v,"actions-open-models")).toBeDefined();
});
test("double clicks start one job and leaving cancels that request",async()=>{
 const v=renderHook(()=>MeetingActionDrafts(props()));await v.settle();const click=by(v,"actions-generate").props.onClick;
 click();click();await v.settle();const jobs=calls.filter(c=>c.cmd==="generate_meeting_action_items");expect(jobs).toHaveLength(1);
 v.unmount();await v.settle();expect(calls.find(c=>c.cmd==="cancel_meeting_action_generation")?.args.requestId).toBe(jobs[0].args.requestId);
 work.resolve({items:[draft],discarded:0,passages:1});await v.settle();
});
test("progress is request scoped and drafts remain after failed acceptance",async()=>{
 const v=renderHook(()=>MeetingActionDrafts({...props(),onAccept:async()=>{throw new Error("Items changed");}}));await v.settle();
 by(v,"actions-generate").props.onClick();await v.settle();
 handlers.get("meeting-action-progress")?.({payload:{request_id:"old",passage:88,total:99}});await v.settle();expect(by(v,"actions-cancel")).toBeDefined();expect(nodes(v.handle.current).some(n=>typeof n.props?.children==="string"&&n.props.children.includes("88"))).toBe(false);
 work.resolve({items:[draft],discarded:1,passages:1});await v.settle();by(v,"actions-accept").props.onClick();await v.settle();
 expect(JSON.stringify(by(v,"actions-draft-error").props.children[0].props.children)).toContain("Items changed");by(v,"actions-draft-error-dismiss").props.onClick();await v.settle();expect(by(v,"actions-draft-error")).toBeUndefined();expect(by(v,"action-draft-0")).toBeDefined();
});
test("accepting merges drafts without replacing completed tasks or losing evidence",()=>{
 const done={...draft,id:"user_item",status:"done"};
 const result=mergeActionDrafts([done],[{...draft,task:"send proposal!"},{...draft,task:"Publish report"}]);
 expect(result).toHaveLength(2);expect(result[0]).toBe(done);expect(result[0].status).toBe("done");
 expect(result[1].evidence?.needs_review).toBe(false);expect(result[1].evidence?.quote).toBe(draft.evidence?.quote);
});
test("two people with the same task both stay when their drafts are added",()=>{
 const mine=(id:string,assignee:string,quote:string):ActionItem=>({...draft,id,task:"Fill in the survey",assignee,evidence:{...draft.evidence!,quote}});
 const priya=mine("nu_1","Priya","I will fill in the survey."),marcus=mine("nu_2","Marcus","I will fill it in too.");
 expect(mergeActionDrafts([],[priya,marcus]).map(a=>a.assignee)).toEqual(["Priya","Marcus"]);
 expect(mergeActionDrafts([priya],[marcus]).map(a=>a.assignee)).toEqual(["Priya","Marcus"]);
 // One named for both, with the same words: still two tasks.
 expect(mergeActionDrafts([],[mine("a","Priya","You two, fill it in."),mine("b","Marcus","You two, fill it in.")])).toHaveLength(2);
 expect(mergeActionDrafts([priya],[mine("nu_3","priya","again"),mine("nu_4","Unassigned","again")])).toHaveLength(1);
 // Found again after its owner was changed: the same words are the same task.
 expect(mergeActionDrafts([{...priya,assignee:"Alex"}],[priya])).toHaveLength(1);
});
test("only selected drafts are accepted, with the user's edited owner",async()=>{
 let accepted:ActionItem[]=[];
 const v=renderHook(()=>MeetingActionDrafts({...props(),onAccept:async a=>{accepted=a;}}));await v.settle();by(v,"actions-generate").props.onClick();await v.settle();
 work.resolve({items:[draft,{...draft,id:"nu_2",task:"Publish report"}],discarded:0,passages:1});await v.settle();
 expect(nodes(v.handle.current).some(n=>n.props?.["aria-label"]==="Draft 1 owner")).toBe(false);
 by(v,`meeting-action-drafts-edit-${draft.id}`).props.onClick();await v.settle();
 nodes(v.handle.current).find(n=>n.props?.["aria-label"]==="Draft 1 owner").props.onChange({target:{value:"Alice"}});await v.settle();
 by(v,`meeting-action-drafts-done-${draft.id}`).props.onClick();await v.settle();
 expect(nodes(v.handle.current).some(n=>n.props?.["aria-label"]==="Draft 1 owner")).toBe(false);
 nodes(by(v,"action-draft-1")).find(n=>n.type==="input"&&n.props.type==="checkbox").props.onChange();await v.settle();
 by(v,"actions-accept").props.onClick();await v.settle();expect(accepted).toHaveLength(1);expect(accepted[0].assignee).toBe("Alice");
});

test("drafts are grouped by who has to do them, you first and unclear last", () => {
  const item = (id: string, assignee: string): ActionItem => ({ id, task: id, assignee, status: "todo" });
  const groups = groupDrafts([item("a","Unassigned"), item("b","Speaker 3"), item("c","You"), item("d","Speaker 10"), item("e","Speaker 3")]);
  expect(groups.map(([owner]) => owner)).toEqual(["You", "Speaker 3", "Speaker 10", "Unassigned"]);
  expect(groups[1][1].map(r => r.index)).toEqual([1, 4]);
});

test("each draft says who said it and to whom", () => {
  const item = (assignee: string, speaker: string | null, kind: string): ActionItem => ({ id: "x", task: "t", assignee, status: "todo",
    evidence: { model: "m", turn_id: 1, start_ms: 0, quote: "q", deadline: null, kind, needs_review: true, speaker } });
  expect(draftOrigin(item("You", "Speaker 2", "requested"))).toBe("Speaker 2 asked you");
  expect(draftOrigin(item("Speaker 3", "Speaker 3", "committed"))).toBe("Speaker 3 said they'd do it");
  expect(draftOrigin(item("You", "You", "committed"))).toBe("You said you'd do it");
  expect(draftOrigin(item("Unassigned", "Speaker 1", "requested"))).toBe("Speaker 1 asked for this");
  expect(draftOrigin(item("Speaker 4", "Speaker 1", "tentative"))).toBe("Speaker 1 suggested it for Speaker 4");
  expect(draftOrigin(item("Sam", null, "requested"))).toBe("Request");
});

test("finding tasks waits until every speaker has a name", async () => {
  const unnamed = unnamedSpeakers([{speaker_id:"a",speaker_name:"Speaker 1",text:"hi",start_ms:0},{speaker_id:"b",speaker_name:"You"},{speaker_id:"c",speaker_name:"Sam"},{speaker_id:"background",speaker_name:"Background"},{speaker_id:"a",speaker_name:"Speaker 1",text:"the longer thing they said",start_ms:5000},{speaker_id:"d",speaker_name:"speaker 4"}]);
  expect(unnamed.map(s => s.name)).toEqual(["Speaker 1","speaker 4"]);
  expect(unnamed[0]).toMatchObject({ sample:"the longer thing they said", start_ms:5000 });
  const v=renderHook(()=>MeetingActionDrafts({...props(),unnamed,onNameSpeakers:async()=>{}}));await v.settle();
  expect(nodes(v.handle.current).some(n=>n.props?.["data-testid"]==="actions-generate")).toBe(false);
  expect(calls.some(c=>c.cmd==="generate_meeting_action_items")).toBe(false);
});

test("the find control sits on the Action items heading, with no empty card and no platform name", async () => {
  const v=renderHook(()=>MeetingActionDrafts({...props(),heading:"Action items · 0 of 1 done"}));await v.settle();
  const all=nodes(v.handle.current);
  expect(all.find(n=>n.type==="h3")?.props.children).toBe("Action items · 0 of 1 done");
  expect(all.some(n=>n.props?.className==="meeting-action-drafts")).toBe(false);
  expect(by(v,"actions-generate").props.children).toBe("Find action items");
  expect(JSON.stringify(all.map(n=>n.props?.title??"")).includes("Mac")).toBe(false);
  by(v,"actions-generate").props.onClick();await v.settle();
  expect(nodes(v.handle.current).some(n=>n.props?.className==="meeting-action-drafts")).toBe(true);
  v.unmount();
});

test("each per-meeting box in the meetings panel has its own key", () => {
  // Siblings sharing a key make React leave old copies on screen (the action
  // items box multiplied every redraw when it shared one with bookmarks).
  const fs = require("node:fs");
  const path = require("node:path");
  const source = ["MeetingDetail.tsx", "MeetingDetailSummaryTab.tsx", "MeetingDetailTranscriptTab.tsx", "MeetingDetailSpeakersTab.tsx"]
    .map(file => fs.readFileSync(path.join(import.meta.dir, "../../src/components", file), "utf8") as string)
    .join("\n");
  const keys = [...source.matchAll(/key=\{([^}]*(?:selected|meeting)\.id[^}]*)\}/g)].map(m => m[1]);
  expect(keys.length).toBeGreaterThanOrEqual(5);
  expect(new Set(keys).size).toBe(keys.length);
});
test("unnamed speakers open the naming dialog instead of jumping to the transcript", async () => {
  let opened = 0, seeks = 0;
  const unnamed = [{ speaker_id: "s2", name: "Speaker 2", sample: "Let's ship it", start_ms: 5000 }];
  const v = renderHook(() => MeetingActionDrafts({ ...props(), onSeek: () => { seeks++; }, unnamed, onNameSpeakers: async () => {}, onOpenSpeakerNaming: () => { opened++; } })); await v.settle();
  expect(by(v, "quick-speaker-names")).toBeUndefined();
  by(v, "actions-name-speakers").props.onClick();
  expect(opened).toBe(1); expect(seeks).toBe(0);
});

test("tasks that differ only by a vowel sign are different tasks", () => {
  const have = { ...draft, id: "a", task: "कम करो" };
  const result = mergeActionDrafts([have], [{ ...draft, id: "b", task: "काम करो" }, { ...draft, id: "c", task: "कम करो!" }]);
  expect(result.map(item => item.task)).toEqual(["कम करो", "काम करो"]);
  // The same accented word typed two ways is still one task.
  expect(mergeActionDrafts([{ ...draft, task: "Caf\u00e9 booking" }], [{ ...draft, id: "d", task: "Cafe\u0301 booking" }])).toHaveLength(1);
});
