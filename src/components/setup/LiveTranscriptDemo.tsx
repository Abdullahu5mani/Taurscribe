import { Logo } from '../Logo';
import './LiveTranscriptDemo.css';

/** Speaker of each line (1–3, colours of the call tiles), its time, and its length in %. */
const DEMO_EARLIER: Array<[number, string, number]> = [[1, '11:58', 64], [2, '11:59', 82], [3, '12:00', 48], [1, '12:01', 74], [2, '12:02', 58]];
const DEMO_LIVE: Array<[number, string, number]> = [[1, '12:03', 78], [2, '12:03', 60], [3, '12:04', 86]];
const DEMO_NAMES = ['', 'Priya', 'Marcus', 'You'];

/**
 * A call on the left and Taurscribe's live transcript on the right: each person
 * lights up as they talk and their line is written into the transcript; then
 * the view scrolls back to earlier lines and jumps to the newest again.
 */
export function LiveTranscriptDemo() {
  const row = ([who, time, width]: [number, string, number], className: string, key: string) => (
    <span key={key} className={`wz-ab-row wz-ab-row--s${who} ${className}`}>
      <span className="wz-ab-who"><span className="wz-ab-dot" /><b>{DEMO_NAMES[who]}</b><i>{time}</i></span>
      <span className="wz-ab-bar" style={{ width: `${width}%` }} />
    </span>
  );
  return (
    <div className="wz-ab" aria-hidden="true" data-testid="wizard-live-demo">
      <div className="wz-ab-call">
        {[1, 2, 0, 3].map((who, i) => (
          <span key={i} className={`wz-ab-tile${who ? ` wz-ab-tile--s${who}` : ''}`}>
            <span className="wz-ab-face" />
            {who > 0 && <span className="wz-ab-label">{DEMO_NAMES[who]}</span>}
          </span>
        ))}
      </div>
      <div className="wz-ab-panel">
        <div className="wz-ab-head">
          <Logo size={13} variant="small" />
          <span className="wz-ab-app">Taurscribe</span>
          <span className="wz-ab-rec"><span className="wz-ab-live" />12:04</span>
        </div>
        <div className="wz-ab-sub">
          <span>Weekly sync · Live</span>
          <span className="wz-ab-level"><i /><i /><i /><i /></span>
        </div>
        <div className="wz-ab-view">
          <div className="wz-ab-list">
            {DEMO_EARLIER.map((line, i) => row(line, 'wz-ab-row--old', `e${i}`))}
            {DEMO_LIVE.map((line, i) => row(line, `wz-ab-row--n${i + 1}`, `l${i}`))}
          </div>
          <span className="wz-ab-jump">↓</span>
        </div>
      </div>
    </div>
  );
}

// ─────────────────────────────────────────────────────────────────
// 5 — MEETINGS
