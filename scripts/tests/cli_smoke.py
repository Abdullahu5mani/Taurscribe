#!/usr/bin/env python3
"""End-to-end smoke test of a debug build through its command-line interface.

Starts the app in a disposable test profile (TAURSCRIBE_TEST_PROFILE; needs a
debug build), waits for the window's interface to report ready, transcribes
taurscribe-runtime/samples/jfk.wav with Whisper tiny, and checks the result.
No microphone and no dictation. The profile folder is deleted afterwards.

  python3 scripts/tests/cli_smoke.py --app <path to the debug .app or exe> --model <ggml-tiny.bin>
"""
import argparse, json, os, random, secrets, shutil, subprocess, sys, time, urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def data_dir(name: str) -> Path:
    if sys.platform == "darwin":
        base = Path.home() / "Library/Application Support"
    elif sys.platform == "win32":
        base = Path(os.environ["APPDATA"])
    else:
        base = Path(os.environ.get("XDG_DATA_HOME", Path.home() / ".local/share"))
    return base / f"taurscribe.harness.{name}"


def executable(app: Path) -> Path:
    if app.suffix == ".app":
        return app / "Contents/MacOS/Taurscribe"
    return app


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--app", type=Path, required=True)
    parser.add_argument("--model", type=Path, required=True, help="ggml-tiny.bin")
    parser.add_argument("--timeout", type=float, default=120)
    args = parser.parse_args()
    exe = executable(args.app)
    name = "smoke-" + secrets.token_hex(3)
    data = data_dir(name)
    token, port = secrets.token_hex(16), str(random.randint(41000, 42000))
    env = dict(os.environ, TAURSCRIBE_TEST_MODE="1", TAURSCRIBE_TEST_PROFILE=name,
               TAURSCRIBE_CONTROL_TOKEN=token, TAURSCRIBE_CONTROL_PORT=port)

    def cli(*a: str, timeout: float = 120) -> subprocess.CompletedProcess:
        return subprocess.run([str(exe), *a], env=env, capture_output=True, text=True, timeout=timeout)

    def health() -> dict:
        req = urllib.request.Request(f"http://127.0.0.1:{port}/api/health", headers={"Authorization": f"Bearer {token}"})
        return json.loads(urllib.request.urlopen(req, timeout=1).read())

    data.mkdir(parents=True)
    (data / ".harness-owned").write_text(name)
    (data / "settings.json").write_text(json.dumps(dict(
        setup_complete=True, active_engine="whisper", whisper_model="tiny", auto_record_meetings=False,
        meeting_detection_enabled=False, start_hidden=False, close_behavior="quit", load_model_on_launch=False,
        hotkey_binding={"keys": ["ShiftRight", "F12"], "mode": "hold"})))
    (data / "models").mkdir()
    shutil.copy(args.model, data / "models" / "ggml-tiny.bin")
    app = subprocess.Popen([str(exe)], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    failures = []
    try:
        deadline = time.time() + args.timeout
        while True:
            try:
                health()
                break
            except Exception:
                if time.time() > deadline:
                    raise SystemExit("the app did not start")
                time.sleep(0.5)
        status = {}
        while time.time() < deadline:
            status = json.loads(cli("status", "--json").stdout or "{}")
            if status.get("ui_ready"):
                break
            time.sleep(0.5)
        if not status.get("ui_ready"):
            failures.append(f"the interface never reported ready: {status}")
        result = cli("transcribe", str(ROOT / "taurscribe-runtime/samples/jfk.wav"), "--json", timeout=args.timeout)
        print(result.stdout.strip()[:400] or result.stderr.strip()[:400])
        if "country" not in result.stdout.lower():
            failures.append("the JFK sample was not transcribed")
        log = data / "logs/taurscribe.log"
        if log.exists() and "panicked" in log.read_text(errors="replace"):
            failures.append("the log shows a panic")
    finally:
        app.terminate()
        try:
            app.wait(15)
        except subprocess.TimeoutExpired:
            app.kill()
        if (data / ".harness-owned").read_text() == name:
            shutil.rmtree(data, ignore_errors=True)
    for failure in failures:
        print("FAIL", failure)
    print("PASS" if not failures else f"{len(failures)} failure(s)")
    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
