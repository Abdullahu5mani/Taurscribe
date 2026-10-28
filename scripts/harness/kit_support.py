"""Process ownership, disposable profiles and local evidence for the test kit."""
from __future__ import annotations
import contextlib
import datetime
import html
import json
import os
from pathlib import Path
import secrets
import shutil
import signal
import subprocess
import sys
import socket
import sqlite3
import time
import urllib.request
import urllib.error

HARNESS = Path(__file__).resolve().parent
REPO = HARNESS.parents[1]


class AssertionFailure(AssertionError):
    def __init__(self, message, failure_kind):
        super().__init__(message)
        self.failure_kind=failure_kind


class CommandFailure(RuntimeError):
    def __init__(self,name,code):
        super().__init__(f'{name} exited {code}; see {name}.log')
        self.returncode=code
        self.failure_kind='prerequisite' if code==2 else 'suite_failure'


def request(base, path, token, body=None, timeout=30):
    req = urllib.request.Request(base + path, data=None if body is None else json.dumps(body).encode(),
        headers={'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'})
    try:
        with urllib.request.urlopen(req, timeout=timeout) as response:
            value = json.load(response)
    except urllib.error.HTTPError as error:
        detail=error.read().decode('utf-8',errors='replace')[:2000]
        raise RuntimeError(f'{path}: HTTP {error.code}: {detail}') from None
    if isinstance(value, dict) and value.get('success') is False:
        raise RuntimeError(value.get('detail', 'App rejected action'))
    return value


def available_port():
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        return sock.getsockname()[1]


def wait_for(predicate, timeout=30, description='condition'):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = predicate()
        if value:
            return value
        time.sleep(.2)
    raise TimeoutError(f'Timed out waiting for {description}')


