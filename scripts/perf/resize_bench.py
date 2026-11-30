"""Measures how smoothly the main window re-lays out while it is resized.

Drives a page over the Chrome DevTools Protocol: the Taurscribe app itself on
Windows (WebView2 started with --remote-debugging-port), or the dev preview
(http://localhost:1420/#preview/app?long) in headless Chrome. For each view it
sweeps the viewport width from wide to narrow and back at 60 steps a second,
like a window edge being dragged, and records:

  frames      rAF intervals: median / p95 / max ms, and dropped frames (each
              interval counts round(interval / frame) - 1 missed frames, the
              frame interval measured from rAF while the page is idle)
  long tasks  PerformanceObserver "longtask" (> 50 ms): count, total, max
  LoAF        long animation frames (> 50 ms) with their slowest script
  layout      Performance.getMetrics deltas: LayoutDuration, RecalcStyleDuration,
              ScriptDuration, TaskDuration (ms) and Layout / RecalcStyle counts
  react       commits seen by a stand-in DevTools hook during the sweep, their
              total and max render time (fiber actualDuration: dev builds
              only) and the components that re-rendered most

Usage (needs websocket-client, e.g. scripts/harness/.venv/bin/python):

  python scripts/perf/resize_bench.py --port 9333 --url "http://localhost:1420/#preview/app?long"
  python scripts/perf/resize_bench.py --port 9222            # the real app
  options: --views mic,meetings,... --runs 3 --wide 1400 --narrow 420
           --height 760 --seconds 2 --out results.json --trace-dir traces/

The page is reloaded before each view so every run starts from the same state.
React commit counts need the hook in place before React loads: it is added
with Page.addScriptToEvaluateOnNewDocument, which the reload picks up.
"""
from __future__ import annotations

import argparse
import json
import statistics
import threading
import time
import urllib.request
from pathlib import Path

import websocket

FRAME_MS = 1000 / 60

VIEWS = ["mic", "meetings", "meeting-summary", "meeting-transcript", "meeting-speakers", "files", "settings"]

# Installed before any page script runs. Stands in for React DevTools so React
# reports every commit (and, in dev builds, profiles render times).
COLLECTOR = r"""
(() => {
  if (window.__perfBench) return;
  const P = window.__perfBench = { recording: false };
  const reset = () => Object.assign(P, { commits: 0, commitMs: 0, maxCommitMs: 0, renders: {},
    frames: [], longtasks: [], loafs: [] });
  reset();
  P.reset = reset;
  const COMPONENT_TAGS = new Set([0, 1, 11, 14, 15]);
  const nameOf = (f) => {
    const t = f.type, e = f.elementType;
    return (t && (t.displayName || t.name)) || (t && t.render && (t.render.displayName || t.render.name))
      || (e && e.type && (e.type.displayName || e.type.name)) || "Anonymous";
  };
  // Counts components that rendered in this commit. A subtree whose child
  // pointer is shared with the previous tree was skipped by React entirely.
  const walk = (fiber) => {
    const stack = [fiber];
    while (stack.length) {
      const f = stack.pop();
      if (COMPONENT_TAGS.has(f.tag) && (f.flags & 1)) {
        const n = nameOf(f);
        P.renders[n] = (P.renders[n] || 0) + 1;
      }
      if (f.sibling) stack.push(f.sibling);
      if (f.child && (!f.alternate || f.child !== f.alternate.child)) stack.push(f.child);
    }
  };
  let nextId = 1;
  window.__REACT_DEVTOOLS_GLOBAL_HOOK__ = {
    supportsFiber: true, renderers: new Map(),
    inject(renderer) { const id = nextId++; this.renderers.set(id, renderer); return id; },
    onScheduleFiberRoot() {}, onCommitFiberUnmount() {}, onPostCommitFiberRoot() {}, checkDCE() {},
    setStrictMode() {},
    onCommitFiberRoot(_id, root) {
      if (!P.recording) return;
      const ms = root.current.actualDuration || 0;
      P.commits++; P.commitMs += ms; if (ms > P.maxCommitMs) P.maxCommitMs = ms;
      if (root.current.child) walk(root.current.child);
    },
  };
  const tick = (t) => { if (P.recording) P.frames.push(t); requestAnimationFrame(tick); };
  requestAnimationFrame(tick);
  try {
    new PerformanceObserver((list) => { if (P.recording) for (const e of list.getEntries()) P.longtasks.push(e.duration); })
      .observe({ type: "longtask" });
  } catch {}
  try {
    new PerformanceObserver((list) => {
      if (!P.recording) return;
      for (const e of list.getEntries()) {
        const s = [...(e.scripts || [])].sort((a, b) => b.duration - a.duration)[0];
        P.loafs.push({ duration: e.duration, blocking: e.blockingDuration, styleLayout: e.styleAndLayoutStart ? e.startTime + e.duration - e.styleAndLayoutStart : 0,
          script: s ? `${s.invoker || s.name} ${(s.sourceURL || "").split("/").pop()}:${s.sourceFunctionName || ""} ${Math.round(s.duration)}ms` : null });
      }
    }).observe({ type: "long-animation-frame" });
  } catch {}
})();
"""

