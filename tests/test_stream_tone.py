"""Verify the audio received from windows_stream_target.py. Run with unittest."""
import array
import contextlib
import io
import math
import sys
import unittest

from verify_stream_tone import check, main


def recording(tones):
    samples = array.array("h", [0] * 12346)
    for hz in tones:
        for i in range(24000):
            sample = int(450 * math.sin(math.tau * hz * i / 48000))
            samples.extend([sample, sample])
    return samples.tobytes()


class TestStreamTone(unittest.TestCase):
    def test_leading_silence_and_offset(self):
        self.assertEqual(len(check(recording([997, 1481, 997, 1481]))), 4)

    def test_silence_wrong_order_and_missing_tones_fail(self):
        for tones in ([0] * 4, [997] * 4, [1481, 997, 1481, 997], [997, 1481, 997]):
            with self.subTest(tones=tones), self.assertRaises(ValueError):
                check(recording(tones))

    def test_wrong_pitch_fails(self):
        with self.assertRaises(ValueError):
            check(recording([1040, 1481, 997, 1481]))


def segments(*parts, right_only=False):
    """Stereo s16le built from (frequency, milliseconds) pairs."""
    data = array.array("h")
    for hz, ms in parts:
        for i in range(48 * ms):
            sample = int(450 * math.sin(math.tau * hz * i / 48000))
            data.extend([0 if right_only else sample, sample])
    if sys.byteorder != "little":
        data.byteswap()
    return data.tobytes()


def invoke(data, *args):
    output, diagnostic = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(output), contextlib.redirect_stderr(diagnostic):
        status = main(args, io.BytesIO(data))
    return status, output.getvalue(), diagnostic.getvalue()


class TestStreamDiagnostic(unittest.TestCase):
    def test_partial_cold_burst_is_visible_when_a_later_pattern_passes(self):
        pattern = [(997, 500), (1481, 500)] * 2
        data = segments((0, 30), (997, 40), (1481, 180), (0, 500),
                        *pattern, (0, 500), (997, 15))
        normal = invoke(data)
        status, output, report = invoke(data, "--diagnose")
        self.assertEqual(normal, (0, output, ""))
        self.assertEqual(status, 0)
        self.assertEqual(output.splitlines()[0], "997 Hz at 750 ms for 500 ms")
        self.assertIn("First non-silent block at 30 ms", report)
        self.assertIn("997 Hz at 30 ms for 40 ms", report)
        self.assertIn("1481 Hz at 70 ms for 180 ms", report)
        self.assertIn("997 Hz at 3250 ms for 15 ms", report)
        self.assertEqual(report.count("Raw run"), 7)

    def test_short_dropouts_are_reported_before_verifier_interpolation(self):
        data = segments((997, 200), (0, 50), (997, 250), (1481, 500),
                        (997, 500), (1481, 500))
        status, output, report = invoke(data, "--diagnose")
        self.assertEqual(status, 0)
        self.assertIn("997 Hz at 0 ms for 500 ms", output)
        self.assertIn("997 Hz at 0 ms for 200 ms", report)
        self.assertIn("997 Hz at 250 ms for 250 ms", report)

    def test_non_target_audio_is_distinguished_from_silence_on_failure(self):
        for data, message in [(segments((0, 100)), "No non-silent block"),
                              (segments((0, 20), (700, 100)), "First non-silent block at 20 ms")]:
            with self.subTest(message=message):
                status, output, report = invoke(data, "--diagnose")
                self.assertEqual((status, output), (1, ""))
                self.assertEqual(invoke(data)[0], 1)
                self.assertIn(message, report)
                self.assertIn("Expected four alternating", report)
                self.assertNotIn("Raw run", report)

    def test_right_only_signal_is_reported_but_not_accepted_as_left_channel_audio(self):
        data = segments((0, 100), (1481, 10), right_only=True)
        status, output, report = invoke(data, "--diagnose")
        self.assertEqual((status, output), (1, ""))
        self.assertIn("First non-silent block at 100 ms", report)
        self.assertIn("Raw run R 1481 Hz at 100 ms for 10 ms", report)
