"""Recording preflight regressions; no browser, model or AX permission needed."""
import copy
import importlib
import os
import shutil
import sqlite3
import struct
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from types import ModuleType, SimpleNamespace
from unittest.mock import Mock, patch

from asr_quality import word_error_rate
from audio_quality import measure

import recording_check
import recording_verify
import test_ui_full
import test_vault
import voiceprint_check


class AccessibleMeterTests(unittest.TestCase):
    def test_live_channels_are_independent_and_normalized(self):
        snapshot={'elements':[
            {'text':'Microphone audio level','role':'AXLevelIndicator','value':'.75','value_min':'0','value_max':'1'},
            {'text':'Call audio level','role':'AXLevelIndicator','value':'10','value_description':'10%'}]}
        self.assertEqual(recording_check.mic_meter(snapshot),75)
        self.assertEqual(recording_check.call_meter(snapshot),10)

    def test_transcript_text_is_not_a_meter_and_invalid_values_are_unknown(self):
        for element in [{'text':'Call audio level','role':'AXStaticText','value':'100'},
                        {'text':'Call audio level','role':'AXLevelIndicator','value':'NaN'}]:
            self.assertIsNone(recording_check.call_meter({'elements':[element]}))


class ModelPreflightTests(unittest.TestCase):
    def test_current_picker_loads_selected_model_without_an_old_load_button(self):
        ready={'elements':[{'text':'Switch engine or model; status READY'}]}
        snapshots=[{'elements':[{'index':1,'text':'Switch engine or model; status LOAD REQUIRED'}]},
            {'elements':[{'index':2,'text':'Engine Whisper, active'}]},
            {'elements':[{'index':3,'role':'AXRadioButton','text':'Select model Base English, size 57 MB','checked':True}]},ready,ready]
        checks=[]
        with patch.object(recording_check,'app_snapshot',side_effect=snapshots), \
             patch.object(recording_check.ax_driver,'press') as press, \
             patch.object(recording_check.time,'sleep'):
            recording_check.ensure_model_loaded(SimpleNamespace(pid=123),
                SimpleNamespace(find_load_model_control=lambda snap:None),
                SimpleNamespace(log=lambda *args:None,check=lambda ok,*args:checks.append(ok)))
        self.assertEqual([call.args[1] for call in press.call_args_list],[1,2,3])
        self.assertTrue(all(checks))

    def test_ready_model_does_not_request_another_load(self):
        ready = {"elements": [{"text": "Engine status READY"}]}
        checked = []
        with patch.object(recording_check, "app_snapshot", return_value=ready), \
             patch.object(recording_check.ax_driver, "press") as press:
            recording_check.ensure_model_loaded(SimpleNamespace(pid=123),
                SimpleNamespace(find_load_model_control=lambda snap: None),
                SimpleNamespace(log=lambda *args: None, check=lambda ok, *args: checked.append(ok)))
        press.assert_not_called()
        self.assertEqual(checked, [True])


class ContinuationOracleTests(unittest.TestCase):
    def fixtures(self):
        before = {'id': 3, 'duration_ms': 5000, 'transcript_raw': 'Earlier architectural discussion.'}
        after = {'id': 3, 'duration_ms': 12000,
                 'transcript_raw': before['transcript_raw'] + ' ' + recording_check.CONTINUATION_CLIP[1],
                 'turns': [{'channel': 1, 'start_ms': 6000, 'text': recording_check.CONTINUATION_CLIP[1]}]}
        return before, after

    def checks(self, before, after, ids_after=None, parts_after=2):
        return recording_check.continuation_checks(before, after, {3, 4}, ids_after or {3, 4}, 1, parts_after)

    def test_valid_append_passes_all_independent_postconditions(self):
        self.assertTrue(all(self.checks(*self.fixtures()).values()))

    def test_separate_new_card_is_not_continuation(self):
        before, after = self.fixtures()
        after['id'] = 5
        self.assertFalse(all(self.checks(before, after, {3, 4, 5}).values()))

    def test_replayed_original_without_new_speech_is_not_success(self):
        before, after = self.fixtures()
        after['transcript_raw'] = before['transcript_raw']
        after['turns'] = []
        self.assertFalse(all(self.checks(before, after).values()))

    def test_losing_old_speech_is_not_success(self):
        before, after = self.fixtures()
        after['transcript_raw'] = recording_check.CONTINUATION_CLIP[1]
        self.assertFalse(all(self.checks(before, after).values()))

    def test_wrong_channel_or_pre_seam_speech_is_not_success(self):
        before, after = self.fixtures()
        for change in ({'channel': 0}, {'start_ms': 0}):
            bad = copy.deepcopy(after)
            bad['turns'][0].update(change)
            self.assertFalse(all(self.checks(before, bad).values()))

    def test_duplicate_append_or_unchanged_duration_is_not_success(self):
        before, after = self.fixtures()
        self.assertFalse(all(self.checks(before, after, parts_after=3).values()))
        after['duration_ms'] = before['duration_ms']
        self.assertFalse(all(self.checks(before, after).values()))


