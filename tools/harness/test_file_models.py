#!/usr/bin/env python3
"""Run one real file import through every installed ASR model in the app.

Uses the native Open panel and the Files screen, not the transcription backend
directly. The test removes its file cards and restores the selected engine/model.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import shutil
import sqlite3
import sys
from pathlib import Path

from recording_check import coverage
from asr_quality import word_error_rate
from test_ui_full import (
    APP_SUPPORT,
    FILE_FIXTURES,
    HISTORY_DB,
    App,
    UIReport,
    file_done,
    installed_models,
    load_model,
    open_via_dialog,
)
from voiceprint_check import build_clip


ENGINES = ("Whisper", "Granite", "Cohere Transcribe")
ENGINE_KEYS = {"Whisper": "whisper", "Granite": "granite", "Cohere Transcribe": "cohere2"}
SETTING_KEYS = {"Whisper": "whisper_model", "Granite": "granite_model", "Cohere Transcribe": "cohere2_model"}


def history_ids() -> set[int]:
    with sqlite3.connect(HISTORY_DB) as db:
        return {row[0] for row in db.execute("SELECT id FROM transcriptions")}


def new_history_rows(before: set[int]) -> list[tuple]:
    with sqlite3.connect(HISTORY_DB) as db:
        return db.execute(
            "SELECT id, transcript, engine, model_id, audio_source, source_path, import_method, created_at FROM transcriptions ORDER BY id DESC"
        ).fetchall() if not before else db.execute(
            "SELECT id, transcript, engine, model_id, audio_source, source_path, import_method, created_at FROM transcriptions "
            "WHERE id > ? ORDER BY id DESC", (max(before),)
        ).fetchall()


def selected_model_label(app: App, engine: str) -> str | None:
    installed_models(app, engine)
    def selected() -> str | None:
        labels = [e["text"] for e in app.elements()
                  if e["role"] == "AXRadioButton" and e["text"].startswith("Select model ") and e["checked"]]
        return labels[0] if len(labels) == 1 else None

    try:
        # WebKit can publish the radio row before its selected AXValue. Require
        # an unambiguous selected row, with a bounded wait for that update.
        return app.wait(selected, 5)
    finally:
        if app.has("Engine picker"):
            app.press("Switch engine or model")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--engines", nargs="+", choices=ENGINES, default=list(ENGINES))
    args = parser.parse_args()
    report = UIReport()
    app = App(report)
    app.wait_ready()
    app.go("mic")

    original_engine = json.loads((APP_SUPPORT / "settings.json").read_text()).get("active_engine", "whisper")
    original_picker = {"whisper": "Whisper", "granite": "Granite", "cohere2": "Cohere Transcribe"}.get(original_engine, "Whisper")
    original_label = selected_model_label(app, original_picker)

    source, words = build_clip("1089", "134691", 20)
    FILE_FIXTURES.mkdir(parents=True, exist_ok=True)
    fixture = FILE_FIXTURES / "qa_all_models_reader_1089.wav"
    shutil.copyfile(source, fixture)
    original_audio_hash = hashlib.sha256(fixture.read_bytes()).hexdigest()

    try:
        for engine in args.engines:
            for label in installed_models(app, engine):
                model_name = label.removeprefix("Select model ").split(", size")[0]
                report.section = f"files {engine} {model_name}"
                print(f"\n>>> {report.section}", flush=True)
                if not load_model(app, report, engine, label, timeout=300):
                    report.check(False, "Model loads", label)
                    continue
                report.check(True, "Model loads")
                selected = selected_model_label(app, engine)
                report.check(selected == label, "Requested model is selected", f"selected={selected}")
                expected_id = json.loads((APP_SUPPORT / "settings.json").read_text()).get(SETTING_KEYS[engine])
                app.go("files")
                report.check(app.has("Audio file drop zone") and not app.has("File transcription unavailable"),
                             "Files drop zone is enabled")

                before = history_ids()
                browse = "Browse more audio files" if app.has("Browse more audio files") else "Browse audio files"
                opened = open_via_dialog(app, report, fixture, browse)
                report.check(opened, "Native file picker accepts WAV")
                if not opened:
                    app.go("mic")
                    continue

                done = app.wait(lambda: file_done(app, fixture.name), 300, every=2)
                report.check(bool(done), "File transcription finishes")
                if done:
                    app.press(f"Show transcript for {fixture.name}")
                    report.check(app.has(f"Hide transcript for {fixture.name}"), "Transcript expands in the Files UI")
                    rows = [r for r in new_history_rows(before) if r[4] == fixture.name]
                    report.check(len(rows) == 1, "Exactly one history row is created for the file", f"rows={len(rows)}")
                    row = rows[0] if rows else None
                    report.check(row is not None, "File result saved to history")
                    if row:
                        expected_engine = ENGINE_KEYS[engine]
                        report.check(expected_engine in (row[2] or "").lower(),
                                     "History uses selected engine", f"engine={row[2]}, model={row[3]}")
                        report.check(bool(expected_id) and row[3] == expected_id,
                                     "History uses selected model", f"expected={expected_id}, saved={row[3]}")
                        report.check(bool(row[5]) and Path(row[5]).resolve() == fixture.resolve() and row[6] == "picker",
                                     "History preserves original path and picker provenance", f"path={row[5]}, method={row[6]}")
                        report.check(bool(row[7]), "History records transcription completion time", str(row[7]))
                        score = coverage(words, row[1])
                        report.check(score >= 0.60, "Transcript covers source speech",
                                     f"{score:.0%}: {row[1][:100]}")
                        wer = word_error_rate(words, row[1])
                        report.check(wer <= 0.25, "File transcript word error rate is within 25%", f"WER={wer:.3f}")
                    report.check(fixture.exists() and hashlib.sha256(fixture.read_bytes()).hexdigest() == original_audio_hash,
                                 "Imported source audio remains byte-identical")
                app.screenshot(f"file_{engine}_{model_name.replace(' ', '_')}")
                if app.find(f"Remove {fixture.name}"):
                    app.press(f"Remove {fixture.name}")
                app.go("mic")
    finally:
        if original_label:
            load_model(app, report, original_picker, original_label, timeout=300)
        app.go("files")
        while app.find(f"Remove {fixture.name}"):
            app.press(f"Remove {fixture.name}")
        app.go("mic")
        fixture.unlink(missing_ok=True)

    return report.finish()


if __name__ == "__main__":
    sys.exit(main())