# Puts the app on one view. Runs after the reload, once the test hooks exist.
SETUP = r"""
const view = %(view)s, meetingId = %(meeting)s;
const sleep = (ms) => new Promise(r => setTimeout(r, ms));
const until = async (fn, ms = 15000) => { const end = Date.now() + ms; while (Date.now() < end) { const v = fn(); if (v) return v; await sleep(100); } throw new Error("timed out: " + fn); };
const T = await until(() => window.__TAURSCRIBE_TEST__);
await sleep(600);
if (view === "settings") { T.openSettings(); await until(() => document.querySelector('[role="dialog"]')); await sleep(800); return "settings"; }
T.setNavMode(view.startsWith("meeting") ? "meetings" : view);
await sleep(800);
if (!view.startsWith("meeting-")) return view;
let id = meetingId;
if (id == null) {
  // The longest meeting, which usually has the longest transcript.
  const list = await window.__TAURI_INTERNALS__.invoke("list_meetings", { archived: false });
  id = [...list].sort((a, b) => (b.duration_ms || 0) - (a.duration_ms || 0))[0].id;
}
const card = await until(() => document.querySelector(`[data-testid="meetings-card-${id}"]`));
card.click();
await sleep(1500);
const tab = await until(() => document.querySelector(`[data-testid="meetings-tab-${view.slice(8)}"]`));
tab.click();
await sleep(1500);
const turns = document.querySelectorAll('#meetings-panel-transcript [data-turn], #meetings-panel-transcript p, #meetings-panel-transcript li').length;
return `${view} meeting=${id} transcript_nodes=${turns} dom_nodes=${document.getElementsByTagName("*").length}`;
"""


class Cdp:
    def __init__(self, ws_url: str):
        self.ws = websocket.create_connection(ws_url, timeout=600, suppress_origin=True, max_size=None)
        self.next_id = 0
        self.lock = threading.Lock()
        self.pending: dict[int, dict] = {}
        self.cond = threading.Condition()
        self.events: list[dict] = []
        threading.Thread(target=self._reader, daemon=True).start()

    def _reader(self):
        while True:
            try:
                msg = json.loads(self.ws.recv())
            except Exception:
                return
            with self.cond:
                if "id" in msg:
                    self.pending[msg["id"]] = msg
                else:
                    self.events.append(msg)
                self.cond.notify_all()

    def send(self, method: str, params: dict | None = None) -> int:
        with self.lock:
            self.next_id += 1
            mid = self.next_id
            self.ws.send(json.dumps({"id": mid, "method": method, "params": params or {}}))
        return mid

    def wait(self, mid: int, timeout: float = 120) -> dict:
        end = time.time() + timeout
        with self.cond:
            while mid not in self.pending:
                if not self.cond.wait(max(0.0, end - time.time())):
                    raise TimeoutError(f"no reply to {mid}")
            msg = self.pending.pop(mid)
        if "error" in msg:
            raise RuntimeError(msg["error"])
        return msg.get("result", {})

    def call(self, method: str, params: dict | None = None, timeout: float = 120) -> dict:
        return self.wait(self.send(method, params), timeout)

    def eval(self, expr: str, timeout: float = 120):
        res = self.call("Runtime.evaluate", {"expression": f"(async () => {{ {expr} }})()",
                                             "awaitPromise": True, "returnByValue": True}, timeout)
        if "exceptionDetails" in res:
            raise RuntimeError(res["exceptionDetails"].get("exception", {}).get("description") or res["exceptionDetails"])
        return res.get("result", {}).get("value")


