import {afterEach,beforeEach,expect,mock,test} from "bun:test";
import {renderHook} from "../hookHarness";
let row:any,calls:any[],fail=false;
let priorDocument:any;
beforeEach(()=>{priorDocument=(globalThis as any).document;(globalThis as any).document=undefined;});
afterEach(()=>{(globalThis as any).document=priorDocument;});
const realCore={...(await import("@tauri-apps/api/core"))};
mock.module("@tauri-apps/api/core",()=>({...realCore,convertFileSrc:(p:string)=>p,invoke:async(command:string,args:any)=>{
 calls.push({command,args});if(command==="get_transcript_history")return {...row};
 if(command==="revise_transcript_history"){if(fail)throw new Error("disk full");row.transcript=args.revision==="original"?row.original_transcript:args.revision==="cleaned"?row.cleaned_transcript:args.text;return row.transcript;}
 if(command==="retranscribe_transcript_history"){if(fail)throw new Error("disk full");return {transcript:"Asked again.",engine:"test",model_id:"granite-speech-5-nc"};}
 throw new Error(command);
}}));
const {TranscriptReview}=await import("../../../src/dictation/TranscriptReview");
const nodes=(root:any):any[]=>{if(!root||typeof root!=="object")return [];if(Array.isArray(root))return root.flatMap(nodes);return [root,...nodes(root.props?.children)];};
const by=(root:any,id:string)=>nodes(root).find(n=>n.props?.["data-testid"]===id);
beforeEach(()=>{calls=[];fail=false;row={id:1,created_at:"2026-10-25T12:00:00Z",transcript:"Buy apples.",original_transcript:"buy apples oranges spinach",cleaned_transcript:"Buy apples.",engine:"test"};});
test("review restores original, refreshes feed and only learns a correction after confirmation",async()=>{
 const remembered:any[]=[];let refreshed=0;
 const h=renderHook(()=>TranscriptReview({id:1,onClose:()=>{},onChanged:()=>{refreshed++;},onRemember:async pair=>{remembered.push(pair);}}));await h.settle();
 by(h.handle.current,"review-original").props.onClick();await h.settle();expect(row.transcript).toBe(row.original_transcript);expect(refreshed).toBe(1);expect(remembered).toHaveLength(0);
 by(h.handle.current,"review-edit").props.onChange({target:{value:"buy apples oranges Spinach"}});await h.settle();by(h.handle.current,"review-save").props.onClick();await h.settle();
 expect(by(h.handle.current,"review-heard").props.value).toBe("spinach");expect(remembered).toHaveLength(0);
 nodes(h.handle.current).find(n=>n.type==="form").props.onSubmit({preventDefault(){}});await h.settle();expect(remembered).toEqual([{soundsLike:"spinach",correct:"Spinach"}]);h.unmount();
});
test("failed review saves retain the draft and show an error",async()=>{
 const h=renderHook(()=>TranscriptReview({id:1,onClose:()=>{}}));await h.settle();by(h.handle.current,"review-edit").props.onChange({target:{value:"Keep my correction"}});await h.settle();fail=true;
 by(h.handle.current,"review-save").props.onClick();await h.settle();expect(row.transcript).toBe("Buy apples.");expect(by(h.handle.current,"review-edit").props.value).toBe("Keep my correction");expect(by(h.handle.current,"review-error").props.children).toContain("disk full");h.unmount();
});
test("an edit to an everyday word saves but is not offered as a rule",async()=>{
 const remembered:any[]=[];row.transcript="Put it over there.";
 const h=renderHook(()=>TranscriptReview({id:1,onClose:()=>{},onRemember:async pair=>{remembered.push(pair);return {vocabulary:null};}}));await h.settle();
 by(h.handle.current,"review-edit").props.onChange({target:{value:"Put it over their."}});await h.settle();by(h.handle.current,"review-save").props.onClick();await h.settle();
 expect(row.transcript).toBe("Put it over their.");expect(by(h.handle.current,"review-heard").props.value).toBe("");
 expect(nodes(h.handle.current).some(n=>typeof n.props?.children==="string"&&n.props.children.includes("everyday word"))).toBe(true);
 // Typing the pair by hand is refused too.
 by(h.handle.current,"review-heard").props.onChange({target:{value:"there"}});await h.settle();by(h.handle.current,"review-correct").props.onChange({target:{value:"their"}});await h.settle();
 nodes(h.handle.current).find(n=>n.type==="form").props.onSubmit({preventDefault(){}});await h.settle();
 expect(remembered).toHaveLength(0);expect(by(h.handle.current,"review-error").props.children).toContain("everyday word");h.unmount();
});
test("remembering a name reports the vocabulary term it added",async()=>{
 row.transcript="Ask Jinesh.";
 const h=renderHook(()=>TranscriptReview({id:1,onClose:()=>{},onRemember:async()=>({vocabulary:"Janesh"})}));await h.settle();
 by(h.handle.current,"review-edit").props.onChange({target:{value:"Ask Janesh."}});await h.settle();by(h.handle.current,"review-save").props.onClick();await h.settle();
 expect(by(h.handle.current,"review-heard").props.value).toBe("Jinesh.");
 nodes(h.handle.current).find(n=>n.type==="form").props.onSubmit({preventDefault(){}});await h.settle();
 expect(nodes(h.handle.current).some(n=>typeof n.props?.children==="string"&&n.props.children.includes("added “Janesh” to your vocabulary"))).toBe(true);h.unmount();
});
test("restoring a version, saving an edit, and re-transcribing send those commands",async()=>{
 row.review_audio_path="/clips/1.wav";
 const h=renderHook(()=>TranscriptReview({id:1,onClose:()=>{}}));await h.settle();
 by(h.handle.current,"review-original").props.onClick();await h.settle();
 expect(calls.filter(c=>c.command==="revise_transcript_history").at(-1).args).toEqual({id:1,revision:"original",text:null});
 by(h.handle.current,"review-cleaned").props.onClick();await h.settle();
 expect(calls.filter(c=>c.command==="revise_transcript_history").at(-1).args).toEqual({id:1,revision:"cleaned",text:null});
 by(h.handle.current,"review-edit").props.onChange({target:{value:"Buy pears."}});await h.settle();
 by(h.handle.current,"review-save").props.onClick();await h.settle();
 expect(calls.filter(c=>c.command==="revise_transcript_history").at(-1).args).toEqual({id:1,revision:"edited",text:"Buy pears."});
 await by(h.handle.current,"review-retranscribe").props.onClick();await h.settle();
 expect(calls.filter(c=>c.command==="retranscribe_transcript_history").map(c=>c.args)).toEqual([{id:1}]);
 expect(by(h.handle.current,"review-edit").props.value).toBe("Asked again.");
 h.unmount();
});
