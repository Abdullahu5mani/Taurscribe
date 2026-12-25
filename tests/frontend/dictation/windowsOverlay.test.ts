import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";
const deferred=()=>{let resolve!:(v:any)=>void;const promise=new Promise(r=>resolve=r);return{promise,resolve};};
let snapshot=deferred(),handler:(x:any)=>void=()=>{},calls:string[]=[];
const core={...await import("@tauri-apps/api/core")};
mock.module("@tauri-apps/api/core",()=>({...core,invoke:async(cmd:string)=>{calls.push(cmd);if(cmd==="get_overlay_state")return snapshot.promise;return;}}));
const events={...await import("@tauri-apps/api/event")};
mock.module("@tauri-apps/api/event",()=>({...events,listen:async(name:string,fn:any)=>{if(name==="overlay-state")handler=fn;return()=>{};}}));
mock.module("../../../src/dictation/useAudioWaveform",()=>({useAudioWaveform:()=>[0,0,0]}));
const {OverlayApp}=await import("../../../src/OverlayApp");
beforeEach(()=>{snapshot=deferred();calls=[];handler=()=>{};});
test("overlay recovers phase emitted before its listener was ready",async()=>{
 const v=renderHook(()=>OverlayApp());await v.settle();snapshot.resolve({phase:"transcribing",profile:"Work",queued:1});await v.settle();
 expect(v.handle.current.props.phase).toBe("transcribing");expect(v.handle.current.props.profile).toBe("Work");expect(v.handle.current.props.queued).toBe(1);
 expect(calls).toEqual(["get_overlay_state"]);
});
test("a delayed snapshot cannot replace a newer recording event",async()=>{
 const v=renderHook(()=>OverlayApp());await v.settle();handler({payload:{phase:"recording",queued:2}});snapshot.resolve({phase:"done",ms:800});await v.settle();
 expect(v.handle.current.props.phase).toBe("recording");expect(v.handle.current.props.queued).toBe(2);
});
test("unmount ignores an outstanding snapshot",async()=>{
 const v=renderHook(()=>OverlayApp());await v.settle();v.unmount();snapshot.resolve({phase:"done"});await v.settle();
 expect(v.handle.current).toBeNull(); // nothing drawn: the late snapshot never applied
});
test("a hidden overlay draws nothing, so reopening never shows the last result",async()=>{
 const v=renderHook(()=>OverlayApp());await v.settle();snapshot.resolve(null);await v.settle();
 handler({payload:{phase:"done",ms:640}});await v.settle();
 expect(v.handle.current.props.phase).toBe("done");
 handler({payload:{phase:"hidden"}});await v.settle();
 expect(v.handle.current).toBeNull();
 handler({payload:{phase:"recording"}});await v.settle();
 expect(v.handle.current.props.phase).toBe("recording");
});
