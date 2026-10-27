import math
import unittest
from audio_quality import measure


class AudioQualityTests(unittest.TestCase):
    def test_detects_silent_channel_and_clipping(self):
        result=measure([.9999,0,-1,0]*100,2,1000)
        self.assertEqual(result['channel_metrics'][0]['clipped_fraction'],1)
        self.assertEqual(result['channel_metrics'][1]['rms'],0)

    def test_dropouts_are_only_scored_inside_known_speech(self):
        speech=[.1*math.sin(i) for i in range(1000)]
        result=measure([0]*1000+speech,1,1000,[(0,1,2)])
        self.assertEqual(result['channel_metrics'][0]['speech_windows'][0]['silent_frame_fraction'],0)
        damaged=speech[:400]+[0]*200+speech[600:]
        result=measure(damaged,1,1000,[(0,0,1)])
        self.assertAlmostEqual(result['channel_metrics'][0]['speech_windows'][0]['silent_frame_fraction'],.2)

    def test_invalid_audio_is_not_reported_as_healthy(self):
        for samples in [[],[float('nan')],[float('inf')]]:
            with self.assertRaises(ValueError): measure(samples,1,16000)

    def test_duplicated_channels_cannot_pass_isolation(self):
        repeated=[v for i in range(100) for v in (math.sin(i),math.sin(i))]
        self.assertAlmostEqual(measure(repeated,2,1000)['channel_correlation'],1)