class SelectedMeetingOracleTests(unittest.TestCase):
    def test_current_transcript_tab_scopes_text_after_catalog_and_summary(self):
        snap={'elements':[{'text':'Old meeting words','role':'AXStaticText'},
            {'text':'Transcript','role':'AXRadioButton'}, {'text':'The current conversation','role':'AXStaticText'}]}
        text=recording_check.visible_meeting_transcript(snap)
        self.assertIn('current conversation',text)
        self.assertNotIn('Old meeting words',text)

    def test_transcript_word_in_static_content_is_not_a_tab(self):
        self.assertEqual(recording_check.visible_meeting_transcript({'elements':[{'text':'Transcript','role':'AXStaticText'}]}),'')

    def test_similar_transcript_in_an_older_meeting_is_rejected(self):
        snapshot = {'elements': [{'role': 'AXTextField', 'text': 'Meeting title', 'value': 'Old room'}]}
        self.assertFalse(recording_check.saved_meeting_is_selected(snapshot, {'title': 'New room'}))

    def test_review_title_does_not_prove_catalog_selection(self):
        snapshot = {'elements': [
            {'role': 'AXTextField', 'text': 'Meeting title', 'value': 'Old room'},
            {'role': 'AXTextField', 'text': 'Meeting title', 'value': 'New room'},
            {'text': 'Save & View Notes'}]}
        self.assertFalse(recording_check.saved_meeting_is_selected(snapshot, {'title': 'New room'}))

    def test_exact_selected_meeting_without_review_modal_is_accepted(self):
        snapshot = {'elements': [{'role': 'AXTextField', 'text': 'Meeting title', 'value': 'New room'}]}
        self.assertTrue(recording_check.saved_meeting_is_selected(snapshot, {'title': 'New room'}))


class PauseContractTests(unittest.TestCase):
    def test_successful_but_unsupported_pause_fails_the_oracle(self):
        response = Mock(status=200)
        response.read.return_value = b'{"success": true, "detail": "Capture paused"}'
        response.__enter__ = Mock(return_value=response)
        response.__exit__ = Mock(return_value=False)
        def check(ok, *args):
            if not ok:
                raise AssertionError(args[0])
        with patch.dict('os.environ', {'TAURSCRIBE_CONTROL_TOKEN': 'unit-test-token'}), \
             patch.object(recording_check, 'api', return_value={'recording': {'is_recording': True}}), \
             patch.object(recording_check.urllib.request, 'urlopen', return_value=response):
            with self.assertRaisesRegex(AssertionError, 'honestly rejects'):
                recording_check.verify_pause_rejected(SimpleNamespace(check=check), recording=True)