def page_target(port: int) -> dict:
    pages = json.load(urllib.request.urlopen(f"http://127.0.0.1:{port}/json", timeout=5))
    return next(p for p in pages if p.get("type") == "page" and "overlay" not in p.get("url", "")
                and not p.get("url", "").startswith("devtools://"))


def metrics(cdp: Cdp) -> dict:
    return {m["name"]: m["value"] for m in cdp.call("Performance.getMetrics")["metrics"]}


def set_size(cdp: Cdp, width: int, height: int, wait: bool = True):
    mid = cdp.send("Emulation.setDeviceMetricsOverride",
                   {"width": int(width), "height": int(height), "deviceScaleFactor": 0, "mobile": False})
    if wait:
        cdp.wait(mid)
    return mid


def sweep(cdp: Cdp, wide: int, narrow: int, height: int, seconds: float):
    """Wide -> narrow -> wide at 60 steps a second, without waiting on the page."""
    steps = int(seconds * 60)
    widths = [wide + (narrow - wide) * i / steps for i in range(steps + 1)]
    widths += widths[-2::-1]
    ids = []
    start = time.perf_counter()
    for i, w in enumerate(widths):
        target = start + i / 60
        while time.perf_counter() < target:
            remaining = target - time.perf_counter()
            if remaining > 0.002:
                time.sleep(remaining - 0.0015)
        ids.append(set_size(cdp, round(w), height, wait=False))
    for mid in ids:
        cdp.wait(mid)


def frame_budget(cdp: Cdp) -> float:
    """The display's frame interval (ms), from rAF while the page is idle."""
    gaps = cdp.eval("const t = []; await new Promise(done => { const f = (now) => { t.push(now); t.length < 61 ? requestAnimationFrame(f) : done(); }; requestAnimationFrame(f); }); return t.slice(1).map((v, i) => v - t[i]);")
    return statistics.median(gaps)


def summarize(frames: list[float], longtasks: list[float], budget: float = FRAME_MS) -> dict:
    gaps = [b - a for a, b in zip(frames, frames[1:])]
    if not gaps:
        return {}
    gaps_sorted = sorted(gaps)
    return {
        "frames": len(gaps),
        "frame_p50": round(statistics.median(gaps), 1),
        "frame_p95": round(gaps_sorted[int(0.95 * (len(gaps) - 1))], 1),
        "frame_max": round(gaps_sorted[-1], 1),
        "dropped": sum(max(0, round(g / budget) - 1) for g in gaps),
        "over_33ms": sum(1 for g in gaps if g > 33.4),
        "budget_ms": round(budget, 2),
        "longtasks": len(longtasks),
        "longtask_ms": round(sum(longtasks)),
        "longtask_max": round(max(longtasks), 1) if longtasks else 0,
    }


def run_view(cdp: Cdp, view: str, args) -> dict:
    cdp.call("Emulation.setDeviceMetricsOverride", {"width": args.wide, "height": args.height, "deviceScaleFactor": 0, "mobile": False})
    cdp.call("Page.reload", {"ignoreCache": False})
    time.sleep(1.0)
    info = cdp.eval(SETUP % {"view": json.dumps(view), "meeting": json.dumps(args.meeting)}, timeout=60)
    # One untimed sweep first: fonts, lazy chunks and first-time layouts settle.
    sweep(cdp, args.wide, args.narrow, args.height, 0.5)
    time.sleep(0.8)
    budget = frame_budget(cdp)
    runs = []
    for r in range(args.runs):
        tracing = args.trace_dir and r == 0
        if tracing:
            cdp.events.clear()
            cdp.call("Tracing.start", {"transferMode": "ReportEvents", "traceConfig": {
                "includedCategories": ["devtools.timeline", "disabled-by-default-devtools.timeline", "blink.user_timing", "v8.execute", "disabled-by-default-devtools.timeline.frame"]
                + (["disabled-by-default-devtools.timeline.invalidationTracking"] if args.invalidations else [])}})
        cdp.eval("window.__perfBench.reset(); window.__perfBench.recording = true;")
        before = metrics(cdp)
        sweep(cdp, args.wide, args.narrow, args.height, args.seconds)
        time.sleep(0.6)  # the settle animations and debounced work after the drag
        after = metrics(cdp)
        data = cdp.eval("const P = window.__perfBench; P.recording = false; return { frames: P.frames, longtasks: P.longtasks, loafs: P.loafs, commits: P.commits, commitMs: P.commitMs, maxCommitMs: P.maxCommitMs, renders: P.renders };")
        if tracing:
            cdp.call("Tracing.end")
            end = time.time() + 60
            while time.time() < end and not any(e.get("method") == "Tracing.tracingComplete" for e in cdp.events):
                time.sleep(0.2)
            trace = [ev for e in cdp.events if e.get("method") == "Tracing.dataCollected" for ev in e["params"]["value"]]
            Path(args.trace_dir).mkdir(parents=True, exist_ok=True)
            Path(args.trace_dir, f"{args.label}-{view}.json").write_text(json.dumps({"traceEvents": trace}))
        d = lambda k: after.get(k, 0) - before.get(k, 0)
        row = summarize(data["frames"], data["longtasks"], budget)
        row.update({
            "layout_ms": round(d("LayoutDuration") * 1000), "layouts": int(d("LayoutCount")),
            "style_ms": round(d("RecalcStyleDuration") * 1000), "styles": int(d("RecalcStyleCount")),
            "script_ms": round(d("ScriptDuration") * 1000), "task_ms": round(d("TaskDuration") * 1000),
            "commits": data["commits"], "commit_ms": round(data["commitMs"], 1), "commit_max": round(data["maxCommitMs"], 1),
            "loafs": len(data["loafs"]),
            "top_renders": sorted(data["renders"].items(), key=lambda kv: -kv[1])[:8],
            "top_loaf_scripts": [l["script"] for l in sorted(data["loafs"], key=lambda l: -l["duration"])[:3] if l["script"]],
        })
        runs.append(row)
        time.sleep(0.5)
    numeric = [k for k, v in runs[0].items() if isinstance(v, (int, float))]
    median = {k: statistics.median(r[k] for r in runs) for k in numeric}
    return {"view": view, "info": info, "median": median, "runs": runs}


