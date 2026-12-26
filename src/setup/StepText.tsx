import type { DownloadableModel } from '../settings/types';
import { ACTION_CHOICE_ROWS, useActionChoices } from '../meetings/actionChoices';
import { Head, Nav, Switch } from './chrome';
import { ActionsDemo, CleanupDemo } from './demos';
import './StepText.css';

const STYLES: Array<{ id: string; title: string; body: string }> = [
  { id: 'Verbatim', title: 'Verbatim', body: 'Every word, with punctuation.' },
  { id: 'Clean', title: 'Clean', body: 'No fillers or repeats.' },
  { id: 'Formatted', title: 'Formatted', body: 'Clean, laid out for the app.' },
];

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
 *  items are found, each with an example, its model and its switch. */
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
        sub={`Optional. ${meetings ? 'Both run' : 'It runs'} on this computer.`} />

      <section className="wz-job" aria-labelledby="wizard-cleanup-title">
        <div className="wz-job-head">
          <div className="wz-job-copy">
            <h2 className="wz-job-title" id="wizard-cleanup-title">Clean up what I dictate <span className="wz-tag">Beta</span></h2>
            <ModelLine id="wizard-cleanup-model" model={flowScribeModel} on={flowScribe} />
          </div>
          <Switch id="wizard-toggle-flowscribe" label="Clean up what I dictate" on={flowScribe} onChange={setFlowScribe} />
        </div>
        <CleanupDemo verbatim={verbatim} />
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
        ) : null}
        <p className="wz-hint">If it writes a number you didn’t say, your own words are typed instead.</p>
      </section>

      {meetings && (
        <section className="wz-job" aria-labelledby="wizard-actions-title">
          <div className="wz-job-head">
            <div className="wz-job-copy">
              <h2 className="wz-job-title" id="wizard-actions-title">Find action items in meetings</h2>
              <ModelLine id="wizard-actions-model" model={actionModel} on={actionItems} />
            </div>
            <Switch id="wizard-toggle-action-items" label="Download the action items model" on={actionItems}
              onChange={on => on ? onActionItems() : onCancelActionItems()} disabled={actionModel?.downloaded === true} />
          </div>
          <ActionsDemo />
          <p className="wz-hint">After a call, press “Find action items” and keep the ones you want. It can suggest a title and summary too.</p>
          {actionItems && (
            <div className="wz-choices" data-testid="wizard-action-choices">
              <h3 className="wz-choices-title">Also look for</h3>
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
        </section>
      )}
      <Nav id="text" onBack={onBack} onNext={onNext} />
    </>
  );
}