class ModelLoadFailureTests(unittest.TestCase):
    def test_failed_load_is_reported_without_waiting_for_the_full_timeout(self):
        load = {"elements": [{"text": "Engine status LOAD REQUIRED"}, {"index": 0, "text": "Load model"}]}
        failed = {"elements": [{"text": "Engine status ERROR"}]}
        checked = []
        with patch.object(recording_check, "app_snapshot", side_effect=[load, failed, failed]), \
             patch.object(recording_check.ax_driver, "press"), \
             patch.object(recording_check.time, "sleep") as sleep:
            recording_check.ensure_model_loaded(SimpleNamespace(pid=123),
                SimpleNamespace(find_load_model_control=lambda snap: snap["elements"][-1]),
                SimpleNamespace(log=lambda *args: None, check=lambda ok, *args: checked.append(ok)))
        sleep.assert_not_called()
        self.assertEqual(checked, [False])

    def test_missing_engine_status_is_not_treated_as_ready(self):
        checked = []
        with patch.object(recording_check, "app_snapshot", return_value={"elements": []}):
            recording_check.ensure_model_loaded(SimpleNamespace(pid=123),
                SimpleNamespace(find_load_model_control=lambda snap: None),
                SimpleNamespace(log=lambda *args: None, check=lambda ok, *args: checked.append(ok)))
        self.assertEqual(checked, [False])

    def test_waits_for_ready_after_the_load_button_disappears(self):
        snapshots = [
            {"elements": [{"text": "Switch engine or model; status LOAD REQUIRED"},
                          {"index": 1, "text": "Load model"}]},
            {"elements": [{"text": "Switch engine or model; status LOADING"}]},
            {"elements": [{"text": "Switch engine or model; status READY"}]},
            {"elements": [{"text": "Switch engine or model; status READY"}]},
        ]
        checked = []
        decider = SimpleNamespace(find_load_model_control=lambda snap: next(
            (e for e in snap["elements"] if e["text"] == "Load model"), None))
        report = SimpleNamespace(log=lambda *args: None,
                                 check=lambda ok, *args: checked.append(ok))
        with patch.object(recording_check, "app_snapshot", side_effect=snapshots), \
             patch.object(recording_check.ax_driver, "press") as press, \
             patch.object(recording_check.time, "sleep") as sleep:
            recording_check.ensure_model_loaded(SimpleNamespace(pid=123), decider, report)
        press.assert_called_once_with(123, 1)
        sleep.assert_called_once_with(0.5)
        self.assertEqual(checked, [True])


class MicrophonePreferenceTests(unittest.TestCase):
    def test_failed_capture_is_stopped_before_native_input_is_restored(self):
        events = []
        response = Mock()
        response.read.return_value = b'{"success": true}'
        response.__enter__ = Mock(return_value=response)
        response.__exit__ = Mock(return_value=False)
        def stop(request, **kwargs):
            events.append(('stop', request.full_url))
            return response
        with patch.dict('os.environ', {'TAURSCRIBE_CONTROL_TOKEN': 'unit-test-token'}), \
             patch.object(recording_check, 'api', side_effect=[
                 {'recording': {'selected_input_device': 'Original', 'is_recording': False}},
                 {'recording': {'is_recording': True}}]), \
             patch.object(recording_check, 'select_app_microphone', side_effect=lambda app, name, report: events.append(('input', name))), \
             patch.object(recording_check.urllib.request, 'urlopen', side_effect=stop):
            with self.assertRaisesRegex(RuntimeError, 'capture failed'):
                with recording_check.app_microphone_for_test(SimpleNamespace(), SimpleNamespace(log=Mock())):
                    raise RuntimeError('capture failed')
        self.assertEqual(events, [('input', recording_check.LOCAL_MIC_DEVICE),
                                 ('stop', 'http://127.0.0.1:8766/api/capture/stop'), ('input', 'Original')])

    def test_restores_explicit_native_preference_after_capture_failure(self):
        app, report = SimpleNamespace(), SimpleNamespace(log=Mock())
        with patch.object(recording_check, 'api', return_value={'recording': {'selected_input_device': 'Original microphone'}}), \
             patch.object(recording_check, 'select_app_microphone') as select:
            with self.assertRaisesRegex(RuntimeError, 'capture failed'):
                with recording_check.app_microphone_for_test(app, report):
                    raise RuntimeError('capture failed')
        self.assertEqual([call.args[1] for call in select.call_args_list],
                         [recording_check.LOCAL_MIC_DEVICE, 'Original microphone'])

    def test_system_default_preference_is_restored_as_default(self):
        with patch.object(recording_check, 'api', return_value={'recording': {'selected_input_device': None}}), \
             patch.object(recording_check, 'select_app_microphone') as select:
            with recording_check.app_microphone_for_test(SimpleNamespace(), SimpleNamespace(log=Mock())):
                pass
        self.assertEqual([call.args[1] for call in select.call_args_list], [recording_check.LOCAL_MIC_DEVICE, None])

    def test_failed_setup_still_attempts_original_preference(self):
        with patch.object(recording_check, 'api', return_value={'recording': {'selected_input_device': 'Original'}}), \
             patch.object(recording_check, 'select_app_microphone', side_effect=[RuntimeError('input failed'), None]) as select:
            with self.assertRaisesRegex(RuntimeError, 'input failed'):
                with recording_check.app_microphone_for_test(SimpleNamespace(), SimpleNamespace(log=Mock())):
                    self.fail('Cannot capture after failed setup')
        self.assertEqual(select.call_args_list[-1].args[1], 'Original')


