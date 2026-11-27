import type { ReactNode } from "react";
import {
  IconArchive, IconBan, IconChevronRight, IconCopy, IconDownloadFile, IconEdit, IconExternalLink, IconFileText, IconRefresh, IconSearch, IconTrash,
} from "./Icons";

export type MeetingMenuPage = "main" | "copy" | "export";
export type ExportFormat = "markdown" | "text" | "json";

/** What a meeting menu can offer, and what each item does. */
export interface MeetingMenuProps {
  /** "detail": the ⋯ button on an open meeting. "row": right-click on a meeting in the list. */
  variant: "detail" | "row";
  page: MeetingMenuPage;
  onPage: (page: MeetingMenuPage) => void;
  /** Everything waits (the open meeting is still loading). */
  disabled?: boolean;
  /** Row menus: this meeting is already open, so "Open" is left out. */
  isOpen?: boolean;
  hasAudio: boolean;
  hasLink: boolean;
  /** The open meeting has a summary or action items to copy. */
  hasSummary: boolean;
  canMoveToFiles?: boolean;
  /** The meeting is archived, so the archive item brings it back instead. */
  archived?: boolean;
  /** The website this meeting was detected on, when it can be ignored (an unrecognised web call). */
  site?: string | null;
  /** That site is ignored already, so its item detects it again instead. */
  siteIgnored?: boolean;
  /** "Finder" or "Explorer". */
  fileManager: string;
  /** Each item closes the menu, then runs. */
  run: (action: () => void) => () => void;
  on: {
    open?: () => void;
    copyTranscript: () => void;
    copySummary: () => void;
    copyLink: () => void;
    exportAs: (format: ExportFormat) => void;
    rename: () => void;
    editDetails?: () => void;
    search?: () => void;
    reveal: () => void;
    moveToFiles?: () => void;
    retranscribe?: () => void;
    /** Opens Tools at the trim card (meetings with a recording). */
    trim?: () => void;
    /** Archives the meeting, or unarchives it when `archived`. */
    archive?: () => void;
    /** Ignores `site` (never a call again), or stops ignoring it when `siteIgnored`. */
    ignoreSite?: () => void;
    remove: () => void;
  };
}

export function Item({ id, icon, label, hint, danger, disabled, title, onClick, opens }: {
  id: string; icon?: ReactNode; label: string; hint?: string; danger?: boolean; disabled?: boolean; title?: string;
  onClick: () => void;
  /** Opens another page of the menu. */
  opens?: boolean;
}) {
  return (
    <button type="button" role="menuitem" id={id} data-testid={id} disabled={disabled} title={title}
      className={danger ? "app-menu-danger" : undefined} aria-haspopup={opens ? "menu" : undefined} onClick={onClick}>
      {icon ?? <span className="app-menu-icon-gap" aria-hidden="true" />}
      <span>{label}</span>
      {hint && <span className="app-menu-hint">{hint}</span>}
      {opens && <IconChevronRight size={12} className="app-menu-chevron" aria-hidden="true" />}
    </button>
  );
}

const icon = (Glyph: typeof IconCopy) => <Glyph size={13} className="app-menu-icon" aria-hidden="true" />;
const Separator = () => <div className="app-menu-separator" role="separator" />;

/**
 * The actions for one meeting, in pages: the main page holds what is used most,
 * and "Copy" and "Export" open their own short pages instead of lengthening it.
 */
