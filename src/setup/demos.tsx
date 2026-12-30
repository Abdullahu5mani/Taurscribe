import { useState } from 'react';
import { Icon, keyLabel } from './chrome';
import type { HotkeyBinding } from '../dictation/hotkey';
import { LOW_MEMORY_LABELS } from '../OverlayApp';
import './demos.css';

/** When an element appears, in seconds from the start of the loop. */
const at = (seconds: number) => ({ '--at': `${seconds.toFixed(2)}s` }) as React.CSSProperties;

/** Plays its children for `seconds`, fades out and starts over. Everything rests
 *  in its finished state, so with reduced motion the whole example simply shows. */
function Stage({ id, seconds, label, children }: { id: string; seconds: number; label: string; children: React.ReactNode }) {
  const [run, setRun] = useState(0);
  return (
    <div className="wz-demo" role="img" aria-label={label} id={id} data-testid={id}>
      <div key={run} className={`wz-demo-run ${id}`} style={{ animationDuration: `${seconds}s` }}
        onAnimationEnd={e => { if (e.target === e.currentTarget) setRun(r => r + 1); }}>
        {children}
      </div>
    </div>
  );
}

const Wave = ({ from, to }: { from: number; to: number }) => (
  <span className="wz-demo-wave" style={{ ...at(from), '--for': `${to - from}s` } as React.CSSProperties}>
    {Array.from({ length: 9 }, (_, i) => <i key={i} />)}
  </span>
);

/** The hotkey goes down, you speak, and the words land in a message. */
export function HotkeyDemo({ binding }: { binding: HotkeyBinding }) {
  const hold = binding.mode === 'hold';
  const said = 'Running ten minutes late, start without me.';
  return (
    <Stage key={binding.mode} id="wizard-hotkey-demo" seconds={7.5}
      label={`${hold ? 'Hold the keys, speak and let go' : 'Press the keys, speak and press them again'}, and your words are typed: ${said}`}>
      <div className="wz-demo-speak">
        <span className="wz-keys">
          {binding.keys.map(k => <kbd key={k} className={`wz-key wz-demo-key--${hold ? 'hold' : 'toggle'}`}>{keyLabel(k)}</kbd>)}
        </span>
        <Wave from={1} to={3.6} />
      </div>
      <div className="wz-demo-window">
        <span className="wz-demo-caption">Message to Sam</span>
        <p className="wz-demo-typed" style={at(4.1)}>{said}</p>
      </div>
    </Stage>
  );
}

/** What the recording overlay says as memory fills up and frees again. */
export function MemoryDemo() {
  return (
    <Stage id="wizard-memory-demo" seconds={8}
      label={`Memory fills up: the overlay says ${LOW_MEMORY_LABELS.memory}. A smaller model takes over: ${LOW_MEMORY_LABELS.memory_smaller}. Memory is free again: ${LOW_MEMORY_LABELS.returned}.`}>
      {([['Memory fills up', 'memory', 92], ['A smaller model takes over', 'memory_smaller', 60], ['Room again', 'returned', 38]] as const).map(([caption, notice, used], i) => (
        <div key={notice} className="wz-demo-pop wz-demo-memory" style={at(0.4 + i * 1.9)}>
          <span className="wz-demo-caption">{caption}</span>
          <span className="wz-demo-pill"><i />{LOW_MEMORY_LABELS[notice]}</span>
          <span className={`wz-demo-meter${used > 80 ? ' is-full' : ''}`}><i style={{ ...at(0.7 + i * 1.9), width: `${used}%` }} /></span>
        </div>
      ))}
    </Stage>
  );
}

/** The example dictation: `cut` words are gone from the cleaned text, `written` ones are written differently. */
const SAID: Array<{ text: string; as?: 'cut' | 'written' }> = [
  { text: 'um so', as: 'cut' }, { text: 'can we' }, { text: 'uh', as: 'cut' }, { text: 'move the launch to' },
  { text: 'thursday no wait', as: 'cut' }, { text: 'friday' }, { text: 'and', as: 'cut' }, { text: 'and tell the team the budget is' },
  { text: 'twelve hundred dollars', as: 'written' },
];
// What FlowScribe makes of it, before and after the figure.
const VERBATIM = 'Um, so can we, uh, move the launch to Thursday, no wait, Friday, and and tell the team the budget is ';
const CLEANED = 'Can we move the launch to Friday and tell the team the budget is ';

/** Words appear as they are said, the ones to drop are struck out, and the clean sentence is typed. */
export function CleanupDemo({ verbatim }: { verbatim: boolean }) {
  let word = 0;
  let edit = 0;
  const words = (text: string) => text.split(' ').map((w, i) => <span key={i} className="wz-demo-word" style={at(0.4 + word++ * 0.13)}>{w} </span>);
  return (
    <Stage key={String(verbatim)} id="wizard-cleanup-demo" seconds={11}
      label={verbatim ? 'Every word you say is kept, with punctuation and figures added.' : 'Fillers, repeats and words you took back are removed, then the clean sentence is typed.'}>
      <div className="wz-demo-line">
        <span className="wz-demo-caption">You say <Wave from={0.4} to={3.9} /></span>
        <p data-testid="wizard-cleanup-said">
          {SAID.map(({ text, as }, i) => {
            if (as === 'written') return <mark key={i} style={at(5.1)}>{words(text)}</mark>;
            if (as && !verbatim) return <del key={i} style={at(4.2 + edit++ * 0.2)}>{words(text)}</del>;
            return <span key={i}>{words(text)}</span>;
          })}
        </p>
      </div>
      <div className="wz-demo-line wz-demo-line--out">
        <span className="wz-demo-caption">It types</span>
        <p className="wz-demo-typed" style={at(5.7)} data-testid="wizard-cleanup-typed">{verbatim ? VERBATIM : CLEANED}<mark>$1,200</mark>{verbatim ? '.' : '?'}</p>
      </div>
    </Stage>
  );
}