class SavedMeetingSignalTests(unittest.TestCase):
    """The copied recording gate: empty audio is not a saved meeting.

    recording_check._record_conversation and local_lab.run both require two
    channels, RMS above 0.002, correlation under 0.5, and WER at or under
    MAX_CHANNEL_WER (0.45, written `wer<=.45` in local_lab.py). These fixtures
    are the samples those checks read. channel_correlation and
    audio_quality.measure do not agree when a channel has no variance; that
    disagreement is current behavior, not a bug for this test to fix.
    """

    def write_wav(self, directory, name, samples, channels, rate=8000):
        pcm = struct.pack('<' + 'f' * len(samples), *samples)
        block = channels * 4
        fmt = struct.pack('<HHIIHH', 3, channels, rate, rate * block, block, 32)
        def chunk(tag, body):
            pad = b'\x00' if len(body) % 2 else b''
            return tag + struct.pack('<I', len(body)) + body + pad
        body = chunk(b'fmt ', fmt) + chunk(b'data', pcm)
        path = Path(directory) / f'{name}.wav'
        path.write_bytes(b'RIFF' + struct.pack('<I', 4 + len(body)) + b'WAVE' + body)
        return path

    def test_empty_stereo_is_not_a_saved_meeting_and_distinct_audio_is(self):
        saved = [1.0, -1.0, -1.0, 1.0]
        copied = [1.0, 1.0, -1.0, -1.0]
        empty = [0.0, 0.0, 0.0, 0.0]
        silent_call = [1.0, 0.0, -1.0, 0.0]
        with tempfile.TemporaryDirectory() as temp:
            saved_path = self.write_wav(temp, 'saved', saved, 2)
            copied_path = self.write_wav(temp, 'copied', copied, 2)
            empty_path = self.write_wav(temp, 'empty', empty, 2)
            silent_path = self.write_wav(temp, 'silent-call', silent_call, 2)
            mono_path = self.write_wav(temp, 'mono', [1.0, -1.0], 1)
            saved_wav = recording_check.channel_rms(str(saved_path))
            empty_wav = recording_check.channel_rms(str(empty_path))
            silent_wav = recording_check.channel_rms(str(silent_path))
            mono_wav = recording_check.channel_rms(str(mono_path))
            saved_corr = recording_check.channel_correlation(str(saved_path))
            copied_corr = recording_check.channel_correlation(str(copied_path))
            empty_corr = recording_check.channel_correlation(str(empty_path))
            silent_corr = recording_check.channel_correlation(str(silent_path))

        self.assertEqual(saved_wav, {'channels': 2, 'rate': 8000, 'bits': 32, 'seconds': 0.0, 'rms': [1.0, 1.0]})
        self.assertEqual(saved_corr, -1.0)
        self.assertEqual(copied_corr, 1.0)
        self.assertEqual(empty_wav['rms'], [0.0, 0.0])
        self.assertEqual(empty_corr, 0.0)
        self.assertEqual(silent_wav['rms'], [1.0, 0.0])
        self.assertEqual(silent_corr, 0.0)
        self.assertEqual(mono_wav['channels'], 1)

        saved_measure = measure(saved, 2, 8000)
        empty_measure = measure(empty, 2, 8000)
        silent_measure = measure(silent_call, 2, 8000)
        self.assertEqual([c['rms'] for c in saved_measure['channel_metrics']], [1.0, 1.0])
        self.assertEqual(saved_measure['channel_correlation'], -1.0)
        self.assertEqual([c['rms'] for c in empty_measure['channel_metrics']], [0.0, 0.0])
        # Zero variance: channel_correlation returns 0.0 and measure returns None.
        self.assertIsNone(empty_measure['channel_correlation'])
        self.assertIsNone(silent_measure['channel_correlation'])

        self.assertEqual(recording_check.MAX_CHANNEL_WER, 0.45)
        self.assertTrue(saved_wav['channels'] == 2 and min(saved_wav['rms']) > 0.002 and saved_corr < 0.5)
        self.assertFalse(min(empty_wav['rms']) > 0.002)
        self.assertFalse(min(silent_wav['rms']) > 0.002)
        self.assertFalse(copied_corr < 0.5)
        self.assertNotEqual(mono_wav['channels'], 2)
        # The same WER limit both copies apply. An empty transcript is not a saved meeting.
        reference = 'one two three four'
        self.assertEqual(word_error_rate(reference, reference), 0)
        self.assertEqual(word_error_rate(reference, 'one two three wrong'), 0.25)
        self.assertLessEqual(word_error_rate(reference, 'one two three wrong'), recording_check.MAX_CHANNEL_WER)
        self.assertEqual(word_error_rate(reference, ''), 1)
        self.assertGreater(word_error_rate(reference, ''), recording_check.MAX_CHANNEL_WER)
        self.assertEqual(word_error_rate(reference, 'one two wrong wrong'), 0.5)
        self.assertGreater(word_error_rate(reference, 'one two wrong wrong'), recording_check.MAX_CHANNEL_WER)


