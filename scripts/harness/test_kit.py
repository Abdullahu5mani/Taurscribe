"""Regression oracles and ownership checks; no app, desktop or real audio needed."""
import ast
import json
from pathlib import Path
import sys
import tempfile
import unittest

from asr_quality import word_error_rate
from kit_support import Evidence, profile_paths, assert_profile, AppSession, clone_file
from meeting_decider import MeetingDecider
from platforms import GoogleMeet, MicrosoftTeams, Zoom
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


class CallCopyTests(unittest.TestCase):
    """One URL or window title, asked of every importable call classifier.

    test_decider_meeting_detection.py, test_meeting_prejoin.py, and
    native_session.py call these functions. real_platforms.py and run.py spawn
    that detection script instead of classifying the string themselves.
    sim_live_meeting.py keeps its own expression inside main(); importing the
    module reads TAURSCRIBE_CONTROL_TOKEN and can re-exec, so only that
    assignment is evaluated. local_lab.py and test_e2e_meeting.py do not
    classify an arbitrary URL or title.
    """

    def sim_platform(self, meeting_url):
        path = Path(__file__).with_name('sim_live_meeting.py')
        tree = ast.parse(path.read_text())
        for node in ast.walk(tree):
            if isinstance(node, ast.Assign) and any(getattr(target, 'id', None) == 'platform_slug' for target in node.targets):
                return eval(compile(ast.Expression(node.value), str(path), 'eval'), {'meeting_url': meeting_url})
        self.fail('platform_slug assignment missing')

    def test_the_same_window_title_in_each_platform_copy(self):
        meet, teams, zoom = GoogleMeet(), MicrosoftTeams(), Zoom()
        # title, Meet window, Teams window, Zoom window
        cases = [
            ('Meet \u2013 abc-defg-hij', True, False, False),
            ('Meet - abc-defg-hij', True, False, False),
            ('Google Meet', True, False, False),
            ('Meet abc-defg-hij', False, False, False),
            ('Microsoft Teams', False, False, False),
            ('Microsoft Teams - Microphone recording', False, True, False),
            ('Zoom Meeting', False, False, False),
            ('Zoom Meeting - Camera recording', False, False, True),
            ('Active call detected: Google Meet', False, False, False),
            ('Taurscribe Local Lab', False, False, False),
        ]
        for title, want_meet, want_teams, want_zoom in cases:
            self.assertEqual(meet.is_meeting_window(title), want_meet, title)
            self.assertEqual(teams.is_meeting_window(title), want_teams, title)
            self.assertEqual(zoom.is_meeting_window(title), want_zoom, title)

    def test_the_same_url_in_each_copy(self):
        # sim_live_meeting.py treats the substring "meet" as Google Meet before
        # Teams, and every remaining URL as Webex. The platform regexes do not.
        # That disagreement is current behavior, not a bug for this test to fix.
        # url, Meet room, Teams link, Zoom invite, Zoom /wc/ id, sim slug
        cases = [
            ('https://meet.google.com/abc-defg-hij', 'abc-defg-hij', False, False, False, 'meet'),
            # Posted as a live Meet call by test_e2e_meeting.py. room_re rejects it.
            ('https://meet.google.com/decider-live-sync', None, False, False, False, 'meet'),
            ('https://meet.google.com/new', None, False, False, False, 'meet'),
            # A Teams join link. sim_live_meeting answers "meet" because the path contains "meet".
            ('https://teams.live.com/meet/9343424118326?p=abc', None, True, False, False, 'meet'),
            ('https://teams.live.com/v2/', None, False, False, False, 'teams'),
            ('https://zoom.us/j/12345678901?pwd=abc.def', None, False, True, False, 'webex'),
            ('https://app.zoom.us/wc/12345678901/join', None, False, False, True, 'webex'),
            ('https://example.com/calendar', None, False, False, False, 'webex'),
        ]
        for url, room, link, invite, web_client, slug in cases:
            found = GoogleMeet.room_re.fullmatch(url)
            self.assertEqual(None if found is None else found.group(1), room, url)
            self.assertEqual(MicrosoftTeams.link_re.search(url) is not None, link, url)
            self.assertEqual(Zoom.invite_re.search(url) is not None, invite, url)
            self.assertEqual(Zoom.id_re.search(url) is not None, web_client, url)
            self.assertEqual(self.sim_platform(url), slug, url)

    def test_pill_and_window_title_copies_disagree(self):
        # Current behavior, not a bug for this test to fix: a Meet window title
        # is a call to GoogleMeet.is_meeting_window and not a call to the pill.
        # The pill text is a call to MeetingDecider and not a meeting window.
        decider = MeetingDecider(backend='rules')
        title = 'Meet \u2013 abc-defg-hij'
        self.assertTrue(GoogleMeet().is_meeting_window(title))
        elements = [{'index': i, 'role': 'AXStaticText', 'text': 'nav'} for i in range(6)]
        elements.append({'index': 9, 'role': 'AXButton', 'text': title})
        verdict = decider.assess_meeting_detection({'elements': elements}, 'Google Meet')
        self.assertIs(verdict['detected'], False)
        self.assertIsNone(verdict['platform'])

        pill = 'Active call detected: Google Meet'
        self.assertFalse(any(adapter.is_meeting_window(pill) for adapter in (GoogleMeet(), MicrosoftTeams(), Zoom())))
        elements[-1] = {'index': 9, 'role': 'AXButton', 'text': pill}
        # expected_platform is ignored by the current pill reader.
        verdict = decider.assess_meeting_detection({'elements': elements}, 'zoom')
        self.assertIs(verdict['detected'], True)
        self.assertEqual(verdict['platform'], 'Google Meet')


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
