import { afterEach, beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";
function deferred<T>() {let resolve!:(v:T)=>void;const promise=new Promise<T>(r=>resolve=r);return {promise,resolve};}
let load=deferred<any>(), volume=deferred<number>(), muted=deferred<boolean>();
let stored:Record<string,unknown>={};
const store={get:(key:string)=>key==="sound_volume"?volume.promise:muted.promise,set:async(key:string,value:unknown)=>{stored[key]=value;},save:async()=>{}};
const real={...await import("@tauri-apps/plugin-store")};
mock.module("@tauri-apps/plugin-store",()=>({...real,Store:{load:()=>load.promise}}));
const {useSounds}=await import("../../../src/dictation/useSounds");
const originalAudio=globalThis.Audio;
beforeEach(()=>{globalThis.Audio=class {constructor(_url:string){}} as any;load=deferred();volume=deferred();muted=deferred();stored={};});
afterEach(()=>{globalThis.Audio=originalAudio;});
test("muting before the settings store loads remains muted and is saved",async()=>{
  const h=renderHook(()=>useSounds());h.handle.current.setMuted(true);await h.settle();
  load.resolve(store);await h.settle();volume.resolve(.7);muted.resolve(false);await h.settle();
  expect(h.handle.current.muted).toBe(true);expect(stored.sound_muted).toBe(true);
});
test("late saved volume cannot overwrite a user's new volume",async()=>{
  const h=renderHook(()=>useSounds());load.resolve(store);await h.settle();
  h.handle.current.setVolume(.2);await h.settle();volume.resolve(.9);muted.resolve(false);await h.settle();
  expect(h.handle.current.volume).toBe(.2);expect(stored.sound_volume).toBe(.2);
});
test("untouched sound preferences still hydrate",async()=>{
  const h=renderHook(()=>useSounds());load.resolve(store);volume.resolve(.4);muted.resolve(true);await h.settle();
  expect(h.handle.current.volume).toBe(.4);expect(h.handle.current.muted).toBe(true);
});
