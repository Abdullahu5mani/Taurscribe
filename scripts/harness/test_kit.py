"""Regression oracles and ownership checks; no app, desktop or real audio needed."""
import json
from pathlib import Path
import sys
import tempfile
import unittest

from asr_quality import word_error_rate
from kit_support import Evidence, profile_paths, assert_profile, AppSession, clone_file
from platforms import GoogleMeet
from recording_check import coverage, MAX_CHANNEL_WER
from local_lab import browser_audio_pid
from compare_deciders import successful
from native_session import lifecycle_complete


class MeetURLTests(unittest.TestCase):
    def test_current_and_invitation_urls_resolve_same_room(self):
        for url in ['https://meet.google.com/abc-defg-hij', 'https://meet.google.com/meet/abc-defg-hij?authuser=1',
                    'https://meet.google.com/meet/abc-defg-hij/#controls']:
            self.assertEqual(GoogleMeet.room_re.fullmatch(url).group(1),'abc-defg-hij')

    def test_non_rooms_and_lookalike_hosts_are_rejected(self):
        for url in ['https://meet.google.com/new','https://meet.google.com/meet/',
                    'https://meet.google.com.evil.example/abc-defg-hij','https://evil.example/meet.google.com/abc-defg-hij',
                    'https://meet.google.com/abc-defg-hij/more']:
            self.assertIsNone(GoogleMeet.room_re.fullmatch(url),url)


class OracleTests(unittest.TestCase):
    def test_lobby_only_or_still_joined_sessions_are_not_provider_passes(self):
        for checkpoints in [[], ['clear'], ['clear','clear'], ['detected','clear'], ['clear','detected']]:
            self.assertFalse(lifecycle_complete(checkpoints))
        self.assertTrue(lifecycle_complete(['clear','clear','detected','clear']))

    def test_model_benchmark_cannot_pass_on_only_rules_fallback(self):
        row=dict(completed=10,attempted=10,decision_counts={'system1':10},fallback_count=10)
        self.assertFalse(successful({'modes':{'hybrid':row}}))
        self.assertTrue(successful({'modes':{'rules':row}}))
        actual={**row,'decision_counts':{'native':9,'system1':1},'fallback_count':1}
        self.assertTrue(successful({'modes':{'hybrid':actual}}))
        self.assertFalse(successful({'modes':{'decider-strict':actual}}))

    def test_browser_capture_target_excludes_another_profiles_audio_service(self):
        listing='1 0 chrome\n2 1 helper\n3 2 --utility-sub-type=audio.mojom.AudioService\n4 0 --utility-sub-type=audio.mojom.AudioService'
        self.assertEqual(browser_audio_pid(1,listing),3)
        self.assertIsNone(browser_audio_pid(999,listing))

    def test_word_coverage_false_positive_is_rejected_by_ordered_oracle(self):
        reference='one two three four five six seven eight'
        for actual in ['eight seven six five four three two one', (reference+' ')*4]:
            self.assertEqual(coverage(reference,actual),1)
            self.assertGreater(word_error_rate(reference,actual),MAX_CHANNEL_WER)

    def test_normal_punctuation_changes_do_not_fail(self):
        self.assertEqual(word_error_rate("I'm ready, José!",'I’M READY JOSÉ.'),0)


class ProfileTests(unittest.TestCase):
    def test_copytree_string_arguments_create_independent_files(self):
        with tempfile.TemporaryDirectory() as temp:
            source=Path(temp)/'source'; target=Path(temp)/'target'
            source.write_bytes(b'model-fixture')
            clone_file(str(source),str(target))
            target.write_bytes(b'changed')
            self.assertEqual(source.read_bytes(),b'model-fixture')

    def test_invalid_names_never_target_a_real_profile(self):
        for name in ['../Taurscribe','/tmp/x','', 'normal/profile','Taurscribe']:
            with self.assertRaises(ValueError): profile_paths(name)

    def test_health_must_prove_current_process_and_all_profile_paths(self):
        data,settings=profile_paths('run-test')
        valid=dict(profile='taurscribe.harness.run-test',pid=99,data_dir=str(data),settings_dir=str(settings),diagnostics_read_only=True)
        assert_profile(valid,'run-test',99)
        for key,value in [('pid',100),('profile',None),('data_dir',str(data.parent/'Taurscribe')),('settings_dir',str(data.parent/'taurscribe')),('diagnostics_read_only',False)]:
            with self.assertRaises(RuntimeError): assert_profile({**valid,key:value},'run-test',99)

    def test_cleanup_requires_exact_ownership_marker(self):
        with tempfile.TemporaryDirectory() as temp:
            session=object.__new__(AppSession); session.data=Path(temp)/'profile'; session.name='run-test'
            session.data.mkdir(); (session.data/'history.db').write_text('preserve')
            session.cleanup_profile(); self.assertTrue(session.data.exists())
            (session.data/'.harness-owned').write_text('another-run')
            session.cleanup_profile(); self.assertTrue(session.data.exists())
            (session.data/'.harness-owned').write_text('run-test')
            session.cleanup_profile(); self.assertFalse(session.data.exists())


class ReportTests(unittest.TestCase):
    def test_provider_signin_skip_is_an_unsuccessful_prerequisite(self):
        with tempfile.TemporaryDirectory() as temp:
            evidence=Evidence(Path(temp)/'report')
            evidence.run('signed-out provider', lambda:evidence.command('signin', [sys.executable,'-c','raise SystemExit(2)']))
            self.assertEqual(evidence.rows[-1]['status'],'failed')
            self.assertEqual(evidence.rows[-1]['failure_kind'],'prerequisite')

    def test_failure_is_recorded_and_report_html_escapes_data(self):
        with tempfile.TemporaryDirectory() as temp:
            evidence=Evidence(Path(temp)/'report')
            evidence.run('<script>bad</script>',lambda: evidence.check(False,'actual failure',actual='wrong'))
            report=json.loads((evidence.dir/'report.json').read_text())
            self.assertEqual(report['failed'],2)
            self.assertTrue(all(row['failure_kind']=='application' for row in report['results']))
            self.assertNotIn('<script>bad</script>',(evidence.dir/'index.html').read_text())
            self.assertIn('actual failure',(evidence.dir/'events.jsonl').read_text())

    def test_missing_command_is_failure_not_skip_or_pass(self):
        with tempfile.TemporaryDirectory() as temp:
            evidence=Evidence(Path(temp)/'report')
            evidence.run('missing prerequisite',lambda:evidence.command('missing',['/does-not-exist']))
            self.assertEqual(evidence.rows[-1]['status'],'failed')
            self.assertEqual(evidence.rows[-1]['failure_kind'],'prerequisite')
            self.assertIn('/does-not-exist',evidence.rows[-1]['error'])

    def test_duplicate_output_directory_is_never_overwritten(self):
        with tempfile.TemporaryDirectory() as temp:
            with self.assertRaises(FileExistsError): Evidence(temp)

if __name__=='__main__': unittest.main()
