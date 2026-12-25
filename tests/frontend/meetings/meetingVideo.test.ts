import { beforeEach, expect, mock, test } from "bun:test";
import { renderHook } from "../hookHarness";
import type { RecordingSource } from "../../../src/meetings/meetingImport";
const source=(path:string,offset:number,duration=5000):RecordingSource=>({path,name:path,offset_ms:offset,duration_ms:duration,recorded_start:null,recorded_end:null,timestamp_source:null,file_created_at:null,file_modified_at:null});
let allowed:RecordingSource[]=[];
const core={...await import("@tauri-apps/api/core")};
mock.module("@tauri-apps/api/core",()=>({...core,convertFileSrc:(p:string)=>p,invoke:async(cmd:string)=>{if(cmd==="get_meeting_video_sources")return allowed;throw new Error(cmd);}}));
const {MeetingVideo,videoAt}=await import("../../../src/meetings/MeetingVideo");
const nodes=(x:any):any[]=>!x||typeof x!=="object"?[]:Array.isArray(x)?x.flatMap(nodes):[x,...nodes(x.props?.children)];
const player=(h:any)=>nodes(h.handle.current).find(n=>n.type==="video");
beforeEach(()=>{allowed=[];});
test("joined recordings map word times into the correct original video",()=>{
 const sources=[source("audio.wav",0),source("first.MP4",5000),source("second.mov",10000)];
 expect(videoAt(sources,4999)).toBeUndefined();expect(videoAt(sources,5000)?.path).toBe("first.MP4");
 expect(videoAt(sources,9999)?.path).toBe("first.MP4");expect(videoAt(sources,10000)?.path).toBe("second.mov");expect(videoAt(sources,15000)).toBeUndefined();
});
test("video follows word seeking, speed and pause without a second audible stream",async()=>{
 allowed=[source("clip.mp4",5000)];let currentMs=6200,playing=false,rate=1,seekVersion=0;
 const h=renderHook(()=>MeetingVideo({meetingId:1,sources:allowed,currentMs,playing,playbackRate:rate,seekVersion}));await h.settle();
 const video={readyState:1,currentTime:0,playbackRate:1,muted:false,paused:true,pause(){this.paused=true;},async play(){this.paused=false;}};
 player(h).props.ref.current=video;player(h).props.onLoadedMetadata();
 expect(video.currentTime).toBe(1.2);expect(video.muted).toBe(true);expect(video.paused).toBe(true);
 currentMs=8500;playing=true;rate=1.5;h.rerender();await h.settle();
 expect(video.currentTime).toBe(3.5);expect(video.playbackRate).toBe(1.5);expect(video.paused).toBe(false);
 // Explicit word seeks must move even within the normal drift tolerance.
 currentMs=8600;seekVersion++;h.rerender();await h.settle();expect(video.currentTime).toBe(3.6);
 playing=false;h.rerender();await h.settle();expect(video.paused).toBe(true);
});
test("unsupported video reports a fallback without removing the transcript player",async()=>{
 allowed=[source("clip.mkv",0)];
 const h=renderHook(()=>MeetingVideo({meetingId:1,sources:allowed,currentMs:100,playing:false,playbackRate:1}));await h.settle();
 player(h).props.onError();await h.settle();
 expect(nodes(h.handle.current).find(n=>n.props?.role==="status").props.children).toContain("Audio and transcript still work");
});
