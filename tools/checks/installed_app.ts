// Installs Taurscribe the way a user does, uses it, and uninstalls it again.
//
//   bun tools/checks/installed_app.ts <installer .exe|.deb|.dmg> <models folder> [output folder]
//
// Only for a throwaway machine: it uses the app's real folders. It refuses to
// run outside CI, or where Taurscribe already has data. Screenshots, the app's
// log and results.json go to the output folder.
//
// Windows drives the window through WebView2's debugging port and Linux through
// WebKitWebDriver. macOS has neither, so there it checks the command line only.
import { spawn, spawnSync } from "node:child_process";
import { appendFileSync, cpSync, existsSync, mkdirSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { homedir } from "node:os";
import { join, resolve } from "node:path";

const [installerArg, modelArg, outArg = "installed-app-report"] = process.argv.slice(2);
if (!installerArg || !modelArg) throw new Error("usage: installed_app.ts <installer> <models folder> [output folder]");
const installer = resolve(installerArg), models = resolve(modelArg), out = resolve(outArg);
const os = process.platform as "win32" | "linux" | "darwin";
const sample = resolve(import.meta.dirname, "../../taurscribe-runtime/samples/jfk.wav");
const local = os === "win32" ? process.env.LOCALAPPDATA! : os === "darwin" ? join(homedir(), "Library/Application Support") : join(homedir(), ".local/share");
const data = join(local, "Taurscribe");
const settingsFile = join(os === "win32" ? process.env.APPDATA! : local, "taurscribe", "settings.json");
const hasWindowControl = os !== "darwin";

if (process.env.CI !== "true") throw new Error("This installs and uninstalls the real app. It only runs on a CI machine.");
if (existsSync(data) || existsSync(settingsFile)) throw new Error(`Taurscribe already has data here (${data}).`);
mkdirSync(out, { recursive: true });

const sleep = (ms: number) => new Promise(done => setTimeout(done, ms));
async function until<T>(what: string, seconds: number, check: () => T | Promise<T>): Promise<NonNullable<T>> {
  const end = Date.now() + seconds * 1000;
  let last: unknown;
  while (Date.now() < end) {
    try { const value = await check(); if (value) return value as NonNullable<T>; last = value; } catch (error) { last = error; }
    await sleep(400);
  }
  throw new Error(`${what}: not within ${seconds} s (last: ${String(last).slice(0, 300)})`);
}
function run(command: string, args: string[], seconds = 120) {
  const result = spawnSync(command, args, { encoding: "utf8", timeout: seconds * 1000, env: process.env, maxBuffer: 64 << 20 });
  if (result.error || result.status !== 0) throw new Error(`${command} ${args.join(" ")} → ${result.error ?? result.status}\n${result.stdout}\n${result.stderr}`.slice(0, 1500));
  return result.stdout;
}

// ── Installing ──────────────────────────────────────────────────────────────
let exe = "";
function findExe() {
  if (os === "win32") return readdirSync(data).filter(f => f.toLowerCase() === "taurscribe.exe").map(f => join(data, f))[0] ?? "";
  if (os === "darwin") return "/Applications/Taurscribe.app/Contents/MacOS/taurscribe";
  return run("dpkg", ["-L", "taurscribe"]).split("\n").find(f => /^\/usr\/bin\/.+/.test(f)) ?? "";
}
async function install() {
  if (os === "win32") run(installer, ["/S"], 300);
  else if (os === "linux") run("sudo", ["apt-get", "install", "-y", "--reinstall", installer], 300);
  else {
    const volume = run("hdiutil", ["attach", "-nobrowse", installer]).match(/\/Volumes\/.+/)![0].trim();
    run("rm", ["-rf", "/Applications/Taurscribe.app"]);
    run("ditto", [join(volume, "Taurscribe.app"), "/Applications/Taurscribe.app"]);
    run("hdiutil", ["detach", volume]);
  }
  exe = await until("the installed program", 60, () => { const path = findExe(); return path && existsSync(path) ? path : ""; });
}
async function uninstall() {
  if (os === "win32") run(join(data, "uninstall.exe"), ["/S"]);
  else if (os === "linux") run("sudo", ["apt-get", "remove", "-y", "taurscribe"]);
  else run("rm", ["-rf", "/Applications/Taurscribe.app"]);
  await until("the program to be removed", 60, () => !existsSync(exe));
}

// ── The running app ─────────────────────────────────────────────────────────
type Window = { js<T>(body: string): Promise<T>; png(): Promise<Buffer>; close(force: boolean): Promise<void> };
let page: Window | null = null;
const cli = (...args: string[]) => run(exe, args, 400);
const status = () => JSON.parse(cli("status", "--json")) as { running: boolean; ui_ready?: boolean };

async function openWindows(): Promise<Window> {
  const port = 9333, browserArgs = `--remote-debugging-port=${port} --remote-allow-origins=*`;
  // Windows on ARM ignores the environment variable, so set WebView2's policy as well.
  run("reg", ["add", "HKLM\\SOFTWARE\\Policies\\Microsoft\\Edge\\WebView2\\AdditionalBrowserArguments", "/v", "taurscribe.exe", "/t", "REG_SZ", "/d", browserArgs, "/f"]);
  spawn(exe, [], { detached: true, stdio: "ignore",
    env: { ...process.env, WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: browserArgs } }).unref();
  const target = await until("the app's window", 90, async () => {
    const list = await (await fetch(`http://127.0.0.1:${port}/json`)).json() as Array<{ type: string; url: string; webSocketDebuggerUrl: string }>;
    return list.find(t => t.type === "page" && !/overlay|about:blank/.test(t.url));
  });
  const socket = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((ok, fail) => { socket.onopen = ok; socket.onerror = fail; });
  let last = 0;
  const waiting = new Map<number, (reply: any) => void>();
  socket.onmessage = event => { const reply = JSON.parse(String(event.data)); waiting.get(reply.id)?.(reply); waiting.delete(reply.id); };
  const send = (method: string, params = {}) => Promise.race([
    new Promise<any>(done => { const id = ++last; waiting.set(id, done); socket.send(JSON.stringify({ id, method, params })); }),
    sleep(30_000).then(() => { throw new Error(`${method} got no answer`); }),
  ]);
  return {
    async js(body) {
      const { result } = await send("Runtime.evaluate", { expression: `(() => { ${body} })()`, returnByValue: true });
      if (result.exceptionDetails) throw new Error(result.exceptionDetails.exception?.description ?? "script failed");
      return result.result.value;
    },
    png: async () => Buffer.from((await send("Page.captureScreenshot", { format: "png" })).result.data, "base64"),
    close: async force => { socket.close(); spawnSync("taskkill", ["/IM", "taurscribe.exe", ...(force ? ["/F"] : [])]); },
  };
}

async function openLinux(): Promise<Window> {
  const base = "http://127.0.0.1:4444";
  const driver = spawn("WebKitWebDriver", ["--port=4444"], { stdio: "ignore", env: { ...process.env, TAURI_AUTOMATION: "true", TAURI_WEBVIEW_AUTOMATION: "true" } });
  const call = async (method: string, path: string, body?: unknown) => {
    const reply = await (await fetch(base + path, { method, body: body === undefined ? undefined : JSON.stringify(body), signal: AbortSignal.timeout(90_000) })).json() as { value: any };
    if (reply.value?.error) throw new Error(`${reply.value.error}: ${reply.value.message}`);
    return reply.value;
  };
  await until("WebKitWebDriver", 20, () => call("GET", "/status"));
  const { sessionId } = await call("POST", "/session", { capabilities: { alwaysMatch: { "webkitgtk:browserOptions": { binary: exe, args: [] } } } });
  return {
    js: body => call("POST", `/session/${sessionId}/execute/sync`, { script: body, args: [] }),
    png: async () => Buffer.from(await call("GET", `/session/${sessionId}/screenshot`), "base64"),
    close: async () => { spawnSync("pkill", ["-TERM", "-f", exe]); await sleep(1500); driver.kill(); },
  };
}

async function open() {
  if (os === "win32") page = await openWindows();
  else if (os === "linux") page = await openLinux();
  else run("open", ["-a", "/Applications/Taurscribe.app"]);
  await until("the window to be ready", 120, () => status().ui_ready);
}
/** `force`: closing the window only hides it in the tray until close_behavior is "quit". */
async function quit(force = false) {
  if (page) await page.close(force); else spawnSync("pkill", ["-TERM", "-f", exe]);
  page = null;
  await until("the app to quit", 30, () => !status().running);
}
let shots = 0;
async function shot(name: string) {
  const file = join(out, `${String(++shots).padStart(2, "0")}-${name}.png`);
  if (page) writeFileSync(file, await page.png());
  else spawnSync("screencapture", ["-x", file]);
}
const click = (selector: string) => page!.js<boolean>(`const e = document.querySelector(${JSON.stringify(selector)}); if (!e || e.disabled) return false; e.click(); return true;`);
const text = () => page!.js<string>("return document.body.innerText;");
async function noCrashScreen(where: string) {
  if (/something went wrong/i.test(await text())) throw new Error(`${where} shows the crash screen`);
}

// ── The checks ──────────────────────────────────────────────────────────────
const results: Array<{ name: string; ok: boolean; seconds: number; error?: string }> = [];
/** Runs one check. A failed one is noted; the rest still run unless `stop`. */
async function check(name: string, body: () => unknown, stop = false) {
  const start = Date.now();
  let error: string | undefined;
  try { await body(); } catch (e) { error = String((e as Error).message ?? e); await shot(`FAILED-${name.replace(/\W+/g, "-")}`).catch(() => {}); }
  const seconds = Math.round((Date.now() - start) / 100) / 10;
  results.push({ name, ok: !error, seconds, error });
  console.log(`${error ? "FAIL" : "ok  "} ${name} (${seconds} s)${error ? `\n     ${error}` : ""}`);
  if (error && stop) throw new Error(`stopped after: ${name}`);
}
/** A forced quit during a save can leave an empty settings file, so wait until it has stopped changing. */
async function settingsSaved() {
  if (!existsSync(settingsFile)) return;
  let before = "";
  await until("the settings to be saved", 30, async () => {
    const now = readFileSync(settingsFile, "utf8");
    JSON.parse(now);
    const same = now === before;
    before = now;
    if (!same) await sleep(1500);
    return same;
  });
}
const wizardStep = () => page!.js<string | null>("return document.querySelector('.wz-panel')?.dataset.testid ?? null;");

async function checks() {
  await check("the installer installs the app", install, true);
  await check("the command line answers", () => {
    if (!/\d+\.\d+\.\d+/.test(cli("--version"))) throw new Error("no version");
    if (status().running) throw new Error("the app was already running");
  });
  await check("the app opens on a new computer", open, true);

  if (hasWindowControl) {
    await check("setup goes from start to finish", async () => {
      await until("the first setup step", 30, wizardStep);
      const seen: string[] = [];
      for (let i = 0; i < 14; i++) {
        const step = await wizardStep();
        if (!step) throw new Error(`setup closed early after ${seen.join(", ")}`);
        seen.push(step);
        await sleep(600);
        await noCrashScreen(step);
        await shot(step);
        if (step.endsWith("-try")) break;
        // The model test's main button runs it, which needs the big downloads.
        if (!await click(step.endsWith("-benchmark") ? "#wizard-bench-skip" : ".wz-nav .wz-btn--primary")) throw new Error(`${step} has no working Continue button`);
        await until(`the step after ${step}`, 20, async () => (await wizardStep()) !== step);
      }
      console.log(`     steps: ${seen.join(", ")}`);
      if (!seen.some(s => s.endsWith("-sync"))) throw new Error("the sync step never showed");
      await click("#wizard-ready-skip-btn");
      await until("setup to close", 20, async () => !(await wizardStep()));
    });
    // Before the forced quit below: setup closes a moment before this is on disk.
    await check("finishing setup is remembered", () => until("setup_complete in the settings file", 10, () => JSON.parse(readFileSync(settingsFile, "utf8")).setup_complete === true));
  } else await check("a picture of the first screen", () => shot("first-screen"));
  await check("the app quits", async () => { await settingsSaved(); await quit(true); }, true);

  // A small speech model and the speaker models, so the rest doesn't wait for the big downloads.
  cpSync(models, join(data, "models"), { recursive: true });
  const settings = existsSync(settingsFile) ? JSON.parse(readFileSync(settingsFile, "utf8")) : {};
  mkdirSync(join(settingsFile, ".."), { recursive: true });
  writeFileSync(settingsFile, JSON.stringify({ ...settings, setup_complete: true, active_engine: "whisper", whisper_model: "tiny",
    load_model_on_launch: false, meeting_detection_enabled: false, auto_record_meetings: false, close_behavior: "quit", start_hidden: false }));

  await check("the app opens again", open, true);
  if (hasWindowControl) {
    await check("setup does not come back", async () => { if (await wizardStep()) throw new Error("setup is showing again"); await shot("main"); });
    await check("every settings page opens", async () => {
      await click("#settings-open-btn");
      const count = await until("the settings list", 20, () => page!.js<number>("return document.querySelectorAll('.settings-nav-btn').length;"));
      for (let i = 0; i < count; i++) {
        const name = await page!.js<string>(`const b = document.querySelectorAll('.settings-nav-btn')[${i}]; b.click(); return b.innerText.trim();`);
        await sleep(900);
        await noCrashScreen(name);
        await shot(`settings-${name.replace(/\W+/g, "-")}`);
      }
      if (count < 9) throw new Error(`only ${count} settings pages`);
      await click("#settings-close-btn");
    });
  }
  const said = /country can do for you/i, title = "Install test recording";
  const meetings = () => cli("history", "--kind", "meeting");
  await check("an audio file is transcribed", () => { const heard = cli("transcribe", sample); console.log(`     ${heard.trim().slice(0, 160)}`); if (!said.test(heard)) throw new Error("wrong words"); });
  // `transcribe` only prints the words; an imported recording is saved.
  await check("a recording is imported as a meeting", () => {
    const { meeting_id: id } = JSON.parse(cli("import-meeting", sample, "--title", title, "--json").trim().split("\n").at(-1)!);
    const meeting = cli("meeting", String(id));
    console.log(`     ${meeting.trim().replace(/\s+/g, " ").slice(0, 300)}`);
    if (!said.test(meeting.replace(/\s+/g, " "))) throw new Error("wrong words");
  });
  await check("it is in the list of meetings", () => { if (!meetings().includes(title)) throw new Error("not in the list"); });
  await check("the command line finds it", () => { if (!/for your country/i.test(cli("search", "country"))) throw new Error("search found nothing"); });
  if (hasWindowControl) await check("search in the window finds it", async () => {
    await click("[data-testid=library-search-open]");
    await until("the search box", 15, () => page!.js("return !!document.querySelector('#library-query');"));
    await page!.js(`const box = document.querySelector('#library-query');
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(box, 'country');
      box.dispatchEvent(new Event('input', { bubbles: true })); return true;`);
    await until("a result", 20, () => page!.js("return /for your country/i.test(document.querySelector('#library-search-dialog')?.innerText ?? '');"));
    await shot("search");
  });
  await check("closing the window quits the app", () => quit(), true);

  await check("installing over the top keeps everything", async () => {
    await install();
    await open();
    if (hasWindowControl && await wizardStep()) throw new Error("setup came back");
    if (!meetings().includes(title)) throw new Error("the meeting is gone");
    await shot("after-reinstall");
    await quit();
  });
  await check("uninstalling removes the app and keeps the transcripts", async () => {
    await uninstall();
    const left = readdirSync(data);
    if (!left.some(f => f.endsWith(".db"))) throw new Error(`the history file is gone; left: ${left.join(", ")}`);
  });
  // Test machines often have AVX-512 themselves, so a build that needs it can pass here and crash on other PCs.
  await check("the speech engine does not need a newer processor", () => {
    const logs = join(data, "logs");
    const text = readdirSync(logs).filter(f => statSync(join(logs, f)).isFile()).map(f => readFileSync(join(logs, f), "utf8")).join("\n");
    if (/AVX512\w* = 1/.test(text)) throw new Error("it was built with AVX-512");
  });
  await check("the app's log has no crash", () => {
    const logs = join(data, "logs");
    const bad = readdirSync(logs).filter(f => statSync(join(logs, f)).isFile() && /panicked at/.test(readFileSync(join(logs, f), "utf8")));
    if (bad.length) throw new Error(`a crash is noted in ${bad.join(", ")}`);
  });
}

let stopped = "";
try { await checks(); } catch (error) { stopped = String((error as Error).message ?? error); console.log(stopped); }
if (existsSync(join(data, "logs"))) cpSync(join(data, "logs"), join(out, "app-logs"), { recursive: true });
writeFileSync(join(out, "results.json"), JSON.stringify(results, null, 2));
const failed = results.filter(r => !r.ok);
const table = ["| | Check | Time |", "|---|---|---|", ...results.map(r => `| ${r.ok ? "✅" : "❌"} | ${r.name}${r.error ? `<br>${r.error.split("\n")[0].replaceAll("|", "/")}` : ""} | ${r.seconds} s |`)].join("\n");
if (process.env.GITHUB_STEP_SUMMARY) appendFileSync(process.env.GITHUB_STEP_SUMMARY, `### ${process.env.APP_NAME ?? os}\n\n${table}\n\n${stopped}\n`);
console.log(`${results.length - failed.length} of ${results.length} checks passed`);
process.exit(failed.length || stopped ? 1 : 0);
