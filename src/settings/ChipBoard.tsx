import { useLayoutEffect, useRef, useState, type ComponentType, type KeyboardEvent, type PointerEvent } from 'react';
import { chipName, type ComputeDevice, type JobDeviceKey } from '../models/computeDevices';
import { IconChat, IconFileText, IconListCheck, IconMic, IconSparkles } from '../shared/Icons';
import './ChipBoard.css';

export type BoardJob = 'dictation' | JobDeviceKey | 'cleanup';

export const BOARD_JOBS: { job: BoardJob; label: string; hint: string; icon: ComponentType<{ size?: number }> }[] = [
    { job: 'dictation', label: 'Dictation', hint: 'Your words, as you talk', icon: IconMic },
    { job: 'live_meeting_device', label: 'Live meeting text', hint: 'What a call is saying now', icon: IconChat },
    { job: 'final_meeting_device', label: 'Final transcript', hint: 'Made when a meeting ends', icon: IconListCheck },
    { job: 'files_device', label: 'Files', hint: 'Recordings you add', icon: IconFileText },
    { job: 'cleanup', label: 'Word cleanup', hint: 'FlowScribe tidying your text', icon: IconSparkles },
];

interface Props {
    chips: ComputeDevice[];
    /** Which chip each job is on; a job left out isn't shown. */
    placed: Partial<Record<BoardJob, string>>;
    onMove: (job: BoardJob, chip: string) => void;
    disabled: boolean;
    /** The rehearsal is moving the tags itself. */
    rehearsing?: boolean;
    /** Chips the rehearsal is working on right now. */
    busy?: string[];
    /** Seconds of speech per second, by chip. */
    speeds: Record<string, number>;
    /** What a job measured on its current chip, e.g. "0.3 s". */
    notes: Partial<Record<BoardJob, string>>;
    /** Where the last rehearsal would put each job. */
    suggested?: Partial<Record<BoardJob, string>>;
}

/** Pointer travel before a press becomes a drag. */
const DRAG_FROM = 5;

/**
 * The computer's chips, with a tag on each for the work it does. Drag a tag to
 * another chip to move that work; or press it, then the chip; or use the arrow
 * keys. Pointer events, not HTML drag and drop, which Tauri takes over on Windows.
 */
