"""Actual provider calls with production detection; no simulated meeting events."""
import contextlib
import os
import subprocess
import shutil
import time
from kit_support import AppSession, CommandFailure, OwnedProcesses, available_port, wait_for


def run(evidence, executable, models_from, model, providers, recording=True):
    for provider in providers:
        if provider not in ('meet','teams','zoom'):
            raise ValueError('Supported real providers: meet,teams,zoom')
        def scenario():
            attempt=provider+'-'+str(time.time_ns())
            processes=OwnedProcesses(evidence)
            app=AppSession(evidence,processes,executable,models_from if recording else None,model)
            app.log_name='app-'+attempt
            original_input=None
            if recording and shutil.which('SwitchAudioSource'):
                original_input=subprocess.check_output(['SwitchAudioSource','-t','input','-c'],text=True).strip()
            try:
                health=app.start()
                evidence.metadata.setdefault('real_provider_attempts',[]).append(dict(provider=provider,attempt=attempt,app=health,recording=recording))
                # Enable WebKit's AX tree before the provider runner starts.
                subprocess.run(['osascript','-e',f'tell application "System Events" to set frontmost of (first process whose unix id is {health["pid"]}) to true'],
                    capture_output=True,check=True,timeout=10)
                import ax_driver
                def ui_ready():
                    try:
                        snap=ax_driver.snapshot(health['pid'])
                        return snap if len(snap.get('elements',[]))>5 else None
                    except ax_driver.AXError: return None
                snap=wait_for(ui_ready,45,'native app window and accessibility tree')
                (evidence.dir/f'{provider}-preflight-app.txt').write_text(snap.get('table',''))
                env=os.environ.copy()
                env.update(TAURSCRIBE_CONTROL_TOKEN=app.token,TAURSCRIBE_CONTROL_PORT=str(app.port),
                    TAURSCRIBE_HARNESS_PID=str(health['pid']),TAURSCRIBE_HARNESS_DATA_DIR=str(app.data),
                    TAURSCRIBE_HOST_CDP_PORT=str(available_port()),TAURSCRIBE_GUEST_CDP_PORT=str(available_port()),
                    TAURSCRIBE_PROVIDER_REPORT_ROOT=str(evidence.dir),DECIDER_BACKEND='rules')
                env['PYTHONUNBUFFERED']='1'
                env.pop('DECIDER_REQUIRE_MODEL',None)
                from test_decider_meeting_detection import control_env, run as detect_meeting
                name='real-'+attempt
                with (evidence.dir/(name+'.log')).open('w') as log, control_env(env), \
                        contextlib.redirect_stdout(log), contextlib.redirect_stderr(log):
                    result=detect_meeting(provider, check_recording=recording, guest_where='local', check_voiceprints=False)
                if result!='passed':
                    raise CommandFailure(name, 1 if result=='failed' else 2)
            finally:
                if hasattr(app,'proc') and app.proc.poll() is None:
                    try:
                        if app.api('/api/status')['recording']['is_recording']:
                            app.api('/api/capture/cancel',{},timeout=60)
                    except Exception as error: evidence.event('cleanup_warning',error=str(error))
                processes.close()
                app.cleanup_profile()
                if original_input:
                    subprocess.run(['SwitchAudioSource','-t','input','-s',original_input],capture_output=True,check=True,timeout=10)
        evidence.run('real-'+provider,scenario)