export function MeetingMenu({ variant, page, onPage, disabled, isOpen, hasAudio, hasLink, hasSummary, canMoveToFiles, archived, site, siteIgnored, fileManager, run, on }: MeetingMenuProps) {
  const back = (label: string) => (
    <button type="button" role="menuitem" id="meetings-menu-back" data-testid="meetings-menu-back" className="app-menu-back"
      onClick={() => onPage("main")} aria-label={`Back from ${label}`}>
      <IconChevronRight size={12} style={{ transform: "rotate(180deg)" }} aria-hidden="true" />
      <span>{label}</span>
    </button>
  );

  if (page === "copy") return <>
    {back("Copy")}
    <Separator />
    <Item id="meetings-menu-copy" icon={icon(IconCopy)} label="Transcript" disabled={disabled} onClick={run(on.copyTranscript)} />
    <Item id="meetings-menu-copy-summary" icon={icon(IconFileText)} label="Summary and action items" disabled={disabled || !hasSummary} onClick={run(on.copySummary)} />
    {hasLink && <Item id="meetings-panel-button-9" icon={icon(IconExternalLink)} label="Meeting link" disabled={disabled} onClick={run(on.copyLink)} />}
  </>;

  if (page === "export") return <>
    {back("Export")}
    <Separator />
    <Item id="meetings-menu-export-md" icon={icon(IconDownloadFile)} label="Markdown…" hint=".md" disabled={disabled} onClick={run(() => on.exportAs("markdown"))} />
    <Item id="meetings-panel-button-11" icon={icon(IconDownloadFile)} label="Plain text…" hint=".txt" disabled={disabled} onClick={run(() => on.exportAs("text"))} />
    <Item id="meetings-panel-button-12" icon={icon(IconDownloadFile)} label="JSON…" hint=".json" disabled={disabled} onClick={run(() => on.exportAs("json"))} />
  </>;

  const reveal = hasAudio && <Item id="meetings-panel-button-15" icon={icon(IconExternalLink)} label={`Show recording in ${fileManager}`} disabled={disabled} onClick={run(on.reveal)} />;
  const archive = on.archive && <Item id="meetings-menu-archive" icon={icon(IconArchive)} label={archived ? "Unarchive" : "Archive"}
    title={archived ? "Back to the meeting list" : "Hide from the meeting list; nothing is deleted"} disabled={disabled} onClick={run(on.archive)} />;
  const ignore = site && on.ignoreSite && <Item id="meetings-menu-ignore-site" icon={icon(IconBan)}
    label={siteIgnored ? `Record meetings from ${site} again` : `Don't record meetings from ${site}`}
    title={siteIgnored ? `Detect calls on ${site} again` : `Not a call (like dictating into a chatbot): never detect or record ${site} again. This meeting is kept.`}
    disabled={disabled} onClick={run(on.ignoreSite)} />;
  const remove = <Item id="meetings-panel-button-17" icon={icon(IconTrash)} label="Delete meeting…" danger disabled={disabled} onClick={run(on.remove)} />;
  const pages = <>
    <Item id="meetings-menu-copy-page" icon={icon(IconCopy)} label="Copy" opens disabled={disabled} onClick={() => onPage("copy")} />
    <Item id="meetings-menu-export-page" icon={icon(IconDownloadFile)} label="Export" opens disabled={disabled} onClick={() => onPage("export")} />
  </>;

  if (variant === "row") return <>
    {!isOpen && on.open && <><Item id="meetings-menu-open" icon={icon(IconFileText)} label="Open" onClick={run(on.open)} /><Separator /></>}
    <Item id="meetings-menu-rename" icon={icon(IconEdit)} label="Rename…" disabled={disabled} onClick={run(on.rename)} />
    {pages}
    {reveal}
    <Separator />
    {ignore}
    {archive}
    {remove}
  </>;

  return <>
    {pages}
    <Separator />
    <Item id="meetings-menu-rename" icon={icon(IconEdit)} label="Rename" hint="E" disabled={disabled} onClick={run(on.rename)} />
    {on.editDetails && <Item id="meetings-menu-edit-details" label="Edit details…" disabled={disabled} onClick={run(on.editDetails)} />}
    {on.search && <Item id="meetings-panel-button-14" icon={icon(IconSearch)} label="Search this transcript" disabled={disabled} onClick={run(on.search)} />}
    {reveal}
    {canMoveToFiles && on.moveToFiles && <Item id="meetings-menu-move-to-files" label="Move to Files…" title="For a recording imported into Meetings by mistake" disabled={disabled} onClick={run(on.moveToFiles)} />}
    <Separator />
    {on.trim && <Item id="meetings-menu-trim" icon={icon(IconEdit)} label="Trim recording…" disabled={disabled} onClick={run(on.trim)} />}
    {on.retranscribe && <Item id="meetings-tab-tools" icon={icon(IconRefresh)} label="Re-transcribe…" disabled={disabled} onClick={run(on.retranscribe)} />}
    {ignore}
    {archive}
    {remove}
  </>;
}