/** Two people talk, the parts that make a task light up, and each lands in the task. */
export function ActionsDemo() {
  return (
    <Stage id="wizard-actions-demo" seconds={11.5}
      label="Marcus says the Acme team needs the new pricing. Priya says she will send it by Thursday. That becomes a task: Send the new pricing to the Acme team, Priya, by Thursday.">
      <div className="wz-demo-talk">
        <span className="wz-demo-caption">In the meeting</span>
        <p className="wz-demo-pop" style={at(0.4)}>
          <b>Marcus</b>The Acme team still needs <mark className="wz-demo-what" style={at(3.6)}>the new pricing</mark>.
        </p>
        <p className="wz-demo-pop" style={at(1.8)}>
          <b><mark className="wz-demo-who" style={at(4.6)}>Priya</mark></b>
          <mark className="wz-demo-what" style={at(3.6)}>I’ll send it</mark> to them <mark className="wz-demo-when" style={at(5.6)}>by Thursday</mark>.
        </p>
      </div>
      <div className="wz-demo-task wz-demo-pop" style={at(3)}>
        <span className="wz-demo-caption">Task</span>
        <p className="wz-demo-pop" style={at(4)}><mark className="wz-demo-what">Send the new pricing to the Acme team</mark></p>
        <p className="wz-demo-fields">
          <mark className="wz-demo-who wz-demo-pop" style={at(5)}>Priya</mark>
          <mark className="wz-demo-when wz-demo-pop" style={at(6)}>by Thursday</mark>
        </p>
      </div>
    </Stage>
  );
}

/** A call starts, the banner slides in, and recording begins. */
export function CallDemo({ auto }: { auto: boolean }) {
  return (
    <Stage key={String(auto)} id="wizard-call-demo" seconds={8}
      label={auto ? 'A call starts and recording begins by itself.' : 'A call starts, a banner offers to record it, and you press Record.'}>
      <div className="wz-demo-call">
        {['a', 'b', 'c'].map((who, i) => <span key={who} className="wz-demo-pop" style={at(0.3 + i * 0.2)}><i className={`wz-demo-face wz-demo-face--${who}`} /></span>)}
      </div>
      <div className="wz-demo-banner" style={at(1.5)}>
        <span>Zoom call</span>
        <span className="wz-demo-swap">
          {!auto && <span className="wz-demo-record">Record</span>}
          <span className="wz-demo-rec wz-demo-pop" style={at(auto ? 2.6 : 3.8)}>Recording</span>
        </span>
      </div>
    </Stage>
  );
}

/** How syncing works, in three moments: the computers find each other, you pair
 *  them once, and what is made on one travels, locked, to the other. */
export function SyncDemo() {
  const steps: Array<[string, string, number]> = [
    ['Find', 'Same Wi-Fi, no account', 0.4], ['Pair once', 'One press on each', 2.6], ['In step', 'New things go both ways', 5.8],
  ];
  const computer = (name: string, button: string, press: number, items: Array<[string, number]>) => (
    <div className="wz-demo-computer">
      <div className="wz-demo-screen">
        <span className="wz-demo-caption">{name}
          <span className="wz-demo-swap">
            <span className="wz-demo-ask" style={{ ...at(button === 'Pair' ? 2.6 : 3.9), '--for': `${button === 'Pair' ? press - 2.6 : press - 3.9}s` } as React.CSSProperties}>{button}</span>
            <span className="wz-demo-paired wz-demo-pop" style={at(5)}>Paired</span>
          </span>
        </span>
        {items.map(([title, when]) => <p key={title} className="wz-demo-pop" style={at(when)}>{title}</p>)}
      </div>
    </div>
  );
  return (
    <Stage id="wizard-sync-demo" seconds={12.5}
      label="Two computers on the same Wi-Fi find each other. You press Pair on one and Accept on the other, once. After that, a meeting recorded on the Mac shows up on the PC and a dictation from the PC shows up on the Mac, encrypted on the way.">
      <div className="wz-demo-pair">
        {computer('Mac', 'Pair', 3.7, [['Weekly sync', 6], ['Note to Sam', 9.6]])}
        <div className="wz-demo-link">
          <span className="wz-demo-ping" style={at(0.6)}><i /><i /><i /></span>
          <span className="wz-demo-parcel" style={at(6.6)}><Lock /></span>
          <span className="wz-demo-parcel wz-demo-back" style={at(8.8)}><Lock /></span>
        </div>
        {computer('PC', 'Accept', 4.9, [['Weekly sync', 7.4], ['Note to Sam', 8.2]])}
      </div>
      <ol className="wz-demo-steps">
        {steps.map(([title, body, when], i) => (
          <li key={title} style={at(when)}><b>{i + 1}</b><span>{title}<small>{body}</small></span></li>
        ))}
      </ol>
    </Stage>
  );
}

const Lock = () => <Icon size={12}><rect x="5" y="11" width="14" height="9" rx="2" /><path d="M8 11V8a4 4 0 0 1 8 0v3" /></Icon>;
