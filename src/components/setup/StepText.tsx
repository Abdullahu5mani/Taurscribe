import type { DownloadableModel } from '../settings/types';
import { ACTION_CHOICE_ROWS, useActionChoices } from '../../utils/actionChoices';
import { Head, Nav, Switch } from './chrome';
import './StepText.css';

const STYLES: Array<{ id: string; title: string; body: string }> = [
  { id: 'Verbatim', title: 'Verbatim', body: 'Every word kept. Only punctuation, casing and numbers.' },
  { id: 'Clean', title: 'Clean', body: 'Fillers, repeats and corrections removed. Your wording kept.' },
  { id: 'Formatted', title: 'Formatted', body: 'Clean, plus the layout of the app you type into.' },
];

/** The example dictation: `cut` words are gone from the cleaned text, `written` ones are written differently. */
const SAID: Array<{ text: string; as?: 'cut' | 'written' }> = [
  { text: 'um so', as: 'cut' }, { text: 'can we' }, { text: 'uh', as: 'cut' }, { text: 'move the launch to' },
  { text: 'thursday no wait', as: 'cut' }, { text: 'friday' }, { text: 'and', as: 'cut' }, { text: 'and tell the team the budget is' },
  { text: 'twelve hundred dollars', as: 'written' },
];
// What FlowScribe makes of it, before and after the figure.
const VERBATIM = 'Um, so can we, uh, move the launch to Thursday, no wait, Friday, and and tell the team the budget is ';
const CLEANED = 'Can we move the launch to Friday and tell the team the budget is ';

/** What Taurscribe Actions finds in the example meeting, and the words it quotes for it. */
const TASK = { task: 'Send the new pricing to the Acme team', who: 'Priya', when: 'by Thursday', at: '12:06', quote: 'I’ll send it to them by Thursday.' };

/** The model that does a job, from the catalog, so a new one shows up here by itself. */
function ModelLine({ id, model, on }: { id: string; model?: DownloadableModel; on: boolean }) {
  if (!model) return null;
  const state = model.downloaded ? ' · downloaded' : on ? '' : ' · downloads when you turn it on';
  return (
    <p className="wz-job-model" data-testid={id}>
      {model.name}{model.size ? ` · ${model.size}` : ''}{state}
    </p>
  );
}

/** After transcription: how dictation is cleaned up and how a meeting's action
 *  items are found, each with an example, its steps, its model and its switch. */