class DynamicControlEnvTests(unittest.TestCase):
    """15-S-1: control port, token, and data dir resolve dynamically after import."""

    def _json_response(self, payload: bytes):
        response = Mock(status=200)
        response.read.return_value = payload
        response.__enter__ = Mock(return_value=response)
        response.__exit__ = Mock(return_value=False)
        return response

    def test_select_app_microphone_and_history_queries_follow_post_import_env(self):
        with tempfile.TemporaryDirectory() as temp:
            db_path = Path(temp) / "transcript_history.db"
            con = sqlite3.connect(db_path)
            try:
                con.execute("CREATE TABLE transcriptions (id INTEGER PRIMARY KEY, transcript TEXT, engine TEXT, model_id TEXT)")
                con.execute("INSERT INTO transcriptions VALUES (1, 'hello', 'whisper', 'tiny')")
                con.execute("INSERT INTO transcriptions VALUES (2, 'world', 'cohere2', 'cohere-transcribe-2.0-nano')")
                con.execute("CREATE TABLE meetings (id INTEGER PRIMARY KEY, parts INTEGER)")
                con.execute("INSERT INTO meetings VALUES (7, 3)")
                con.commit()
            finally:
                con.close()

            env = {
                "TAURSCRIBE_CONTROL_PORT": "19876",
                "TAURSCRIBE_CONTROL_TOKEN": "dynamic-token",
                "TAURSCRIBE_HARNESS_DATA_DIR": temp,
            }
            seen_urls = []
            seen_auth = []

            def fake_urlopen(request, **kwargs):
                seen_urls.append(request.full_url)
                seen_auth.append(request.get_header("Authorization"))
                if request.full_url.endswith("/api/capture/input"):
                    return self._json_response(b'{"success": true}')
                return self._json_response(b'{"recording": {"selected_input_device": "BlackHole 2ch"}}')

            with patch.dict(os.environ, env, clear=False), \
                 patch.object(recording_check.urllib.request, "urlopen", side_effect=fake_urlopen), \
                 patch.object(recording_verify.urllib.request, "urlopen", side_effect=fake_urlopen):
                recording_check.select_app_microphone(SimpleNamespace(), "BlackHole 2ch", SimpleNamespace(log=Mock()))
                self.assertEqual(recording_check.dictation_history_count(), 2)
                self.assertEqual(recording_check.meeting_parts(7), 3)
                self.assertEqual(len(test_ui_full.history_rows()), 2)
                self.assertEqual(test_ui_full.settings_json(), Path(temp) / "settings.json")
                self.assertEqual(test_ui_full.models_dir(), Path(temp) / "models")

            self.assertEqual(
                seen_urls,
                [
                    "http://127.0.0.1:19876/api/capture/input",
                    "http://127.0.0.1:19876/api/status",
                ],
            )
            self.assertEqual(seen_auth, ["Bearer dynamic-token", "Bearer dynamic-token"])

    def test_voiceprint_cleanup_and_test_ui_full_api_follow_post_import_env(self):
        with tempfile.TemporaryDirectory() as temp:
            expected_db = Path(temp) / "transcript_history.db"
            connected = []
            fake_con = Mock()
            fake_con.execute.return_value = []

            def fake_connect(path, *args, **kwargs):
                connected.append(Path(path))
                return fake_con

            seen_urls = []

            def fake_urlopen(request, **kwargs):
                seen_urls.append(request.full_url)
                return self._json_response(b'{"ok": true}')

            env = {
                "TAURSCRIBE_CONTROL_PORT": "19878",
                "TAURSCRIBE_CONTROL_TOKEN": "vp-token",
                "TAURSCRIBE_HARNESS_DATA_DIR": temp,
            }
            report = SimpleNamespace(dir=Path(temp), log=Mock())
            with patch.dict(os.environ, env, clear=False), \
                 patch.object(voiceprint_check.sqlite3, "connect", side_effect=fake_connect), \
                 patch.object(voiceprint_check, "vault", return_value=[]), \
                 patch.object(test_ui_full.urllib.request, "urlopen", side_effect=fake_urlopen):
                voiceprint_check._cleanup(report, [], set())
                test_ui_full.api("/api/status")

            self.assertEqual(connected, [expected_db])
            self.assertEqual(seen_urls, ["http://127.0.0.1:19878/api/status"])

    def test_kit_mode_requires_explicit_harness_data_dir(self):
        clean_env = {k: v for k, v in os.environ.items() if k != "TAURSCRIBE_HARNESS_DATA_DIR"}
        clean_env["TAURSCRIBE_TEST_PROFILE"] = "run-deadbeef"
        with patch.dict(os.environ, clean_env, clear=True):
            with self.assertRaisesRegex(RuntimeError, "TAURSCRIBE_HARNESS_DATA_DIR"):
                recording_check.history_db()

        clean_env["TAURSCRIBE_HARNESS_DATA_DIR"] = str(recording_verify.USER_APP_SUPPORT)
        with patch.dict(os.environ, clean_env, clear=True):
            with self.assertRaisesRegex(RuntimeError, "user profile"):
                recording_check.history_db()


