#!/usr/bin/env python3
"""Local Taurscribe test kit. Requested missing prerequisites fail, never pass."""
import argparse
import contextlib
import datetime
import os
from pathlib import Path
import platform
import subprocess
import sys

from kit_support import HARNESS, REPO, Evidence, exclusive_desktop


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('mode', choices=['smoke','full','stress','model'])
    parser.add_argument('--report-dir', type=Path)
    parser.add_argument('--app', type=Path, default=REPO/'src-tauri/target/debug/bundle/macos/Taurscribe.app/Contents/MacOS/Taurscribe')
    parser.add_argument('--models-from', type=Path)
    parser.add_argument('--asr-model', default='base.en-q5_1')
    parser.add_argument('--iterations', type=int, default=10)
    parser.add_argument('--seed', type=int, default=42)
    parser.add_argument('--local-ui', action='store_true', help='Also run isolated local browser/native UI lifecycle, without audio')
    parser.add_argument('--acceptance-only','--local-only',dest='local_only', action='store_true', help='Full mode: run acceptance without repeating hermetic/frontend suites')
    parser.add_argument('--provider', choices=['meet','teams','zoom','all','local'],default='meet',help='Actual service under test; local simulator must be explicitly selected')
    parser.add_argument('--detection-only',action='store_true',help='Real providers: verify join/detection/leave without audio recording')
    parser.add_argument('--real-meet', action='store_true', help='Add real signed-in Google Meet detection; requires an isolated running test app')
    parser.add_argument('--model-dir', type=Path)
    parser.add_argument('--compare', default='rules,decider-strict,hybrid')
    args = parser.parse_args(argv)
    if args.local_only and args.mode!='full': parser.error('--local-only requires full')
    if not 1<=args.iterations<=1000: parser.error('--iterations must be between 1 and 1000')
    if not args.asr_model or any(c not in 'abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._-' for c in args.asr_model):
        parser.error('Invalid ASR model name')
    directory = args.report_dir or HARNESS/'reports'/('kit-'+datetime.datetime.now().strftime('%Y%m%d-%H%M%S-%f'))
    evidence = Evidence(directory.resolve(), dict(mode=args.mode, seed=args.seed, platform=platform.platform(), python=sys.version,
        navigation_default='rules', assertions='independent code checks', scopes=[]))
    evidence.metadata['git_revision']=subprocess.check_output(['git','rev-parse','HEAD'],cwd=REPO,text=True).strip()
    print(f'Report: {evidence.dir}/index.html', flush=True)
    env = os.environ.copy(); env['DECIDER_BACKEND']='rules'; env.pop('DECIDER_REQUIRE_MODEL',None)
    def command(name, argv, timeout=900):
        evidence.run(name, lambda: evidence.command(name, argv, env=env, timeout=timeout))
    try:
        with exclusive_desktop():
            if args.mode in ('smoke','full') and not args.local_only:
                command('harness-unit', [sys.executable,str(HARNESS/'run_unit_tests.py')])
                command('wav-decoder', ['node','--test',str(HARNESS/'livekit/wav.test.mjs')])
                command('native-detector', ['bun','scripts/cargo-native.ts','test','--lib','meeting_detector::','--','--skip','test_meeting_detector_scan'],1800)
                command('native-silence', ['bun','scripts/cargo-native.ts','test','--lib','dictation_speech::','--','--nocapture'],1800)
                command('native-profile', ['bun','scripts/cargo-native.ts','test','--lib','test_profile::'],1800)
                # Hook tests and component tests run as separate `bun test` processes (see package.json).
                command('frontend', ['bun','run','test'] if args.mode=='full' else
                    ['bun','test','tests/frontend/meetings/meetingBanner.test.ts','tests/frontend/dictation/recordingLifecycle.test.ts','tests/frontend/dictation/hotkeyAndDeviceEvents.test.ts'])
            if args.mode in ('full','stress') and args.provider!='local':
                from real_platforms import run
                providers=['meet','teams','zoom'] if args.provider=='all' else [args.provider]
                for _ in range(args.iterations if args.mode=='stress' else 1):
                    run(evidence,args.app,args.models_from,args.asr_model,providers,recording=not args.detection_only)
            elif args.mode in ('full','stress') or args.local_ui:
                from local_lab import run
                evidence.run('local-lab', lambda: run(evidence,args.app,args.models_from,args.asr_model,
                    iterations=args.iterations if args.mode=='stress' else 1,seed=args.seed,audio=args.mode in ('full','stress')))
            if args.mode=='model':
                command('model-comparison', [sys.executable,str(HARNESS/'compare_deciders.py'),'--compare',args.compare,
                    '--seed',str(args.seed),'--report',str(evidence.dir/'deciders.json')] +
                    (['--model-dir',str(args.model_dir)] if args.model_dir else []),1800)
            if args.real_meet:
                def real_meet():
                    from kit_support import CommandFailure, request
                    from test_decider_meeting_detection import control_env, run as detect_meeting
                    token = os.environ['TAURSCRIBE_CONTROL_TOKEN']
                    base = 'http://127.0.0.1:'+os.environ.get('TAURSCRIBE_CONTROL_PORT','8766')
                    health = request(base,'/api/health',token)
                    if not str(health.get('profile','')).startswith('taurscribe.harness.'):
                        raise RuntimeError('Real Meet runner requires a disposable test app profile')
                    with (evidence.dir/'real-meet.log').open('w') as log, control_env(env), \
                            contextlib.redirect_stdout(log), contextlib.redirect_stderr(log):
                        result = detect_meeting('meet', check_recording=False, guest_where='local', check_voiceprints=False)
                    if result != 'passed':
                        raise CommandFailure('real-meet', 1 if result == 'failed' else 2)
                evidence.run('real-meet',real_meet)
    except KeyboardInterrupt:
        evidence.rows.append(dict(name='runner',status='failed',failure_kind='interrupted',error='Run interrupted'))
    except Exception as error:
        evidence.rows.append(dict(name='runner',status='failed',error=str(error)))
    finally:
        evidence.write()
    failed = sum(r['status']=='failed' for r in evidence.rows)
    print(f'{len(evidence.rows)-failed} passed; {failed} failed. Report: {evidence.dir}/index.html')
    return 1 if failed else 0

if __name__=='__main__':
    raise SystemExit(main())
