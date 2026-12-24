import { ACTION_CHOICE_ROWS, useActionChoices } from '../../utils/actionChoices';

type Toggle = (id: string, label: string, checked: boolean, onChange: (v: boolean) => void, disabled?: boolean) => React.ReactNode;

/** Settings → Meetings → Action items: what "Find action items" picks up. */
export function MeetingActionItemsSection({ toggle, onSaved }: { toggle: Toggle; onSaved: () => void }) {
    const { choices, choose } = useActionChoices(onSaved);
    return (
        <>
            <h3 className="settings-section-title" style={{ marginTop: '36px' }}>Action items</h3>
            <p className="setting-card-desc">
                “Find action items” always looks for what people agreed to do or were asked to do. Choose what else it picks up.
            </p>
            {ACTION_CHOICE_ROWS.map(({ key, id, title, body }) => (
                <div className="setting-card" style={{ marginTop: '12px' }} key={key}>
                    <div className="setting-card-header">
                        <span className="setting-card-label">{title}</span>
                        {toggle(`meeting-actions-${id}`, title, choices[key], on => choose(key, on))}
                    </div>
                    <p className="setting-card-desc">{body}</p>
                </div>
            ))}
        </>
    );
}