class AppleScriptTimeoutTests(unittest.TestCase):
    """15-S-4: AppleScript invocations enforce a timeout, kill, and raise."""

    @unittest.skipUnless(shutil.which("osascript"), "osascript is macOS-only")
    def test_hanging_osascript_delay_raises_within_timeout(self):
        started = time.monotonic()
        with self.assertRaises(subprocess.TimeoutExpired):
            recording_verify.run_osascript("delay 120", timeout=0.3)
        elapsed = time.monotonic() - started
        self.assertLess(elapsed, 5.0)

    def test_test_ui_full_applescript_helpers_pass_explicit_timeout(self):
        with patch.object(recording_verify.subprocess, "run",
                          side_effect=subprocess.TimeoutExpired(["osascript"], 0.5)) as run_mock:
            with self.assertRaises(subprocess.TimeoutExpired):
                test_ui_full.textedit_text(timeout=0.5)
            self.assertEqual(run_mock.call_args.kwargs["timeout"], 0.5)

            with self.assertRaises(subprocess.TimeoutExpired):
                test_ui_full.bring_to_front(1234, timeout=0.5)
            self.assertEqual(run_mock.call_args.kwargs["timeout"], 0.5)

    def test_meeting_opener_enforces_timeout_on_start_admit_and_stop(self):
        injected = "websocket" not in sys.modules
        had_cdp_guest = "cdp_guest" in sys.modules
        if injected:
            sys.modules["websocket"] = ModuleType("websocket")
        try:
            meeting_opener = importlib.import_module("meeting_opener")
            opener = meeting_opener.MeetingOpener(mode="google-meet", osascript_timeout=0.5)
            opener.meeting_url = "https://meet.google.com/abc-defg-hij"
            opener.page = Mock()
            opener.proc = Mock()
            opener.httpd = Mock()

            with patch.object(meeting_opener, "run_osascript",
                              side_effect=subprocess.TimeoutExpired(["osascript"], 0.5)) as run_mock:
                with self.assertRaises(subprocess.TimeoutExpired):
                    opener.start()
                self.assertEqual(run_mock.call_args.kwargs["timeout"], 0.5)

                with self.assertRaises(subprocess.TimeoutExpired):
                    opener.admit_pending_guests()
                self.assertEqual(run_mock.call_args.kwargs["timeout"], 0.5)

                with self.assertRaises(subprocess.TimeoutExpired):
                    opener.stop()
                self.assertEqual(run_mock.call_args.kwargs["timeout"], 0.5)

            # Even when close osascript times out, stop() still cleans up owned handles.
            self.assertIsNone(opener.page)
            self.assertIsNone(opener.proc)
            self.assertIsNone(opener.httpd)
        finally:
            if injected:
                sys.modules.pop("meeting_opener", None)
                if not had_cdp_guest:
                    sys.modules.pop("cdp_guest", None)
                sys.modules.pop("websocket", None)


