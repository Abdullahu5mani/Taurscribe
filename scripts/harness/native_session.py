#!/usr/bin/env python3
"""Independent assertions for an agent driving an actual native meeting app.

Accepts JSON lines on stdin: {"expect":"clear"}, {"expect":"detected"},
{"finish":true}. The caller operates the real provider UI. No detector state
is injected. This complements the fully automated browser-provider runner.
"""
import argparse
import json
from pathlib import Path
import sys
import time
import ax_driver
from meeting_decider import MeetingDecider
from kit_support import AppSession, OwnedProcesses, Evidence, AssertionFailure, HARNESS, REPO, exclusive_desktop, wait_for


def lifecycle_complete(checkpoints):
    # Additional lobby/preview checks are allowed, but observing only an empty
    # detector must never become a successful provider lifecycle report.
    transitions = []
    for checkpoint in checkpoints:
        if not transitions or transitions[-1] != checkpoint:
            transitions.append(checkpoint)
    return transitions == ['clear', 'detected', 'clear']


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--provider',choices=['teams','zoom'],required=True)
    p.add_argument('--surface',choices=['desktop','browser'],default='desktop')
    p.add_argument('--app',type=Path,default=REPO/'src-tauri/target/debug/bundle/macos/Taurscribe.app/Contents/MacOS/Taurscribe')
    args=p.parse_args()
    evidence=Evidence(HARNESS/'reports'/('native-'+args.provider+'-'+str(time.time_ns())),
        dict(provider=args.provider,surface=args.surface,scope='actual provider; agent-driven UI, independent detector/UI assertions',driver='computer-use agent'))
    processes=OwnedProcesses(evidence)
    app=AppSession(evidence,processes,args.app)
    label={'teams':'Microsoft Teams','zoom':'Zoom'}[args.provider]
    decider=MeetingDecider(backend='rules')
    checkpoints=[]
    try:
        with exclusive_desktop():
            app.start()
            print(json.dumps({'ready':True,'pid':app.proc.pid,'report':str(evidence.dir)}),flush=True)
            for line in sys.stdin:
                command=json.loads(line)
                if command.get('blocked'):
                    evidence.check(False, 'Provider setup blocked', failure_kind='provider_setup', reason=str(command['blocked']))
                if command.get('finish'): break
                want=command.get('expect')
                if want not in ('clear','detected'): raise ValueError('Expected clear or detected')
                def observed():
                    try:
                        snap=ax_driver.snapshot(app.proc.pid)
                        if len(snap.get('elements',[]))<=5: return None
                        ui=decider.assess_meeting_detection(snap,label)
                        native=app.api('/api/status')
                        matches=[m for m in native['detector']['active_meetings'] if m['platform']==args.provider]
                        if bool(matches)==(want=='detected') and ui.get('detected')==(want=='detected'):
                            return snap,native,ui
                    except ax_driver.AXError: return None
                snap,native,ui=wait_for(observed,45,f'{label} {want} in production detection and native UI')
                ordinal=len(evidence.rows)
                (evidence.dir/f'{ordinal}-{want}.json').write_text(json.dumps({'ui':ui,'native':native,'snapshot':snap},indent=2))
                ax_driver.screenshot(app.proc.pid,evidence.dir/f'{ordinal}-{want}.png')
                evidence.check(True,f'Actual {label} is {want} in both detector and UI',native_meetings=native['detector']['active_meetings'])
                checkpoints.append(want)
                print(json.dumps({'passed':True,'expect':want}),flush=True)
            evidence.check(lifecycle_complete(checkpoints), 'Provider lifecycle completed clear → joined → clear',
                failure_kind='incomplete_scenario', checkpoints=checkpoints)
    except Exception as error:
        if not isinstance(error, AssertionFailure):
            evidence.rows.append(dict(name='native provider checkpoint',status='failed',failure_kind='application_or_automation',error=str(error)))
        try:
            snapshot=ax_driver.snapshot(app.proc.pid)
            (evidence.dir/'failure-app.json').write_text(json.dumps(snapshot,indent=2))
            (evidence.dir/'failure-native.json').write_text(json.dumps(app.api('/api/status'),indent=2))
            ax_driver.screenshot(app.proc.pid,evidence.dir/'failure-app.png')
        except Exception: pass
        raise
    finally:
        processes.close();app.cleanup_profile();evidence.write()
    print(json.dumps({'finished':True,'report':str(evidence.dir)}),flush=True)

if __name__=='__main__': main()