export function StepText({ meetings, flowScribe, setFlowScribe, flowScribeModel, transcriptionStyle, setTranscriptionStyle,
  actionItems, actionModel, onActionItems, onCancelActionItems, onNext, onBack }: {
  meetings: boolean;
  flowScribe: boolean; setFlowScribe: (v: boolean) => void; flowScribeModel?: DownloadableModel;
  transcriptionStyle: string; setTranscriptionStyle: (v: string) => void;
  actionItems: boolean; actionModel?: DownloadableModel;
  onActionItems: () => void; onCancelActionItems: () => void;
  onNext: () => void; onBack: () => void;
}) {
  const verbatim = transcriptionStyle === 'Verbatim';
  const { choices, choose } = useActionChoices();
  return (
    <>
      <Head title={meetings ? 'Clean-up and action items' : 'Cleaning up your text'}
        sub={meetings
          ? 'Once your words are transcribed, two more models can work on them. Both run on this computer.'
          : 'Once your words are transcribed, one more model can tidy them before they are typed. It runs on this computer.'} />

      <section className="wz-job" aria-labelledby="wizard-cleanup-title">
        <div className="wz-job-head">
          <div className="wz-job-copy">
            <h2 className="wz-job-title" id="wizard-cleanup-title">Clean up what I dictate <span className="wz-tag">Beta</span></h2>
            <ModelLine id="wizard-cleanup-model" model={flowScribeModel} on={flowScribe} />
          </div>
          <Switch id="wizard-toggle-flowscribe" label="Clean up what I dictate" on={flowScribe} onChange={setFlowScribe} />
        </div>
        <div className="wz-flow">
          <figure className="wz-flow-box">
            <figcaption>You say</figcaption>
            <p data-testid="wizard-cleanup-said">
              {SAID.map(({ text, as }, i) => (
                <span key={i}>{as === 'written' ? <mark>{text}</mark> : as && !verbatim ? <del>{text}</del> : text}{' '}</span>
              ))}
            </p>
          </figure>
          <span className="wz-flow-arrow" aria-hidden="true">→</span>
          <figure className="wz-flow-box wz-flow-box--out">
            <figcaption>It types</figcaption>
            <p key={transcriptionStyle} data-testid="wizard-cleanup-typed">{verbatim ? VERBATIM : CLEANED}<mark>$1,200</mark>{verbatim ? '.' : '?'}</p>
          </figure>
        </div>
        <ol className="wz-job-steps">
          <li>The speech model writes down what it heard.</li>
          <li>{verbatim
            ? 'The clean-up model adds punctuation, capitals and figures, and keeps every word.'
            : 'The clean-up model takes out fillers, repeats and words you took back, and adds punctuation and figures.'}</li>
          <li>Taurscribe checks the result. If it has a number you didn’t say, or runs on, your own words are typed instead.</li>
        </ol>
        {flowScribe ? (
          <div id="wizard-text-styles" data-testid="wizard-text-styles" className="wz-styles" role="radiogroup" aria-label="How much is cleaned up">
            {STYLES.map(s => (
              <button key={s.id} type="button" role="radio" id={`wizard-style-${s.id.toLowerCase()}`} data-testid={`wizard-style-${s.id.toLowerCase()}`}
                aria-checked={transcriptionStyle === s.id} className={`wz-style${transcriptionStyle === s.id ? ' wz-style--on' : ''}`}
                onClick={() => setTranscriptionStyle(s.id)}>
                <span className="wz-style-title">{s.title}</span>
                <span className="wz-style-body">{s.body}</span>
              </button>
            ))}
          </div>
        ) : <p className="wz-hint">Off: text is typed the way the speech model wrote it.</p>}
      </section>

      {meetings && (
        <section className="wz-job" aria-labelledby="wizard-actions-title">
          <div className="wz-job-head">
            <div className="wz-job-copy">
              <h2 className="wz-job-title" id="wizard-actions-title">Find action items in meetings <span className="wz-tag">Optional</span></h2>
              <ModelLine id="wizard-actions-model" model={actionModel} on={actionItems} />
            </div>
            <Switch id="wizard-toggle-action-items" label="Download the action items model" on={actionItems}
              onChange={on => on ? onActionItems() : onCancelActionItems()} disabled={actionModel?.downloaded === true} />
          </div>
          <div className="wz-flow">
            <figure className="wz-flow-box">
              <figcaption>They say</figcaption>
              <p><b>Marcus</b> The Acme team liked the demo, but they still don’t have the new pricing.</p>
              <p><b>{TASK.who}</b> <mark>{TASK.quote}</mark></p>
            </figure>
            <span className="wz-flow-arrow" aria-hidden="true">→</span>
            <figure className="wz-flow-box wz-flow-box--out">
              <figcaption>It drafts</figcaption>
              <p className="wz-flow-task">{TASK.task}</p>
              <p className="wz-flow-meta">{TASK.who} · {TASK.when}</p>
              <p className="wz-flow-quote">{TASK.at} <q>{TASK.quote}</q></p>
            </figure>
          </div>
          <ol className="wz-job-steps">
            <li>After the call, open the meeting and press “Find action items”.</li>
            <li>The model reads the whole transcript and notes who agreed to do what, and by when.</li>
            <li>Every task has to quote the transcript word for word. Any that doesn’t is left out.</li>
            <li>You choose which ones to keep. Nothing is added until you do.</li>
          </ol>
          {actionItems && (
            <div className="wz-choices" data-testid="wizard-action-choices">
              <h3 className="wz-choices-title">What should it look for?</h3>
              <p className="wz-hint">It always finds what people agreed to do or were asked to do. You can add more, and change this later in Settings → Meetings.</p>
              <div className="wz-card">
                {ACTION_CHOICE_ROWS.map(({ key, id, title, body }) => (
                  <div className="wz-row" key={key}>
                    <div className="wz-row-copy"><span className="wz-row-title">{title}</span><span className="wz-row-desc">{body}</span></div>
                    <Switch id={`wizard-actions-${id}`} label={title} on={choices[key]} onChange={on => choose(key, on)} />
                  </div>
                ))}
              </div>
            </div>
          )}
          <p className="wz-hint">The same model can suggest a title and a summary for a meeting.</p>
        </section>
      )}
      <Nav id="text" onBack={onBack} onNext={onNext} />
    </>
  );
}