class VaultIsolationTests(unittest.TestCase):
    """15-S-5: test_vault always targets the kit/harness DB, never the user profile."""

    def test_vault_refuses_missing_or_user_profile_data_dir(self):
        clean_env = {k: v for k, v in os.environ.items() if k != "TAURSCRIBE_HARNESS_DATA_DIR"}
        clean_env["TAURSCRIBE_CONTROL_TOKEN"] = "vault-token"
        with patch.dict(os.environ, clean_env, clear=True), \
             patch.object(test_vault.sqlite3, "connect") as connect_mock, \
             patch.object(test_vault.urllib.request, "urlopen") as urlopen_mock:
            with self.assertRaisesRegex(RuntimeError, "TAURSCRIBE_HARNESS_DATA_DIR"):
                test_vault.main()
            connect_mock.assert_not_called()
            urlopen_mock.assert_not_called()

        clean_env["TAURSCRIBE_HARNESS_DATA_DIR"] = str(recording_verify.USER_APP_SUPPORT)
        with patch.dict(os.environ, clean_env, clear=True), \
             patch.object(test_vault.sqlite3, "connect") as connect_mock, \
             patch.object(test_vault.urllib.request, "urlopen") as urlopen_mock:
            with self.assertRaisesRegex(RuntimeError, "user profile"):
                test_vault.main()
            connect_mock.assert_not_called()
            urlopen_mock.assert_not_called()

    def test_vault_cleanup_and_http_target_harness_profile_and_port(self):
        with tempfile.TemporaryDirectory() as temp:
            expected_db = Path(temp) / "transcript_history.db"
            connected = []
            fake_con = Mock()
            fake_con.execute.return_value = []

            def fake_connect(path, *args, **kwargs):
                connected.append(Path(path))
                return fake_con

            seen_urls = []
            response = Mock()
            response.read.return_value = b'[]'
            response.__enter__ = Mock(return_value=response)
            response.__exit__ = Mock(return_value=False)

            def fake_urlopen(request, **kwargs):
                seen_urls.append((request.full_url, request.get_header("Authorization")))
                return response

            env = {
                "TAURSCRIBE_HARNESS_DATA_DIR": temp,
                "TAURSCRIBE_CONTROL_PORT": "19877",
                "TAURSCRIBE_CONTROL_TOKEN": "vault-tok",
            }
            with patch.dict(os.environ, env, clear=False), \
                 patch.object(test_vault.sqlite3, "connect", side_effect=fake_connect), \
                 patch.object(test_vault.urllib.request, "urlopen", side_effect=fake_urlopen):
                test_vault._cleanup([42], set())

            self.assertEqual(connected, [expected_db])
            self.assertEqual(seen_urls, [("http://127.0.0.1:19877/api/vault", "Bearer vault-tok")])


if __name__ == "__main__":
    unittest.main()
