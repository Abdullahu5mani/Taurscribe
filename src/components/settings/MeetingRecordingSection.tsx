import { useEffect, useState } from 'react';
import { loadMeetingLiveDefault, setMeetingLiveDefault } from '../../utils/meetingLive';

type Toggle = (id: string, label: string, checked: boolean, onChange: (v: boolean) => void, disabled?: boolean) => React.ReactNode;

export function MeetingRecordingSection({ toggle }: { toggle: Toggle }) {
    const [liveByDefault, setLiveByDefault] = useState(true);
    useEffect(() => { void loadMeetingLiveDefault().then(setLiveByDefault); }, []);
    return (
        <>
            {/* ── While recording ─────────────────────────────────── */}
            <h3 className="settings-section-title">While a call records</h3>
            <div className="setting-card">
                <div className="setting-card-header">
                    <span className="setting-card-label">Transcribe as the call goes</span>
                    {toggle('meetings-live-transcript-toggle', 'Transcribe calls live while recording', liveByDefault, (on) => {
                        setLiveByDefault(on);
                        void setMeetingLiveDefault(on);
                    })}
                </div>
                <p className="setting-card-desc">
                    Shows what's been said so far while you record. Off saves power: press Transcribe now during a call to catch up whenever you need it.
                    Either way the full transcript, with speakers, is made when the call ends.
                </p>
            </div>
        </>
    );
}
