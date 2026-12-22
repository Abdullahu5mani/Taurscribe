# Testing

Every suite, what it covers, how to run it, and what it needs beyond a
checkout. Suites marked **CI** run on every push (`.github/workflows/build.yml`).

## Everyday checks

```sh
bun run typecheck                 # TypeScript, no emit
bun run lint                      # ESLint (TypeScript + React hooks rules)
bun run test                      # frontend and build-script tests
cd src-tauri && cargo fmt --check # Rust formatting
cd src-tauri && cargo clippy --all-targets -- -D warnings
cd src-tauri && cargo test --lib --tests
cd scripts/harness && python3 run_unit_tests.py
```

All of these run without models, a microphone or a GPU.

## Suites

| Suite | Where | Covers | Run | CI |
|---|---|---|---|---|
| Frontend | `tests/frontend/*.test.ts` | Hooks and components through the hook harness (recording lifecycle, paste queue, overlay, meetings panel, setup wizard), race regressions, IPC contract (every invoked command is registered, every listened event is emitted), build scripts (`ggmlStack`) | `bun run test` | yes |
| Components | `tests/components/*.test.tsx` | Real React rendering in happy-dom: Settings window and tabs (Recording, Meetings, App, Post-processing, Dictionary), library search, bookmarks, tags, meeting pill, notices | `bun run test` | yes |
| App smoke | `tests/app/appSmoke.test.tsx` | The whole app against the dev preview's demo backend | `bun run test` | yes |
| Rust unit | `#[cfg(test)]` modules in `src-tauri/src` | Audio pipeline, final pass, meeting processing, diarization, database writes and migrations, model registry, text injection, detector | `cargo test --lib` | yes, every platform |
| Rust integration | `src-tauri/tests/*.rs` | Audio invariants, speaker boundaries, in-person meetings, meeting playback | `cargo test --tests` | yes |
| Harness unit | `scripts/harness/test_*.py` listed in `run_unit_tests.py` | Meeting decider, guest decisions, recording checks, ASR and audio quality scoring | `python3 run_unit_tests.py` | yes |
| Accessibility contract | `scripts/tests/test_appium_accessibility.py` | Stable ids and ARIA state in the TSX source | `bun run test:accessibility` | yes |
| Release matrix | `scripts/tests/test_ci_release_matrix.py` | The release workflow's flavors | `python3 -m unittest scripts/tests/test_ci_release_matrix.py` | yes |

### Frontend tests

- Hooks render with `tests/frontend/hookHarness.ts`, a small React hook runtime
  without a DOM; `harnessCleanup.ts` (preloaded by `bunfig.toml`) unmounts
  after every test.
- Tauri calls are mocked per file with `mock.module("@tauri-apps/api/core")`
  and `mock.module("@tauri-apps/api/event")`.
- `bun run test` runs four separate `bun test` processes, because the hook
  harness replaces React for its whole process and the component tests
  replace the Tauri API: `tests/frontend`, `tests/components` (happy-dom and
  Testing Library, with the fake backend in `tests/components/backend.ts`),
  `tests/bughunt` (races found by bug hunts, on the same fake backend), then
  `tests/app`.
- Waits longer than a few milliseconds use fake timers
  (`jest.useFakeTimers()` and `jest.advanceTimersByTime`); `settle()` works
  under them.

## Tests that need models or hardware

These are `#[ignore]`d with a reason and skipped by default. Run one with
`cargo test --test <name> -- --ignored --nocapture`.

| Test | Needs |
|---|---|
| `jfk_asr_smoke` | Whisper and Granite models, or Cohere Transcribe 2 |
| `memory_engine_regression` | Whisper and Granite models; Metal on macOS. `TAURSCRIBE_MEMORY_REPORT=<file>` writes a JSON report, `TAURSCRIBE_MEMORY_FORCE_CPU=1` stays on the CPU |
| `meeting_transcript_first` | Whisper and Granite; some cases need the public-room fixture, Nemotron, or a Windows GPU |
| `meeting_playback_stress` | `ffmpeg` and `ffprobe` |
| `speaker_recognition_acceptance` | The neural speaker model and a local voice fixture manifest |
| `in_person_meeting` (two cases) | Installed models |
| `mic_accuracy`, `file_drop_accuracy` | `TAURSCRIBE_EVAL_MANIFEST` and at least one engine; `TAURSCRIBE_LIBRISPEECH_AUDIO_ROOT` if the manifest's paths moved |

Models are found in the app's models folder, as the app finds them.

One library test checks the Cohere loop guard on the meeting minute where Cohere
Transcribe 2 Nano used to repeat "M" hundreds of times. It reads the Nano GGUF and
the clip from fixed paths on the external SSD:
`cargo test --release --lib cohere_nano_loop_guard -- --ignored --nocapture`.

## Running the real app in a test profile

`scripts/tests/cli_smoke.py --app <debug .app> --model <ggml-tiny.bin>` does this
end to end (start, wait for the interface, transcribe the JFK sample); the
`App smoke test` workflow runs it nightly on macOS.

A debug build started with `TAURSCRIBE_TEST_MODE=1` and
`TAURSCRIBE_TEST_PROFILE=<name>` uses a disposable data folder
(`taurscribe.harness.<name>`) instead of your own, and serves the control API
on `TAURSCRIBE_CONTROL_PORT` with `TAURSCRIBE_CONTROL_TOKEN`. The CLI
(`taurscribe status`, `transcribe`, `import-meeting`, `stop-meeting`) talks to
that instance. Use this to check a change end to end without touching your
settings, history or meetings.

## Meeting and UI harness

`scripts/harness/` drives the real app against real or local meetings:

```sh
./scripts/harness/run.sh smoke
./scripts/harness/run.sh full --models-from "<models folder>"
```

See `scripts/harness/TESTING.md` for providers, guests and reports.
`test_ui_full.py` reads its file fixtures from `TAURSCRIBE_FILE_FIXTURES`, and
screenshot scripts write to `TAURSCRIBE_ARTIFACTS_DIR`.

## Windows and Linux

- The Windows installer hooks and repair launcher have PowerShell tests in
  `scripts/tests/` (`test_windows_installer_hooks.ps1`,
  `test_windows_repair_launcher.ps1`).
- `scripts/tests/Dockerfile.win32` and `Dockerfile.local-linux-features` build
  in containers; `run_local_ci_runners.sh` runs them.
