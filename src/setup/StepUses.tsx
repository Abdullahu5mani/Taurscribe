import type { SetupUse } from './setupShared';
import { Check, Head, Nav } from './chrome';
import './StepUses.css';

const USES: Array<{ id: SetupUse; title: string; body: string; note: string }> = [
  { id: 'dictation', title: 'Dictation', body: 'Type with your voice in any app.', note: 'hotkey, writing style' },
  { id: 'meetings', title: 'Meetings', body: 'Record calls, tell speakers apart, get notes and action items.', note: 'speaker ID, notes' },
  { id: 'files', title: 'Audio files', body: 'Transcribe recordings and voice memos you already have.', note: 'import' },
  { id: 'coding', title: 'Coding', body: 'Technical terms, names and casing that matter.', note: 'vocabulary, casing' },
  { id: 'languages', title: 'Several languages', body: 'You speak more than English or switch between languages.', note: 'multilingual model' },
];

export function StepUses({ uses, setUses, onNext }: { uses: SetupUse[]; setUses: React.Dispatch<React.SetStateAction<SetupUse[]>>; onNext: () => void }) {
  const toggle = (id: SetupUse) => setUses(prev => prev.includes(id) ? prev.filter(u => u !== id) : [...prev, id]);
  return (
    <>
      <Head title="What will you use it for?"
        sub="Pick any that apply. This decides which models to download; you can change it later." />
      <div id="wizard-uses" data-testid="wizard-uses" className="wz-uses" role="group" aria-label="What you will use Taurscribe for">
        {USES.map(u => {
          const on = uses.includes(u.id);
          return (
            <button key={u.id} type="button" id={`wizard-use-${u.id}`} data-testid={`wizard-use-${u.id}`}
              role="checkbox" aria-checked={on} className={`wz-use${on ? ' wz-use--on' : ''}`} onClick={() => toggle(u.id)}>
              <span className="wz-use-box" aria-hidden="true">{on && <Check />}</span>
              <span className="wz-use-copy">
                <span className="wz-use-title">{u.title}</span>
                <span className="wz-use-body">{u.body}</span>
              </span>
              <span className="wz-use-note">{u.note}</span>
            </button>
          );
        })}
      </div>
      <Nav id="uses" onNext={onNext} nextDisabled={uses.length === 0} nextLabel={uses.length === 0 ? 'Pick at least one' : 'Continue'} />
    </>
  );
}