export function ChipBoard({ chips, placed, onMove, disabled, rehearsing = false, busy = [], speeds, notes, suggested }: Props) {
    const [held, setHeld] = useState<BoardJob | null>(null);
    const [drag, setDrag] = useState<{ job: BoardJob; x: number; y: number; over: string | null } | null>(null);
    const [said, setSaid] = useState('');
    const board = useRef<HTMLDivElement>(null);
    const press = useRef<{ job: BoardJob; x: number; y: number; moved: boolean } | null>(null);
    const before = useRef(new Map<string, { left: number; top: number }>());
    const focusNext = useRef<BoardJob | null>(null);
    const fastest = Math.max(...Object.values(speeds), 1);

    /** Where a tag is on the board, however far the page has scrolled. */
    const spot = (tag: HTMLElement) => {
        const at = tag.getBoundingClientRect(), origin = board.current!.getBoundingClientRect();
        return { left: at.left - origin.left, top: at.top - origin.top };
    };

    // A tag that changed chip glides there from where it was.
    const layout = BOARD_JOBS.map(({ job }) => placed[job] ?? '').join('|');
    useLayoutEffect(() => {
        const calm = window.matchMedia?.('(prefers-reduced-motion: reduce)').matches;
        const now = new Map<string, { left: number; top: number }>();
        board.current?.querySelectorAll<HTMLElement>('[data-job]').forEach((tag) => {
            const job = tag.dataset.job!;
            const to = spot(tag);
            const from = before.current.get(job);
            now.set(job, to);
            if (from && !calm && tag.animate && (from.left !== to.left || from.top !== to.top)) {
                tag.animate([{ transform: `translate(${from.left - to.left}px, ${from.top - to.top}px)` }, { transform: 'none' }], { duration: 260, easing: 'cubic-bezier(0.23, 1, 0.32, 1)' });
            }
            if (focusNext.current === job) { tag.focus(); focusNext.current = null; }
        });
        before.current = now;
    }, [layout]);

    const remember = () => board.current?.querySelectorAll<HTMLElement>('[data-job]').forEach((tag) => before.current.set(tag.dataset.job!, spot(tag)));

    const move = (job: BoardJob, chip: string | null | undefined) => {
        setHeld(null);
        if (!chip || disabled || placed[job] === chip) return;
        const to = chips.find((c) => c.id === chip);
        if (!to) return;
        setSaid(`${BOARD_JOBS.find((j) => j.job === job)!.label} moved to ${chipName(to)}`);
        onMove(job, chip);
    };

    const chipAt = (x: number, y: number) => [...(board.current?.querySelectorAll<HTMLElement>('[data-chip]') ?? [])].find((el) => {
        const r = el.getBoundingClientRect();
        return x >= r.left && x <= r.right && y >= r.top && y <= r.bottom;
    })?.dataset.chip ?? null;

    const onDown = (job: BoardJob) => (e: PointerEvent<HTMLButtonElement>) => {
        if (disabled || e.button !== 0) return;
        press.current = { job, x: e.clientX, y: e.clientY, moved: false };
        e.currentTarget.setPointerCapture?.(e.pointerId);
    };
    const onPointerMove = (e: PointerEvent<HTMLButtonElement>) => {
        const p = press.current;
        if (!p) return;
        const x = e.clientX - p.x, y = e.clientY - p.y;
        if (!p.moved && Math.hypot(x, y) < DRAG_FROM) return;
        p.moved = true;
        setHeld(null);
        setDrag({ job: p.job, x, y, over: chipAt(e.clientX, e.clientY) });
    };
    const onUp = (e: PointerEvent<HTMLButtonElement>) => {
        const p = press.current;
        if (!p?.moved) return;
        const to = chipAt(e.clientX, e.clientY);
        remember(); // Glide on from where it was let go.
        setDrag(null);
        move(p.job, to);
    };
    const onClick = (job: BoardJob) => () => {
        const dragged = press.current?.moved;
        press.current = null;
        if (!dragged && !disabled) setHeld((h) => (h === job ? null : job));
    };
    const cancel = () => { press.current = null; setDrag(null); setHeld(null); };

    const onKey = (job: BoardJob) => (e: KeyboardEvent) => {
        if (e.key === 'Escape' && (held || drag)) { e.stopPropagation(); cancel(); return; }
        const by = e.key === 'ArrowRight' || e.key === 'ArrowDown' ? 1 : e.key === 'ArrowLeft' || e.key === 'ArrowUp' ? -1 : 0;
        if (!by || disabled) return;
        e.preventDefault();
        const at = chips.findIndex((c) => c.id === placed[job]);
        const to = chips[at + by];
        if (to) { focusNext.current = job; move(job, to.id); }
    };

    return (
        <div ref={board} className={`chip-board${drag ? ' chip-board--dragging' : ''}${rehearsing ? ' chip-board--rehearsing' : ''}`} id="chip-board" data-testid="chip-board" role="group" aria-label="What each chip does">
            {chips.map((chip) => {
                const jobs = BOARD_JOBS.filter(({ job }) => placed[job] === chip.id);
                const target = drag ? drag.over === chip.id : false;
                const canTake = held !== null && placed[held] !== chip.id;
                const ghosts = suggested ? BOARD_JOBS.filter(({ job }) => placed[job] && suggested[job] === chip.id && placed[job] !== chip.id) : [];
                return (
                    <section key={chip.id} data-chip={chip.id} data-testid={`chip-${chip.kind === 'cpu' ? 'cpu' : chip.id}`} aria-label={chipName(chip)}
                        className={`chip${target ? ' chip--target' : ''}${canTake ? ' chip--open' : ''}${busy.includes(chip.id) ? ' chip--busy' : ''}${jobs.length === 0 ? ' chip--idle' : ''}`}>
                        <header className="chip-face">
                            <span className="chip-name" title={chip.name}>{chipName(chip)}</span>
                            <span className="chip-kind">{chip.kind === 'cpu' ? 'Processor' : chip.kind === 'igpu' ? 'Built-in graphics' : `Graphics card${chip.memory_gb ? ` · ${chip.memory_gb.toFixed(0)} GB` : ''}`}</span>
                            {speeds[chip.id] > 0 && (
                                <span className="chip-speed" title="Seconds of speech it transcribes each second">
                                    <span className="chip-speed-track"><span style={{ width: `${Math.max(3, (speeds[chip.id] / fastest) * 100)}%` }} /></span>
                                    {Math.round(speeds[chip.id])}×
                                </span>
                            )}
                        </header>
                        <div className="chip-tags">
                            {jobs.map(({ job, label, hint, icon: Icon }) => {
                                const lifted = drag?.job === job;
                                return (
                                    <button key={job} type="button" data-job={job} id={`tag-${job}`} data-testid={`tag-${job}`}
                                        className={`chip-tag${lifted ? ' chip-tag--lifted' : ''}${held === job ? ' chip-tag--held' : ''}`}
                                        style={lifted ? { transform: `translate(${drag.x}px, ${drag.y}px) rotate(-1.5deg)` } : undefined}
                                        aria-pressed={held === job}
                                        aria-label={`${label}, on ${chipName(chip)}`}
                                        title={disabled ? undefined : `${hint}. Drag it to another chip.`}
                                        disabled={disabled && !rehearsing}
                                        aria-disabled={disabled}
                                        onPointerDown={onDown(job)} onPointerMove={onPointerMove} onPointerUp={onUp} onPointerCancel={cancel}
                                        onClick={onClick(job)} onKeyDown={onKey(job)}>
                                        <Icon size={14} />
                                        <span className="chip-tag-label">{label}</span>
                                        {notes[job] && <span className="chip-tag-note">{notes[job]}</span>}
                                    </button>
                                );
                            })}
                            {ghosts.map(({ job, label }) => <span key={job} className="chip-ghost" data-testid={`ghost-${job}`}>{label} would do better here</span>)}
                            {jobs.length === 0 && ghosts.length === 0 && !canTake && <span className="chip-empty">{drag ? 'Drop here' : 'Nothing runs here'}</span>}
                            {canTake && <button type="button" className="chip-take" id={`take-${chip.kind === 'cpu' ? 'cpu' : chip.id}`} data-testid={`take-${chip.kind === 'cpu' ? 'cpu' : chip.id}`} onClick={() => move(held!, chip.id)}>Move here</button>}
                        </div>
                    </section>
                );
            })}
            <span id="chip-said" data-testid="chip-said" className="chip-said" role="status" aria-live="polite">{said}</span>
        </div>
    );
}
