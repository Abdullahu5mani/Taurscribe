// Plain-language labels for the status row (Mic tab and the Files bottom bar).

/** "GPU" or "CPU" for the backend the speech model runs on ("Metal", "CUDA", "CPU pref"…); "" when unknown. */
export function computeLabel(backend: string): string {
  const b = backend.trim();
  if (!b || /^(unknown|loading)/i.test(b)) return "";
  return /cpu/i.test(b) ? "CPU" : "GPU";
}

/** The engine chip's state: "Ready", "Loading…", … (`phase` from App's record readiness). */
export function modelStateLabel(phase: string, mode: "mic" | "files"): string {
  switch (phase) {
    case "READY": return "Ready";
    case "LOADING": return "Loading…";
    case "RECORDING": return "Recording";
    case "PROCESSING": return "Transcribing…";
    case "NO MODEL": return "No model";
    default: return mode === "mic" ? "Loads when you record" : "Not loaded";
  }
}

/** The auto-unload pill: "Frees memory after 30 min idle". */
export function autoUnloadPillLabel(seconds: number): string {
  if (seconds === 0) return "Keeps model in memory";
  if (seconds === 1) return "Frees memory after each use";
  if (seconds < 60) return `Frees memory after ${seconds} s idle`;
  if (seconds < 3600) return `Frees memory after ${Math.round(seconds / 60)} min idle`;
  const h = Math.round(seconds / 3600);
  return `Frees memory after ${h} ${h === 1 ? "hour" : "hours"} idle`;
}
