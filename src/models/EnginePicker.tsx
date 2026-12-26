import { createPortal } from "react-dom";
import { popoverPosition } from "../shared/popoverPosition";
import { useState, useLayoutEffect, useRef, useCallback } from "react";
import { useDialogFocus } from "../shared/useDialogFocus";
import { useDismissOnOutside } from "../shared/useDismissOnOutside";
import { EXIT_MS, prefersReducedMotion } from "../shared/usePresence";
import type { ASREngine } from "./useEngineSwitch";
import type { ModelInfo, GraniteModelInfo, Cohere2ModelInfo } from "./useModels";
import type { DownloadProgress } from "../settings/types";
import { beautifyModelName, formatSize } from "./modelDisplay";
import { whisperListId } from "./engineUtils";
import type { DownloadableModel } from "../settings/types";
import type { SpeechChoice } from "./speechChoices";
import "./EnginePicker.css";

interface EnginePickerProps {
  activeEngine: ASREngine;
  loadedEngine: ASREngine | null;
  loadedModelId?: string | null;
  loadingTargetEngine: ASREngine | null;
  models: ModelInfo[];
  currentModel: string | null;
  graniteModels: GraniteModelInfo[];
  currentGraniteModel: string | null;
  cohere2Models: Cohere2ModelInfo[];
  currentCohere2Model: string | null;
  downloadProgress: Record<string, DownloadProgress>;
  isWhisperDownloading: boolean;
  isGraniteDownloading: boolean;
  isCohere2Downloading: boolean;
  disabled: boolean;
  onSelectWhisperModel: (id: string) => void;
  onSelectGraniteModel: (id: string) => void;
  onSelectCohere2Model: (id: string) => void;
  onUnload: () => void;
  unloadDisabled?: boolean;
  onOpenDownloads: (engine: ASREngine) => void;
  onClose: () => void;
  /** The speech choices for this computer ("Fast", "Most accurate", "More languages"), listed first under those names. */
  choices?: SpeechChoice[];
  /** The other current models (Settings › More models), for their size and inline download. */
  moreModels?: DownloadableModel[];
  /** Download a model that isn't on this computer yet, without leaving the picker. */
  onDownload?: (id: string, name: string) => void;
  onCancelDownload?: (id: string) => void;
}

const ENGINE_META: Record<ASREngine, { label: string; color: string; blurb: string }> = {
  // Same words as the catalog's taglines (src/models/modelCatalog.json).
  whisper: { label: "Whisper", color: "rgb(var(--ink-rgb))", blurb: "About 100 languages" },
  granite: { label: "Granite", color: "rgb(var(--ink-rgb))", blurb: "Quickest for English" },
  cohere2: { label: "Cohere Transcribe", color: "rgb(var(--ink-rgb))", blurb: "Accurate, 14 languages" },
};

const ENGINES: ASREngine[] = ["whisper", "granite", "cohere2"];

/** Download states in which the model is still on its way. */
const DOWNLOADING = ["starting", "downloading", "copying", "extracting", "verifying", "finalizing"];

/** Matches the exit animation (--motion-out) in EnginePicker.css. */
const CLOSE_MS = EXIT_MS;

/**
 * Speech model picker, anchored above the engine chip. One flat list; only an
 * engine with several models on disk opens a second list, which slides in
 * sideways. The popover resizes smoothly to fit each view and animates in and out.
 */
