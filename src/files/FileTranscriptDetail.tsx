import { Fragment } from "react";
import { IconChevronRight } from "../shared/Icons";
import type { FileHistoryRecord } from "../shared/types/fileHistory";
import type { FileItem, Selection } from "./fileTypes";
import { FileHistoryDetail } from "./FileHistoryDetail";
import { FileJobDetail } from "./FileJobDetail";

export function FileTranscriptDetail(props: {
    activeJob?: FileItem;
    activeRecord?: FileHistoryRecord;
    /** The list is still loading its first page: nothing to pick yet, so say nothing. */
    listLoading?: boolean;
    setSelection: (selection: Selection | null) => void;
    notice: string | null;
    actionError: string | null;
    job: Omit<Parameters<typeof FileJobDetail>[0], "item" | "setSelection">;
    history: Omit<Parameters<typeof FileHistoryDetail>[0], "record">;
}) {
    return (
        <section className="files-detail" aria-label="Selected file" data-testid="files-detail">
            <button id="file-detail-back" data-testid="file-detail-back" type="button" className="files-back" onClick={() => props.setSelection(null)}><IconChevronRight size={13} style={{ transform: "rotate(180deg)" }} /> Files</button>
            {props.notice && <p id="file-detail-notice" data-testid="file-detail-notice" className="files-detail-note" role="status">{props.notice}</p>}
            {props.actionError && <p id="file-detail-action-error" data-testid="file-detail-action-error" className="file-card-error" role="alert">{props.actionError}</p>}
            {/* Keyed by the file, so choosing another one rises in (motion.css) while
                updates to the same file (live transcript text) do not replay it. */}
            <Fragment key={props.activeJob ? `job:${props.activeJob.id}` : props.activeRecord ? `record:${props.activeRecord.id}` : "none"}>
                {props.activeJob
                    ? FileJobDetail({ ...props.job, item: props.activeJob, setSelection: props.setSelection })
                    : props.activeRecord
                        ? FileHistoryDetail({ ...props.history, record: props.activeRecord })
                        : props.listLoading ? null : <p className="files-detail-empty">Select a file to read its transcript.</p>}
            </Fragment>
        </section>
    );
}
