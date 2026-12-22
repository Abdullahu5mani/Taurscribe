import { DEFAULT_MATCH_THRESHOLD, SAVED_MEETING_MIN_THRESHOLD } from './types';

type Toggle = (id: string, label: string, checked: boolean, onChange: (v: boolean) => void, disabled?: boolean) => React.ReactNode;

export function MeetingSpeakersSection({
    diarizationModelDownloaded, speakerModelDownloaded, onOpenModels, toggle,
    separateOverlaps, handleSeparateOverlaps, matchThreshold, setMatchThreshold, handleThreshold,
}: {
    diarizationModelDownloaded: boolean;
    speakerModelDownloaded: boolean;
    onOpenModels: () => void;
    toggle: Toggle;
    separateOverlaps: boolean;
    handleSeparateOverlaps: (enabled: boolean) => void;
    matchThreshold: number;
    setMatchThreshold: (value: number) => void;
    handleThreshold: (value: number) => void;
}) {
    const strictness = matchThreshold >= 0.7 ? 'Strict' : matchThreshold <= 0.52 ? 'Loose' : 'Balanced';
    return (
        <>
            {/* ── Speakers ────────────────────────────────────────── */}
            <h3 className="settings-section-title" style={{ marginTop: '36px' }}>Speakers</h3>

            <div className="setting-card">
                <div className="setting-card-header">
                    <div className="setting-card-label">
                        <span className="status-dot" style={{ background: diarizationModelDownloaded ? 'var(--success)' : 'var(--text-muted)' }} />
                        <span>Speaker separation</span>
                        <span className="setting-card-meta">{diarizationModelDownloaded ? 'Nemotron 3 · up to 8 people' : 'Built-in voice grouping'}</span>
                    </div>
                    {!diarizationModelDownloaded && (
                        <button
                            type="button"
                            id="meetings-download-diarization-model-btn"
                            data-testid="meetings-download-diarization-model-btn"
                            className="about-open-btn"
                            onClick={onOpenModels}
                        >Open Models</button>
                    )}
                </div>
                <p className="setting-card-desc">
                    Splits the call audio into speakers.
                    {diarizationModelDownloaded
                        ? ' Runs once when a meeting ends.'
                        : ' Without the Nemotron model, similar-sounding people can be merged into one speaker.'}
                </p>
                <div className="setting-card-header" style={{ marginTop: '12px' }}>
                    <span className="setting-card-label-plain">Separate people talking at once</span>
                    {toggle('meeting-separate-overlaps', 'Separate people talking at once', separateOverlaps, handleSeparateOverlaps)}
                </div>
                <p className="setting-card-desc" data-testid="meeting-separate-overlaps-desc">
                    In room recordings, when two people talk over each other, each gets their own line.
                    {!(diarizationModelDownloaded && speakerModelDownloaded) && ' Needs the Nemotron and speaker recognition models.'}
                </p>
            </div>

            <div className="setting-card" style={{ marginTop: '12px' }}>
                <div className="setting-card-header">
                    <div className="setting-card-label">
                        <span className="status-dot" style={{ background: speakerModelDownloaded ? 'var(--success)' : 'var(--text-muted)' }} />
                        <span>Speaker recognition</span>
                        <span className="setting-card-meta">CAM++ · 192-d voiceprints</span>
                    </div>
                    {!speakerModelDownloaded && (
                        <button
                            type="button"
                            id="meetings-download-speaker-model-btn"
                            data-testid="meetings-download-speaker-model-btn"
                            className="about-open-btn"
                            onClick={onOpenModels}
                        >Open Models</button>
                    )}
                </div>
                <p className="setting-card-desc">
                    Recognises people you have named in later meetings.
                    {!speakerModelDownloaded && ' Without this model, people are not recognised across meetings.'}
                </p>

                <div className="setting-card-header" style={{ marginTop: '12px' }}>
                    <span className="setting-card-label-plain">Match strictness</span>
                    <span className="setting-card-meta">{strictness} · {matchThreshold.toFixed(2)}</span>
                </div>
                <div className="volume-row" style={{ opacity: speakerModelDownloaded ? 1 : 0.4 }}>
                    <span className="setting-card-meta">Looser</span>
                    <input
                        type="range"
                        id="speaker-match-threshold-slider"
                        data-testid="speaker-match-threshold-slider"
                        aria-label="Speaker match strictness"
                        min={0.45} max={0.85} step={0.01}
                        value={matchThreshold}
                        disabled={!speakerModelDownloaded}
                        onChange={e => setMatchThreshold(Number(e.target.value))}
                        onPointerUp={e => handleThreshold(Number((e.target as HTMLInputElement).value))}
                        onKeyUp={e => handleThreshold(Number((e.target as HTMLInputElement).value))}
                        className="volume-slider"
                    />
                    <span className="setting-card-meta">Stricter</span>
                </div>
                <p className="setting-card-desc" style={{ marginTop: '8px' }}>
                    Looser finds more matches but may confuse similar voices.
                    {matchThreshold < SAVED_MEETING_MIN_THRESHOLD && ` Saved meetings are relabelled at ${SAVED_MEETING_MIN_THRESHOLD.toFixed(2)} or stricter.`}
                    {Math.abs(matchThreshold - DEFAULT_MATCH_THRESHOLD) > 0.001 && (
                        <>
                            {' '}
                            <button
                                type="button"
                                id="speaker-match-threshold-reset"
                                data-testid="speaker-match-threshold-reset"
                                className="ghost-btn"
                                onClick={() => handleThreshold(DEFAULT_MATCH_THRESHOLD)}
                            >Reset</button>
                        </>
                    )}
                </p>
            </div>
        </>
    );
}
