"""Pure startup-marker tests. No window, output device or Windows APIs."""
import array
import contextlib
import io
import sys
import unittest
import wave

from verify_stream_tone import check
from windows_stream_target import StartupMarker, parse_args, signal, startup_signal


def samples(payload):
    with wave.open(io.BytesIO(payload), "rb") as wav:
        assert (wav.getframerate(), wav.getnchannels(), wav.getsampwidth()) == (48000, 1, 2)
        pcm = array.array("h", wav.readframes(wav.getnframes()))
    if sys.byteorder != "little":
        pcm.byteswap()
    return pcm


class TestStartupMarker(unittest.TestCase):
    def test_auto_play_is_explicit_and_target_size_is_configurable(self):
        self.assertIsNone(parse_args([]).startup_marker)
        self.assertEqual(parse_args(["--startup-marker"]).startup_marker, (1920, 1080))
        custom = parse_args(["--startup-marker", "1280x720"])
        self.assertEqual(custom.startup_marker, (1280, 720))

    def test_bad_marker_size_is_rejected_before_window_creation(self):
        for value in ("0x720", "1920x0", "800", "100x100x100", "invalid"):
            with self.subTest(value=value), self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()):
                parse_args(["--startup-marker", value])

    def test_duplicate_configures_and_display_restores_play_once(self):
        marker = StartupMarker((3440, 1440), (1920, 1080))
        sizes = [(3440, 1440), (1280, 720), (1920, 1080), (1920, 1080),
                 (3440, 1440), (1920, 1080)]
        self.assertEqual([marker.observe(size) for size in sizes],
                         [False, False, True, False, False, False])

    def test_initial_target_or_failed_queries_do_not_simulate_a_resize(self):
        marker = StartupMarker((1920, 1080), (1920, 1080))
        for size in [(1920, 1080), None, (0, 0), (1920, 1080), (3440, 1440)]:
            self.assertFalse(marker.observe(size))
        self.assertTrue(marker.observe((1920, 1080)))
        unknown = StartupMarker(None, (1920, 1080))
        self.assertFalse(unknown.observe((1920, 1080)))

    def test_auto_signal_starts_immediately_and_stops_after_four_complete_patterns(self):
        manual = samples(signal())
        marker = samples(startup_signal())
        self.assertEqual(len(manual), 2 * 48000)
        self.assertEqual(len(marker), 9 * 48000 + 24000)
        self.assertLessEqual(max(map(abs, marker)), 1450)
        self.assertGreater(max(map(abs, marker[:480])), 500)
        for start in range(0, len(marker), 120000):
            self.assertEqual(marker[start:start + 96000], manual)
            self.assertFalse(any(marker[start + 96000:start + 120000]))
        stereo = array.array("h", [0]) * (len(manual) * 2)
        stereo[::2] = stereo[1::2] = manual
        if sys.byteorder != "little":
            stereo.byteswap()
        self.assertEqual([hz for hz, _, _ in check(stereo.tobytes())], [997, 1481, 997, 1481])