export function EnginePicker(props: EnginePickerProps) {
  const {
    activeEngine, loadedEngine, loadedModelId, loadingTargetEngine,
    models, currentModel, graniteModels, currentGraniteModel, cohere2Models, currentCohere2Model,
    isWhisperDownloading, isGraniteDownloading, isCohere2Downloading,
    disabled,
    onSelectWhisperModel, onSelectGraniteModel, onSelectCohere2Model,
    onUnload, onOpenDownloads, onClose,
    choices = [], moreModels = [], onDownload, onCancelDownload, downloadProgress,
  } = props;

  const [drilled, setDrilled] = useState<ASREngine | null>(null);
  const [direction, setDirection] = useState<"forward" | "back">("forward");
  const [closing, setClosing] = useState(false);
  const [height, setHeight] = useState<number | null>(null);
  const [position, setPosition] = useState<ReturnType<typeof popoverPosition> | null>(null);
  const viewRef = useRef<HTMLDivElement>(null);

  const close = useCallback(() => {
    if (closing) return;
    setClosing(true);
    setTimeout(onClose, prefersReducedMotion() ? 0 : CLOSE_MS);
  }, [closing, onClose]);

  const open = (engine: ASREngine) => {
    setDirection("forward");
    setDrilled(engine);
  };
  const back = () => {
    setDirection("back");
    setDrilled(null);
  };

  const dialogRef = useDialogFocus(() => { if (drilled) back(); else close(); });

  useDismissOnOutside(dialogRef, close, { ignoreSelector: "#engine-chip-button" });

  // The popover's height follows the current view, animated by CSS.
  useLayoutEffect(() => {
    const el = viewRef.current;
    if (!el) return;
    const measure = () => setHeight(el.offsetHeight);
    measure();
    const ro = new ResizeObserver(measure);
    ro.observe(el);
    return () => ro.disconnect();
  }, [drilled]);

  useLayoutEffect(() => {
    if (!dialogRef.current || !viewRef.current) return;
    const place = () => {
      const anchor = document.getElementById("engine-chip-button");
      if (!anchor || !viewRef.current) return;
      setPosition(popoverPosition(anchor.getBoundingClientRect(), height ?? viewRef.current.offsetHeight,
        { width: window.innerWidth, height: window.innerHeight }));
    };
    place();
    window.addEventListener("resize", place);
    window.addEventListener("scroll", place, true);
    return () => { window.removeEventListener("resize", place); window.removeEventListener("scroll", place, true); };
  }, [height, drilled, dialogRef]);

  /** The models on this computer for one engine, as the drill-down lists them. */
  const installedFor = (engine: ASREngine) => engine === "whisper"
    ? models.map(m => ({ id: m.id, name: beautifyModelName(m.display_name), size: formatSize(m.size_mb), selected: m.id === currentModel }))
    : engine === "granite"
      ? graniteModels.map(m => ({ id: m.id, name: beautifyModelName(m.display_name), size: formatSize(m.size_mb), selected: m.id === (currentGraniteModel ?? graniteModels[0]?.id) }))
      : cohere2Models.map(m => ({ id: m.id, name: m.display_name, size: formatSize(m.size_mb), selected: m.id === (cohere2Models.some(x => x.id === currentCohere2Model) ? currentCohere2Model : cohere2Models[0]?.id) }));
  const select = (engine: ASREngine, id: string) => {
    if (engine === "whisper") onSelectWhisperModel(id);
    else if (engine === "granite") onSelectGraniteModel(id);
    else onSelectCohere2Model(id);
  };
  const engineDownloading = { whisper: isWhisperDownloading, granite: isGraniteDownloading, cohere2: isCohere2Downloading };
  const typeOf: Record<ASREngine, DownloadableModel["type"]> = { whisper: "Whisper", granite: "Granite", cohere2: "Cohere" };
  // Whisper lists its models as "large-v3-turbo"; the catalog says "whisper-large-v3-turbo".
  const isModel = (engine: ASREngine, listId: string, catalogId: string) =>
    engine === "whisper" ? whisperListId(catalogId) === listId : listId === catalogId;

  // One flat list. The choices for this computer come first under their plain
  // names; a choice stands for its own model, so when only another model of
  // that engine is on disk (an older Whisper, say) the choice offers its
  // download and the model on disk gets a row of its own. Then any other
  // engine with a model on disk. Before the choices are known, every engine.
  type EngineRow = { engine: ASREngine; title: string; offer?: DownloadableModel; recommended: boolean; installed: ReturnType<typeof installedFor> };
  const engineRows: EngineRow[] = [];
  const otherInstalled: { engine: ASREngine; row: ReturnType<typeof installedFor>[number] }[] = [];
  for (const c of choices) {
    const installed = installedFor(c.engine);
    const hasOwn = installed.some(r => isModel(c.engine, r.id, c.model.id));
    engineRows.push({ engine: c.engine, title: c.title, offer: c.model, recommended: c.recommended, installed: hasOwn ? installed : [] });
    if (!hasOwn) otherInstalled.push(...installed.map(row => ({ engine: c.engine, row })));
  }
  for (const e of ENGINES.filter(e => !choices.some(c => c.engine === e))) {
    const installed = installedFor(e);
    // Granite is no longer offered, only listed where it is downloaded.
    if ((choices.length > 0 || e === "granite") && installed.length === 0) continue;
    engineRows.push({ engine: e, title: ENGINE_META[e].label, offer: moreModels.find(m => m.type === typeOf[e]), recommended: false, installed });
  }
  const modelLoaded = (engine: ASREngine, row: { id: string; selected: boolean }) =>
    loadedEngine === engine && !loadingTargetEngine && (loadedModelId == null ? row.selected : row.id === loadedModelId);
  const engineRowStyle = (delay: string, color: string): React.CSSProperties & { "--engine-color": string } => ({
    animationDelay: delay, "--engine-color": color,
  });

  const EngineModelList = (engine: ASREngine) => {
    const meta = ENGINE_META[engine];
    const rows = installedFor(engine);
    const isDownloading = engineDownloading[engine];
    const isLoadingThis = loadingTargetEngine === engine;

    return (
      <>
        <div className="ep-header">
          <button type="button" id="ep-back-btn" data-testid="ep-back-btn" className="ep-back" onClick={back} aria-label="Back to engine list">
            <svg width="14" height="14" viewBox="0 0 14 14" aria-hidden="true"><path d="M8.5 3L4.5 7l4 4" stroke="currentColor" strokeWidth="1.6" fill="none" strokeLinecap="round" strokeLinejoin="round" /></svg>
          </button>
          <span className="ep-dot" style={{ background: meta.color }} />
          <span className="ep-title">{meta.label}</span>
        </div>
        <div id="ep-models-list" data-testid="ep-models-list" className="ep-models" role="radiogroup" aria-label={`${meta.label} models`}>
          {rows.length === 0 ? (
            <button
              type="button"
              id={`ep-download-${engine}-btn`}
              data-testid={`ep-download-${engine}-btn`}
              className="ep-model-row ep-model-row--empty"
              onClick={() => { onOpenDownloads(engine); close(); }}
              aria-label={`Open settings to download ${engine} model`}
            >
              {isDownloading ? "Downloading…" : "No model yet · Download in Settings"}
            </button>
          ) : rows.map((r, i) => (
            <button
              key={r.id}
              type="button"
              id={`ep-model-row-${r.id}`}
              data-testid={`ep-model-row-${r.id}`}
              role="radio"
              aria-checked={r.selected}
              aria-label={`Select model ${r.name}, size ${r.size}${modelLoaded(engine, r) ? ", loaded" : ""}`}
              className={`ep-model-row${r.selected ? " ep-model-row--selected" : ""}`}
              style={{ animationDelay: `${40 + i * 28}ms` }}
              disabled={disabled}
              onClick={() => { select(engine, r.id); close(); }}
            >
              <span className="ep-model-name">{r.name}</span>
              <span className="ep-model-size">{r.size}</span>
              <span className="ep-model-state" aria-hidden="true">
                {isLoadingThis && r.selected ? (
                  <span className="ep-model-spinner" />
                ) : modelLoaded(engine, r) ? (
                  <svg className="ep-model-check" width="14" height="14" viewBox="0 0 14 14" style={{ color: meta.color }}>
                    <path d="M3 7.4l2.6 2.6L11 4.5" stroke="currentColor" strokeWidth="1.8" fill="none" strokeLinecap="round" strokeLinejoin="round" />
                  </svg>
                ) : null}
              </span>
            </button>
          ))}
        </div>
      </>
    );
  };
  const EngineChoiceList = () => (
    <>
      <div className="ep-hd">Speech model</div>
      <div className="ep-engines">
        {engineRows.map(({ engine, title, offer, recommended, installed }, i) => {
          const meta = ENGINE_META[engine];
          const isActive = activeEngine === engine && installed.length > 0;
          const isLoadingThis = loadingTargetEngine === engine && installed.length > 0;
          const isLoaded = loadedEngine === engine && !loadingTargetEngine;
          const progress = offer ? downloadProgress[offer.id] : undefined;
          const downloading = installed.length === 0 && (engineDownloading[engine] || (!!progress && DOWNLOADING.includes(progress.status)));
          const pct = progress && progress.total > 0 ? Math.round((progress.bytes / progress.total) * 100) : null;
          // The plain name leads; the engine it runs on follows, with what it is good at.
          const named = title !== meta.label;
          const state = installed.length === 0
            ? (downloading ? "downloading" : "missing")
            : installed.length === 1 ? "single" : "several";
          const size = installed.length === 1 ? installed[0].size : undefined;
          const row = (
            <button
              key={engine}
              type="button"
              id={`ep-engine-row-${engine}`}
              data-testid={`ep-engine-row-${engine}`}
              data-state={state}
              className={`ep-row${isActive ? " ep-row--active" : ""}`}
              style={{ ...engineRowStyle(`${30 + i * 40}ms`, meta.color) }}
              disabled={state === "downloading" || (state === "single" && disabled)}
              onClick={() => {
                if (state === "several") open(engine);
                else if (state === "single") { select(engine, installed[0].id); close(); }
                else if (state === "missing") {
                  // Without the catalog entry there is nothing to fetch here: Settings has it.
                  if (offer && onDownload) onDownload(offer.id, offer.name);
                  else { onOpenDownloads(engine); close(); }
                }
              }}
              aria-label={`Engine ${meta.label}${named ? `: ${title}` : ""}${recommended ? ", recommended for this computer" : ""}${isActive ? ", active" : ""}${
                state === "missing" ? `, not downloaded${offer ? `, download ${offer.size}` : ""}`
                : state === "downloading" ? `, downloading${pct !== null ? ` ${pct}%` : ""}`
                : isLoaded ? ", loaded" : ""}`}
            >
              <span className="ep-row-dot" />
              <span className="ep-row-text">
                <span className="ep-row-name">{title}{recommended && <span className="ep-row-pick">Recommended</span>}</span>
                <span className="ep-row-blurb">{named ? `${meta.label} · ` : ""}{meta.blurb}{size ? ` · ${size}` : ""}</span>
              </span>
              {state === "missing" && (
                <span className="ep-row-badge ep-row-badge--get" id={`ep-download-${engine}-btn`} data-testid={`ep-download-${engine}-btn`}>
                  {offer && onDownload ? `Get · ${offer.size}` : "Get in Settings"}
                </span>
              )}
              {state === "downloading" && <span className="ep-row-badge">{pct !== null ? `Downloading ${pct}%` : "Downloading…"}</span>}
              {isLoadingThis && <span className="ep-row-badge">Loading…</span>}
              {installed.length > 0 && isLoaded && <span className="ep-row-badge ep-row-badge--active">Loaded</span>}
              {isActive && loadedEngine !== engine && !isLoadingThis && <span className="ep-row-badge">Selected</span>}
              {state === "several" && (
                <svg className="ep-row-caret" width="12" height="12" viewBox="0 0 12 12" aria-hidden="true"><path d="M4.5 2.5L8 6l-3.5 3.5" stroke="currentColor" strokeWidth="1.5" fill="none" strokeLinecap="round" strokeLinejoin="round" /></svg>
              )}
            </button>
          );
          if (state !== "downloading" || !offer || !progress || !onCancelDownload) return row;
          return (
            <div key={engine} className="ep-row-line">
              {row}
              <button id={`ep-cancel-${engine}-btn`} type="button" className="ep-row-cancel" data-testid={`ep-cancel-${engine}-btn`}
                onClick={() => onCancelDownload(offer.id)} aria-label={`Cancel the ${title} download`}>
                Cancel
              </button>
            </div>
          );
        })}
        {otherInstalled.map(({ engine, row }, i) => {
          const meta = ENGINE_META[engine];
          const isActive = activeEngine === engine && row.selected;
          const isLoadingThis = loadingTargetEngine === engine && row.selected;
          const loaded = modelLoaded(engine, row);
          return (
            <button
              key={`${engine}:${row.id}`}
              type="button"
              id={`ep-installed-row-${row.id}`}
              data-testid={`ep-installed-row-${row.id}`}
              className={`ep-row${isActive ? " ep-row--active" : ""}`}
              style={{ ...engineRowStyle(`${30 + (engineRows.length + i) * 40}ms`, meta.color) }}
              disabled={disabled}
              onClick={() => { select(engine, row.id); close(); }}
              aria-label={`Engine ${meta.label}: ${row.name}, on this computer${isActive ? ", active" : ""}${loaded ? ", loaded" : ""}`}
            >
              <span className="ep-row-dot" />
              <span className="ep-row-text">
                <span className="ep-row-name">{row.name.toLowerCase().includes(meta.label.toLowerCase()) ? row.name : `${meta.label} ${row.name}`}</span>
                <span className="ep-row-blurb">On this computer · {row.size}</span>
              </span>
              {isLoadingThis && <span className="ep-row-badge">Loading…</span>}
              {loaded && <span className="ep-row-badge ep-row-badge--active">Loaded</span>}
              {isActive && !loaded && !isLoadingThis && <span className="ep-row-badge">Selected</span>}
            </button>
          );
        })}
      </div>
      <div className="ep-unload-section">
        {loadedEngine && (
          <button type="button" id="ep-unload-btn" data-testid="ep-unload-btn" className="ep-unload" disabled={disabled || props.unloadDisabled} onClick={() => { if (disabled || props.unloadDisabled) return; onUnload(); close(); }} aria-label="Unload speech models and free memory">
            Unload now and free memory
          </button>
        )}
        <button type="button" id="ep-manage-btn" data-testid="ep-manage-btn" className="ep-unload ep-manage" onClick={() => { onOpenDownloads(activeEngine); close(); }} aria-label="Open Settings to manage models">
          All models in Settings
        </button>
      </div>
    </>
  );
  const view = drilled ? EngineModelList(drilled) : EngineChoiceList();

  const content = (
    <>
      <div className="engine-picker-backdrop" id="engine-picker-backdrop" data-testid="engine-picker-backdrop" onClick={close} aria-hidden="true" />
      <div
        className={`engine-picker${closing ? " engine-picker--closing" : ""}`}
        ref={dialogRef}
        id="engine-picker-dialog"
        data-testid="engine-picker-dialog"
        role="dialog"
        aria-label="Engine picker"
        aria-modal="true"
        style={position ? { position: "fixed", top: position.top, left: position.left, bottom: "auto", width: position.width,
          height: position.height, maxHeight: position.maxHeight, overflowY: "auto", transformOrigin: position.opensBelow ? "top right" : "bottom right" }
          : height != null ? { height } : undefined}
      >
        <div key={drilled ?? "engines"} ref={viewRef} className={`ep-view ep-view--${direction}`}>
          {view}
        </div>
      </div>
    </>
  );
  return typeof document !== "undefined" && document.body ? createPortal(content, document.body) : content;
}
