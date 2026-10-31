"""Real localhost WebRTC/audio acceptance. Detection setup is explicitly injected.

Requires a current debug app, Chrome, BlackHole 2ch, installed model fixtures and
macOS AX/recording permissions. Never uses the user's Chrome profile or history.
"""
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import random
import shutil
import subprocess
import tempfile
import time
from urllib.parse import urlencode

from kit_support import HARNESS, AppSession, OwnedProcesses, available_port, request, wait_for
from asr_quality import word_error_rate

CHROME = Path('/Applications/Google Chrome.app/Contents/MacOS/Google Chrome')


def browser_audio_pid(root, listing):
    """Only the owned browser's audio service, never another Chrome profile."""
    rows=[]
    for line in listing.splitlines():
        parts=line.strip().split(None,2)
        if len(parts)==3 and parts[0].isdigit() and parts[1].isdigit():
            rows.append((int(parts[0]),int(parts[1]),parts[2]))
    descendants={root}
    for _ in rows:
        descendants.update(pid for pid,parent,_ in rows if parent in descendants)
    return next((pid for pid,_,command in rows if pid in descendants and 'audio.mojom.AudioService' in command),None)


def run(evidence, executable, models_from, model='base.en-q5_1', iterations=1, seed=42, audio=True):
    for tool in ['node', 'livekit-server'] + (['SwitchAudioSource', 'ffmpeg','ffprobe'] if audio else []):
        if not shutil.which(tool):
            raise RuntimeError(f'Missing {tool}; see scripts/harness/TESTING.md')
    if not CHROME.is_file():
        raise RuntimeError('Google Chrome is required for the local fixture')
    if not (HARNESS/'livekit/node_modules/livekit-client/dist/livekit-client.umd.js').exists():
        raise RuntimeError('Run npm ci --prefix scripts/harness/livekit')
    if audio:
        devices = subprocess.check_output(['SwitchAudioSource', '-a', '-t', 'input'], text=True)
        if 'BlackHole 2ch' not in devices.splitlines():
            raise RuntimeError('Install BlackHole 2ch before audio acceptance tests')
        if not models_from:
            raise RuntimeError('--models-from must point to installed model fixtures for audio acceptance')

    processes = OwnedProcesses(evidence)
    app = AppSession(evidence, processes, executable, models_from if audio else None, model)
    rng = random.Random(seed)
    page = None
    evidence.metadata.update(scope='local WebRTC + production capture/transcription + native AX',
        detection_scope='injected local_lab fixture; does not validate production Google Meet detection', seed=seed)
    evidence.metadata['livekit_server_version']=subprocess.check_output(['livekit-server','--version'],text=True).strip()
    evidence.metadata['fixture_dependencies']=json.loads((HARNESS/'livekit/package.json').read_text())['dependencies']
    with tempfile.TemporaryDirectory(prefix='taurscribe-lab-') as temp:
        try:
            health = app.start()
            wait_for(lambda: app.api('/api/status')['detector']['is_watching'], 20, 'meeting watcher')
            evidence.check(not app.api('/api/status')['detector']['active_meetings'], 'No unrelated meeting active before local fixture')
            scans = app.api('/api/status')['detector']['explicit_scan_count']
            for _ in range(5):
                evidence.check(app.api('/api/status')['detector']['explicit_scan_count']==scans,
                    'Reading diagnostics does not trigger a detection scan')
            port, rtc, tcp, udp = (available_port() for _ in range(4))
            lab_token, key, secret = (os.urandom(24).hex() for _ in range(3))
            config = Path(temp)/'livekit.json'
            config.write_text(json.dumps({'port':rtc, 'bind_addresses':['127.0.0.1'], 'keys':{key:secret},
                'rtc':{'tcp_port':tcp, 'udp_port':udp, 'use_external_ip':False, 'enable_loopback_candidate':True}}))
            config.chmod(0o600)
            processes.start('livekit', ['livekit-server', '--dev', '--node-ip', '127.0.0.1', '--config', str(config)])
            env = os.environ.copy()
            env.update(LAB_PORT=str(port), LAB_RTC_PORT=str(rtc), LAB_CONTROL_TOKEN=lab_token,
                       LAB_API_KEY=key, LAB_API_SECRET=secret, LAB_EVENT_LOG=str(evidence.dir/'server-events.jsonl'))
            processes.start('fixture', ['node', str(HARNESS/'livekit/server.mjs')], env)
            base = f'http://127.0.0.1:{port}'
            def fixture_ready():
                try: return request(base, '/health', lab_token, timeout=1)
                except OSError: return None
            wait_for(fixture_ready, 30, 'LiveKit fixture')
            cdp = available_port()
            browser = processes.start('browser', [str(CHROME), f'--user-data-dir={temp}/chrome', f'--remote-debugging-port={cdp}',
                '--no-first-run', '--no-default-browser-check', '--autoplay-policy=no-user-gesture-required',
                '--window-size=1150,850', base+'/meeting?'+urlencode({'token':lab_token})])
            from cdp_guest import CDPPage
            import ax_driver
            page = CDPPage(cdp)
            def browser_value(expression):
                value=page.evaluate(expression)
                if isinstance(value,str) and value.startswith('Error:'):
                    raise RuntimeError('Browser evaluation failed: '+value)
                return value
            wait_for(lambda: browser_value('!!window.LivekitClient'), 20, 'locally served browser SDK')
            def click(selector):
                page.evaluate(f'document.querySelector({json.dumps(selector)}).click(); true')
            def snapshot(name):
                # WebKit may defer its AX tree until the app is activated once.
                subprocess.run(['osascript','-e',f'tell application "System Events" to set frontmost of (first process whose unix id is {health["pid"]}) to true'],
                    capture_output=True,timeout=10,check=True)
                def visible():
                    snap=ax_driver.snapshot(health['pid'])
                    return snap if snap.get('elements') else None
                snap = wait_for(visible,30,'native app accessibility tree')
                (evidence.dir/(name+'.json')).write_text(json.dumps(snap, indent=2))
                image = evidence.dir/(name+'.png')
                window_id=subprocess.check_output([str(ax_driver.ensure_built()),'windowid',str(health['pid'])],text=True,timeout=10).strip()
                subprocess.run(['screencapture', '-x','-l',window_id,str(image)], capture_output=True,timeout=10)
                return snap
            def joined():
                click('#join')
                wait_for(lambda: browser_value('window.lab.connected'), 30, 'browser room connection')
                state = request(base, '/state', lab_token)
                evidence.check(any(p['identity']=='browser-host' for p in state['participants']), 'Server independently confirms browser membership')
                return state
            def inject(iteration=0):
                # meeting-record captures an audio-I/O process, which in Chrome
                # is its audio-service child rather than the browser parent.
                capture_pid=wait_for(lambda: browser_audio_pid(browser.pid,subprocess.check_output(['ps','-axo','pid=,ppid=,command='],text=True)),15,'owned Chrome audio service')
                app.api('/api/simulate/meeting-join', {'platform':'local_lab', 'pid':capture_pid,
                    'app_name':'Google Chrome', 'title':'Taurscribe Local Lab', 'url':base+f'/meeting?scenario={iteration}'})
                wait_for(lambda: any(m['platform']=='local_lab' for m in app.api('/api/status')['detector']['active_meetings']), 5)
            joined()
            inject()
            time.sleep(.5)
            snap = snapshot('local-joined-app')
            evidence.check(any('Taurscribe Local Lab' in e.get('text','') for e in snap.get('elements',[])), 'Native UI displays the local fixture meeting')
            # Put the actual app on its Meetings page before asserting its call
            # controls; changing backend recording state does not navigate tabs.
            meeting_tab = next((e for e in snap.get('elements',[]) if e.get('role')=='AXRadioButton'
                and 'Meeting detection and dual-channel recording mode' in e.get('text','')), None)
            if meeting_tab:
                ax_driver.press(health['pid'],meeting_tab['index'],expect=meeting_tab['text'])
            if not audio:
                click('#leave'); wait_for(lambda: not browser_value('lab.connected'), 10)
                app.api('/api/simulate/meeting-leave', {})
                evidence.check(not app.api('/api/status')['detector']['active_meetings'], 'Local fixture clears after leave')
                return
            app.api('/api/capture/input', {'name':'BlackHole 2ch'})
            from recording_check import HOST_INTRO, HOST_CROSSTALK, GUEST_CROSSTALK, CLIPS, speak_locally
            pool = ThreadPoolExecutor(max_workers=2)
            def remote(clip):
                return request(base, '/publish', lab_token, {'clip':clip}, timeout=90)
            def start(source):
                wait_for(lambda: not app.api('/api/status')['recording']['transition_active'],30,'previous native recording operation to finish')
                app.api('/api/capture/start', {'audio_source':source, 'model_id':model, 'engine':'whisper', 'denoise':False}, timeout=120)
                evidence.check(app.api('/api/status')['recording']['is_recording'], 'Native capture started', source=source)
                usage=subprocess.check_output(['ps','-o','rss=,pcpu=','-p',str(health['pid'])],text=True).split()
                evidence.event('app_resources',rss_kib=int(usage[0]),cpu_percent=float(usage[1]))
            try:
                for iteration in range(iterations):
                    delay = rng.uniform(.1,.7)
                    evidence.event('scenario', iteration=iteration, delay_s=delay)
                    before = {m['id'] for m in app.api('/api/meetings')}
                    dictations = app.history_count()
                    subscriptions=browser_value('lab.subscriptions')
                    prime=pool.submit(request,base,'/publish',lab_token,{'prime':True},90)
                    wait_for(lambda: browser_value('lab.subscriptions')>subscriptions,15,'remote media track before process capture')
                    time.sleep(.5)
                    start('dual_channel')
                    prime.result()
                    time.sleep(delay)
                    wait_for(lambda: any('Stop & Transcribe Call' in e.get('text','') for e in ax_driver.snapshot(health['pid']).get('elements',[])), 15, 'native recording UI')
                    live = snapshot(f'capture-{iteration}')
                    evidence.check(any('Stop & Transcribe Call' in e.get('text','') for e in live.get('elements',[])), 'Native UI shows recording control')
                    capture = app.api('/api/status').get('capture') or {}
                    evidence.check(str(capture.get('target','')).startswith('Process') and not capture.get('fell_back_to_system'),
                        'Production capture targets the meeting browser process', diagnostics=capture)
                    mic = speak_locally(HOST_INTRO[0]); evidence.check(mic.wait(timeout=40)==0, 'Known host speech played into virtual microphone')
                    # TAURSCRIBE_CHAOS=output: move the default output device away while
                    # the remote speaks, then back (an AirPods-style route change).
                    from recording_check import CHAOS, chaos_flip_output, chaos_restore_output
                    class _Log:
                        def log(self, tag, msg): evidence.event('chaos', tag=tag, message=msg)
                    original_output = chaos_flip_output(_Log(), f'iteration {iteration}')
                    try:
                        remote(CLIPS[0][0])
                    finally:
                        if original_output:
                            time.sleep(1.0); chaos_restore_output(_Log(), original_output); time.sleep(2.0)
                    if original_output:
                        rec = app.api('/api/status')['recording']
                        evidence.check(rec['is_recording'] and rec['is_dual_channel'], 'Recording survives the output device switching twice', recording=rec)
                    mic = speak_locally(HOST_CROSSTALK[0]); overlap = pool.submit(remote, GUEST_CROSSTALK[0])
                    evidence.check(mic.wait(timeout=40)==0, 'Host overlap fixture played'); overlap.result()
                    remote(CLIPS[1][0])
                    time.sleep(.5)
                    observed = browser_value('JSON.parse(JSON.stringify(lab))')
                    evidence.check(observed['subscriptions']>=3 and observed['rmsPeak']>.002 and not observed['error'],
                        'Browser independently received and decoded remote speech',failure_kind='automation',browser=observed)
                    end_capture=app.api('/api/status').get('capture') or {}
                    if 'output' in CHAOS:
                        # A route change may leave a short filled gap; nothing may be dropped.
                        evidence.check(end_capture.get('dropped_file_seconds')==0 and (end_capture.get('gap_filled_seconds') or 0)<3,
                            'Capture drops nothing and fills under 3 s across the device switch',diagnostics=end_capture)
                    else:
                        evidence.check(end_capture.get('dropped_file_seconds')==0 and end_capture.get('gap_filled_seconds')==0,
                            'Capture reports no dropped recording audio or filled gaps',diagnostics=end_capture)
                    stop = next(e for e in ax_driver.snapshot(health['pid'])['elements']
                                if e.get('role')=='AXButton' and 'Stop & Transcribe Call' in e.get('text',''))
                    ax_driver.press(health['pid'], stop['index'], expect=stop['text'])
                    def saved():
                        recording=app.api('/api/status')['recording']
                        if recording['is_recording'] or recording['transition_active']: return None
                        return next((m for m in app.api('/api/meetings') if m['id'] not in before), None)
                    row = wait_for(saved, 300, 'saved transcription after UI stop')
                    detail = app.api(f'/api/meetings/{row["id"]}')
                    (evidence.dir/f'meeting-{iteration}.json').write_text(json.dumps(detail,indent=2))
                    for channel, reference in [(0,HOST_INTRO[1]+' '+HOST_CROSSTALK[1]), (1,CLIPS[0][1]+' '+GUEST_CROSSTALK[1]+' '+CLIPS[1][1])]:
                        actual = ' '.join(t['text'] for t in detail.get('turns',[]) if t.get('channel')==channel)
                        wer = word_error_rate(reference, actual)
                        evidence.check(wer<=.45, 'Ordered speech transcript meets WER limit', channel=channel, wer=wer, actual=actual)
                    diagnostics = app.api('/api/status').get('processing') or {}
                    from audio_quality import recording
                    kept=evidence.dir/f'recording-{iteration}{Path(detail["audio_path"]).suffix}'
                    shutil.copy2(detail['audio_path'],kept)
                    metrics=recording(kept)
                    (evidence.dir/f'audio-metrics-{iteration}.json').write_text(json.dumps(metrics,indent=2))
                    evidence.check(all(c['clipped_fraction']<.01 for c in metrics['channel_metrics']),
                        'Decoded recording has less than 1% clipping on each channel',metrics=metrics)
                    evidence.check(abs(metrics['seconds']-detail['duration_ms']/1000)<.5,
                        'Saved playback preserves stored recording duration',playback_seconds=metrics['seconds'],stored_ms=detail['duration_ms'])
                    # Finished playback is intentionally mono Opus. Separate
                    # channels are measured before compression by the recorder.
                    rms=diagnostics.get('channel_rms') or []
                    correlation=diagnostics.get('channel_correlation')
                    evidence.check(diagnostics.get('raw_channels')==2 and len(rms)==2 and min(rms)>.002,
                        'Both raw recorded channels contain audio', diagnostics=diagnostics)
                    evidence.check(correlation is not None and correlation<.5,
                        'Raw recorded channels are distinct', correlation=correlation)
                    evidence.check(metrics['channel_metrics'] and min(c['rms'] for c in metrics['channel_metrics'])>.002,
                        'Finished playback contains audible signal', metrics=metrics)
                    evidence.check(app.history_count()==dictations, 'Meeting capture does not pollute dictation history')
                    click('#leave'); wait_for(lambda: not browser_value('lab.connected'), 10)
                    app.api('/api/simulate/meeting-leave', {})
                    evidence.check(not app.api('/api/status')['detector']['active_meetings'], 'Fixture cleared after browser leave')
                    if iteration+1 < iterations: joined(); inject(iteration+1)
                # Exercise the real silence gate on the native microphone path.
                for seconds in [1,2,12]:
                    before_count = app.history_count()
                    start('microphone'); time.sleep(seconds)
                    outcome=app.api('/api/capture/stop', {}, timeout=120).get('data') or {}
                    evidence.check(not app.api('/api/status')['recording']['is_recording'] and app.history_count()==before_count
                        and outcome.get('transcript')=='' and outcome.get('history',{}).get('status')=='skipped',
                        'Silent capture returns empty text and creates no dictation history',seconds=seconds,outcome=outcome)
                # Cancelling active capture must discard it and allow another
                # session. Deliberate silence makes the expectation unambiguous.
                before_count=app.history_count()
                start('microphone'); time.sleep(.5)
                app.api('/api/capture/cancel', {}, timeout=60)
                evidence.check(not app.api('/api/status')['recording']['is_recording'] and app.history_count()==before_count,
                    'Cancelled capture returns idle without a history row')
                start('microphone'); time.sleep(.5)
                app.api('/api/capture/cancel', {}, timeout=60)
                evidence.check(not app.api('/api/status')['recording']['is_recording'], 'Capture restarts successfully after cancellation')
            finally:
                pool.shutdown(wait=True, cancel_futures=True)
        finally:
            if page:
                try:
                    (evidence.dir/'browser-final.json').write_text(json.dumps(page.evaluate('JSON.parse(JSON.stringify(lab))'),indent=2))
                    page.close()
                except Exception: pass
            if hasattr(app, 'proc') and app.proc.poll() is None:
                try:
                    if app.api('/api/status')['recording']['is_recording']:
                        app.api('/api/capture/stop', {}, timeout=120)
                    app.api('/api/capture/input', {'name':None})
                except Exception as error:
                    evidence.event('cleanup_warning', error=str(error))
            processes.close()
            app.cleanup_profile()