class Evidence:
    def __init__(self, directory, metadata=None):
        self.dir = Path(directory)
        self.dir.mkdir(parents=True, exist_ok=False)
        self.started = time.monotonic()
        self.rows = []
        self.metadata = metadata or {}
        self.write()

    def event(self, kind, **data):
        row = dict(type=kind, elapsed_s=time.monotonic()-self.started,
                   utc=datetime.datetime.now(datetime.timezone.utc).isoformat(), **data)
        with (self.dir / 'events.jsonl').open('a') as f:
            f.write(json.dumps(row) + '\n')

    def check(self, ok, name, failure_kind='application', **details):
        self.rows.append(dict(name=name, status='passed' if ok else 'failed', failure_kind=None if ok else failure_kind, **details))
        self.event('assertion', **self.rows[-1])
        self.write()
        if not ok:
            raise AssertionFailure(name + ': ' + json.dumps(details),failure_kind)

    def run(self, name, action):
        start = time.monotonic()
        try:
            action()
            self.rows.append(dict(name=name, status='passed', seconds=time.monotonic()-start))
        except Exception as error:
            kind='automation' if isinstance(error,TimeoutError) else 'prerequisite' if isinstance(error,(FileNotFoundError,ModuleNotFoundError)) else 'harness_or_environment'
            kind=getattr(error,'failure_kind',kind)
            self.rows.append(dict(name=name, status='failed', failure_kind=kind, seconds=time.monotonic()-start, error=str(error)))
        finally:
            self.write()

    def command(self, name, argv, env=None, timeout=900):
        with (self.dir / (name + '.log')).open('w') as log:
            proc=None
            try:
                proc = subprocess.Popen(argv, cwd=REPO, env=env, stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
                proc.wait(timeout=timeout)
            except subprocess.TimeoutExpired:
                os.killpg(proc.pid, signal.SIGTERM)
                try: proc.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    os.killpg(proc.pid, signal.SIGKILL)
                    proc.wait(timeout=5)
                raise RuntimeError(f'{name} exceeded {timeout}s; see {name}.log')
            except BaseException:
                # Let the provider runner leave its own call and restore audio
                # on interruption, then bound cleanup of the owned process group.
                if proc is not None and proc.poll() is None:
                    os.killpg(proc.pid,signal.SIGINT)
                    try: proc.wait(timeout=20)
                    except subprocess.TimeoutExpired:
                        os.killpg(proc.pid,signal.SIGKILL)
                        proc.wait(timeout=5)
                raise
        if proc.returncode:
            raise CommandFailure(name,proc.returncode)

    def write(self):
        report = dict(metadata=self.metadata, results=self.rows,
                      passed=sum(r['status']=='passed' for r in self.rows), failed=sum(r['status']=='failed' for r in self.rows))
        (self.dir / 'report.json').write_text(json.dumps(report, indent=2))
        rows = ''.join('<tr><td>' + html.escape(r['name']) + '</td><td>' + r['status'] + '</td><td><pre>' +
                       html.escape(json.dumps({k:v for k,v in r.items() if k not in ('name','status')}, indent=2)) + '</pre></td></tr>' for r in self.rows)
        (self.dir / 'index.html').write_text('<!doctype html><meta charset="utf-8"><title>Taurscribe test report</title>'
            '<style>body{font:16px system-ui;max-width:1200px;margin:40px auto}td{border-bottom:1px solid #bbb;padding:12px;vertical-align:top}pre{white-space:pre-wrap}</style>'
            f'<h1>Taurscribe local test kit</h1><p>{report["passed"]} passed · {report["failed"]} failed</p>'
            '<p>Scopes and prerequisites are recorded in report.json. Missing requested prerequisites fail the run.</p><table>' + rows + '</table>')


@contextlib.contextmanager
def exclusive_desktop():
    """All kit invocations share one lock, including different report directories."""
    lock = Path.home() / '.taurscribe-harness' / 'desktop.lock'
    lock.parent.mkdir(exist_ok=True)
    with lock.open('a') as f:
        try:
            import fcntl
            fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise RuntimeError('Another test kit owns the desktop/audio devices') from None
        yield


class OwnedProcesses:
    def __init__(self, evidence):
        self.evidence, self.processes = evidence, []

    def start(self, name, argv, env=None):
        log = (self.evidence.dir / (name + '.log')).open('w')
        try:
            proc = subprocess.Popen(argv, env=env, cwd=REPO, stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
        except BaseException:
            log.close()
            raise
        self.processes.append((proc, log))
        self.evidence.event('process_started', name=name, pid=proc.pid)
        return proc

    def close(self):
        for proc, log in reversed(self.processes):
            if proc.poll() is None:
                os.killpg(proc.pid, signal.SIGTERM)
                try:
                    proc.wait(timeout=15)
                except subprocess.TimeoutExpired:
                    os.killpg(proc.pid, signal.SIGKILL)
                    proc.wait(timeout=5)
            log.close()


def profile_paths(name):
    if not name or len(name) > 64 or any(c not in 'abcdefghijklmnopqrstuvwxyz0123456789-' for c in name):
        raise ValueError('Invalid disposable profile name')
    if sys.platform != 'darwin':
        raise RuntimeError('Live desktop lab currently supports macOS; hermetic suites work separately')
    base = Path.home() / 'Library' / 'Application Support' / ('taurscribe.harness.' + name)
    return base, base


def assert_profile(health, name, pid):
    data, settings = profile_paths(name)
    if health.get('profile') != 'taurscribe.harness.' + name or health.get('pid') != pid or not health.get('diagnostics_read_only'):
        raise RuntimeError('App identity/profile mismatch; rebuild the debug app with the current kit')
    if Path(health.get('data_dir', '')).resolve() != data.resolve() or Path(health.get('settings_dir', '')).resolve() != settings.resolve():
        raise RuntimeError('App is not using the disposable data/settings directories')


def clone_file(source, target):
    """APFS clone when available; always independent files, never model symlinks."""
    source, target = Path(source), Path(target)
    if source.is_symlink():
        raise ValueError('Model fixtures must be real files, not symlinks: ' + str(source))
    if sys.platform == 'darwin':
        import ctypes
        libc = ctypes.CDLL(None)
        if libc.clonefile(os.fsencode(source), os.fsencode(target), 0) == 0:
            return
    shutil.copy2(source, target)


HARNESS_BUNDLE_ID = 'taurscribe.harness'


def give_test_build_its_own_identity(executable: Path) -> None:
    """Re-label the debug app so macOS keeps its permissions apart from the
    real Taurscribe. Both are ad-hoc signed with the same ID, so granting the
    microphone to one invalidated the other and they kept prompting in turn."""
    bundle = Path(executable).parents[2]
    plist = bundle / 'Contents' / 'Info.plist'
    if not plist.exists():
        return
    current = subprocess.run(['/usr/libexec/PlistBuddy', '-c', 'Print :CFBundleIdentifier', str(plist)],
                             capture_output=True, text=True).stdout.strip()
    if current == HARNESS_BUNDLE_ID:
        return
    subprocess.run(['/usr/libexec/PlistBuddy', '-c', f'Set :CFBundleIdentifier {HARNESS_BUNDLE_ID}', str(plist)], check=True)
    subprocess.run(['codesign', '--force', '--deep', '--sign', '-', '--identifier', HARNESS_BUNDLE_ID, str(bundle)],
                   check=True, capture_output=True)


class AppSession:
    def __init__(self, evidence, processes, executable, models_from=None, model='base.en-q5_1'):
        self.evidence, self.processes = evidence, processes
        self.name = 'run-' + secrets.token_hex(8)
        self.data, self.settings = profile_paths(self.name)
        self.token, self.port = secrets.token_urlsafe(32), available_port()
        self.base = f'http://127.0.0.1:{self.port}'
        self.executable, self.models_from, self.model = Path(executable), models_from, model

    def api(self, path, body=None, timeout=30):
        return request(self.base, path, self.token, body, timeout)

    def start(self):
        if not self.executable.is_file():
            raise RuntimeError('Build a debug app first: ' + str(self.executable))
        self.data.mkdir(parents=True, exist_ok=False)
        (self.data / '.harness-owned').write_text(self.name)
        settings = dict(setup_complete=True, active_engine='whisper', whisper_model=self.model,
                        auto_record_meetings=False, start_hidden=False, close_behavior='quit', auto_unload_timeout_secs=0,
                        hotkey_binding={'keys':['ShiftRight','F12'],'mode':'hold'})
        (self.settings / 'settings.json').write_text(json.dumps(settings))
        if self.models_from:
            source = Path(self.models_from)
            destination = self.data / 'models'; destination.mkdir()
            for leaf in [f'ggml-{self.model}.bin', 'speaker', 'diarization-nemotron3']:
                src, dst = source / leaf, destination / leaf
                if not src.exists():
                    raise RuntimeError('Required installed model fixture is missing: ' + str(src))
                if src.is_dir():
                    shutil.copytree(src, dst, copy_function=clone_file)
                else:
                    clone_file(src, dst)
        env = os.environ.copy()
        env.update(TAURSCRIBE_TEST_MODE='1', TAURSCRIBE_TEST_PROFILE=self.name,
                   TAURSCRIBE_CONTROL_TOKEN=self.token, TAURSCRIBE_CONTROL_PORT=str(self.port))
        argv = [str(self.executable)]
        # Run the app as its own responsible process so macOS asks about (and
        # remembers) Taurscribe's audio permissions, not the launching terminal's.
        disclaim = HARNESS / 'bin' / 'disclaim'
        if sys.platform == 'darwin':
            give_test_build_its_own_identity(self.executable)
            if not disclaim.exists() or disclaim.stat().st_mtime < (HARNESS / 'disclaim.c').stat().st_mtime:
                subprocess.run(['cc', '-O2', '-o', str(disclaim), str(HARNESS / 'disclaim.c')], check=True)
            argv = [str(disclaim)] + argv
        self.proc = self.processes.start(getattr(self,'log_name','app'), argv, env)
        def ready():
            if self.proc.poll() is not None:
                raise RuntimeError('Debug app exited during startup; see app.log')
            try:
                return self.api('/api/health', timeout=1)
            except OSError:
                return None
        health = wait_for(ready, 60, 'isolated app control server')
        assert_profile(health, self.name, self.proc.pid)
        self.evidence.metadata.update(app=health, profile=self.name)
        self.evidence.write()
        return health

    def history_count(self):
        db = self.data / 'transcript_history.db'
        if not db.exists():
            return 0
        with sqlite3.connect(db.as_uri() + '?mode=ro', uri=True) as connection:
            if not connection.execute("SELECT 1 FROM sqlite_master WHERE name='transcriptions'").fetchone():
                return 0
            return connection.execute('SELECT COUNT(*) FROM transcriptions').fetchone()[0]

    def cleanup_profile(self):
        marker = self.data / '.harness-owned'
        if marker.is_file() and marker.read_text() == self.name:
            shutil.rmtree(self.data)