COLUMNS = [("frame_p50", "p50 ms"), ("frame_p95", "p95 ms"), ("frame_max", "max ms"), ("dropped", "dropped"),
           ("longtasks", "long tasks"), ("longtask_ms", "long ms"), ("layout_ms", "layout ms"), ("style_ms", "style ms"),
           ("script_ms", "script ms"), ("commits", "commits"), ("commit_ms", "commit ms")]


def table(results: list[dict]) -> str:
    lines = ["| view | " + " | ".join(c[1] for c in COLUMNS) + " |", "|---" * (len(COLUMNS) + 1) + "|"]
    for r in results:
        m = r["median"]
        lines.append(f"| {r['view']} | " + " | ".join(f"{m.get(k, 0):g}" for k, _ in COLUMNS) + " |")
    return "\n".join(lines)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--port", type=int, default=9222)
    ap.add_argument("--url", help="navigate here first (the dev preview); omit for the real app")
    ap.add_argument("--views", default=",".join(VIEWS))
    ap.add_argument("--runs", type=int, default=3)
    ap.add_argument("--wide", type=int, default=1400)
    ap.add_argument("--narrow", type=int, default=420)
    ap.add_argument("--height", type=int, default=760)
    ap.add_argument("--seconds", type=float, default=2.0, help="each direction of the sweep")
    ap.add_argument("--meeting", type=int, help="meeting id for the meeting-* views (default: the longest)")
    ap.add_argument("--label", default="run")
    ap.add_argument("--out", help="write all results as JSON here")
    ap.add_argument("--trace-dir", help="save a DevTools trace of each view's first run here")
    ap.add_argument("--invalidations", action="store_true", help="record why styles were invalidated in the trace (slow)")
    args = ap.parse_args()

    cdp = Cdp(page_target(args.port)["webSocketDebuggerUrl"])
    cdp.call("Page.enable")
    cdp.call("Performance.enable", {"timeDomain": "timeTicks"})
    cdp.call("Page.addScriptToEvaluateOnNewDocument", {"source": COLLECTOR})
    if args.url:
        cdp.call("Page.navigate", {"url": args.url})
        time.sleep(2)
    results = []
    for view in args.views.split(","):
        res = run_view(cdp, view, args)
        print(f"{view}: {res['info']}", flush=True)
        m = res["runs"][0]
        print(f"   renders: {m['top_renders']}\n   loaf: {m['top_loaf_scripts']}", flush=True)
        results.append(res)
    cdp.call("Emulation.clearDeviceMetricsOverride")
    print()
    print(table(results))
    if args.out:
        Path(args.out).write_text(json.dumps({"label": args.label, "args": vars(args), "results": results}, indent=1))


if __name__ == "__main__":
    main()
