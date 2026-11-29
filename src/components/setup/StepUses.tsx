import type { SetupUse } from './setupShared';
import { Check, Head, Nav } from './chrome';
import './StepUses.css';

const USES: Array<{ id: SetupUse; title: string; body: string; note: string; icon: React.ReactNode }> = [
  { id: 'dictation', title: 'Dictation', body: 'Type with your voice in any app.', note: 'hotkey, writing style',
    icon: <><rect x="9" y="3" width="6" height="11" rx="3" /><path d="M5 11a7 7 0 0 0 14 0M12 18v3" /></> },
  { id: 'meetings', title: 'Meetings', body: 'Record calls, tell speakers apart, get notes and action items.', note: 'speaker ID, notes',
    icon: <path d="M3 7h11a2 2 0 0 1 2 2v6a2 2 0 0 1-2 2H3zM16 11l5-3v8l-5-3" /> },
  { id: 'files', title: 'Audio files', body: 'Transcribe recordings and voice memos you already have.', note: 'import',
    icon: <path d="M6 3h8l4 4v14H6zM14 3v4h4M9 13h6M9 17h6" /> },
  { id: 'coding', title: 'Coding', body: 'Technical terms, names and casing that matter.', note: 'vocabulary, casing',
    icon: <path d="M8 8l-4 4 4 4M16 8l4 4-4 4M13.5 5l-3 14" /> },
  { id: 'languages', title: 'Several languages', body: 'You speak more than English or switch between languages.', note: 'multilingual model',
    icon: <><circle cx="12" cy="12" r="9" /><path d="M3 12h18M12 3c2.5 3 2.5 15 0 18M12 3c-2.5 3-2.5 15 0 18" /></> },
];

export function StepUses({ uses, setUses, onNext }: { uses: SetupUse[]; setUses: React.Dispatch<React.SetStateAction<SetupUse[]>>; onNext: () => void }) {
  const toggle = (id: SetupUse) => setUses(prev => prev.includes(id) ? prev.filter(u => u !== id) : [...prev, id]);
  return (
    <>
      <Head title="What will you use it for?"
        sub="Pick any that apply. This decides which models to download; you can change it later." />
      <div className="wz-uses" role="group" aria-label="What you will use Taurscribe for">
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
