"""Synthetic PCM and mocked PulseAudio tests. No audio devices are opened."""
import array
import contextlib
import io
import math
import subprocess
import sys
import unittest
from unittest.mock import Mock, patch

import verify_mixed_streams as mixed


def block(tones, *, left_only=False):
    """100 ms of stereo s16le at independently chosen levels and phases."""
    data = array.array("h")
    for frame in range(4800):
        sample = round(sum(level * math.sin(math.tau * hz * frame / 48000 + hz / 400)
                           for hz, level in tones.items()))
        data.extend((sample, 0 if left_only else sample))
    if sys.byteorder != "little":
        data.byteswap()
    return data.tobytes()


def speakers(*assignments):
    """100 ms in the specified speaker order, with one-based host numbers."""
    data = array.array("h")
    for frame in range(4800):
        waves = [round(1100 * math.sin(math.tau * hz * frame / 48000)) for hz in mixed.TONES]
        for hosts in assignments:
            data.append(sum(waves[i - 1] for i in hosts))
    if sys.byteorder != "little":
        data.byteswap()
    return data.tobytes()


class RoutingTests(unittest.TestCase):
    def test_stereo_routes_two_sides_stacked_pairs_and_four_corners(self):
        for positions, left, right in [
                (("left", "right"), [1], [2]),
                (("front", "rear"), [1, 2], [1, 2]),
                (("fl", "fr", "rl", "rr"), [1, 3], [2, 4]),
                (("fr", "fl", "rear"), [2, 3], [1, 3])]:
            with self.subTest(positions=positions):
                duration, peaks = mixed.verify_channels(speakers(left, right) * 7, positions, 2)
                self.assertGreaterEqual(duration, 600)
                self.assertGreater(peaks[0][0 if 1 in left else 1], 700)

    def test_surround_front_and_rear_routes_leave_center_lfe_and_sides_quiet(self):
        for channels in (6, 8):
            sides = [[]] * (channels - 6)
            for positions, routes in [
                    (("left", "right"), [[1], [2], [], [], [], []]),
                    (("front", "rear"), [[1], [1], [], [], [2], [2]]),
                    (("fl", "fr", "rl", "rr"), [[1], [2], [], [], [3], [4]]),
                    (("rr", "rl", "fr", "fl"), [[4], [3], [], [], [2], [1]])]:
                with self.subTest(channels=channels, positions=positions):
                    _, peaks = mixed.verify_channels(speakers(*routes, *sides) * 8, positions, channels)
                    for host, values in enumerate(peaks, 1):
                        self.assertEqual(len(values), channels)
                        self.assertEqual([i for i, level in enumerate(values) if level > 60],
                                         [i for i, group in enumerate(routes) if host in group])

    def test_wrong_channels_and_leaks_after_a_valid_run_fail(self):
        routes = [[1], [2], [], [], [3], [4], [], []]
        positions = ("fl", "fr", "rl", "rr")
        clean = speakers(*routes) * 7
        for channel in range(1, 8):
            leaked = [list(group) for group in routes]
            leaked[channel].append(1)
            # A 50 ms tail falls outside the last complete 100 ms step.
            with self.subTest(channel=channel), self.assertRaisesRegex(ValueError, "Mars 1"):
                mixed.verify_channels(clean + speakers(*leaked)[:38400], positions, 8)
        with self.assertRaisesRegex(ValueError, "leak"):
            mixed.verify_channels(speakers([2], [1]) * 7, ("left", "right"), 2)

    def test_leakage_with_opposite_phases_cannot_cancel_out(self):
        samples = mixed.decode_pcm(speakers([1], [1, 2]))
        for i in range(1, len(samples), 2):
            samples[i] *= -1
        if sys.byteorder != "little":
            samples.byteswap()
        cycle = speakers([1], [1, 2]) + samples.tobytes()
        with self.assertRaisesRegex(ValueError, "Mars 1 leaked into FR"):
            mixed.verify_channels(cycle * 4, ("left", "right"), 2)

    def test_sustained_simultaneous_matching_is_required_in_every_requested_channel(self):
        positions = ("front", "rear")
        only_front = speakers([1], [1], [], [], [], [])
        only_rear = speakers([], [], [], [], [2], [2])
        one_side_missing = speakers([1], [1], [], [], [2], [])
        both = speakers([1], [1], [], [], [2], [2])
        for bad in (only_front * 7 + only_rear * 7, one_side_missing * 8,
                    both * 5, both * 7 + b"\0\0"):
            with self.assertRaises(ValueError):
                mixed.verify_channels(bad, positions, 6)

    def test_muted_source_is_forbidden_on_all_channels(self):
        positions = ("front", "rear")
        data = speakers([1], [1], [], [], [], []) * 8
        mixed.verify_channels(data, positions, 6, muted=2)
        for leaked in (speakers([1], [1], [], [], [2], [2]), speakers([1], [1], [2], [], [], [])):
            with self.assertRaisesRegex(ValueError, "Mars 2.*muted"):
                mixed.verify_channels(data + leaked, positions, 6, muted=2)


class AnalysisTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.all = dict(zip(mixed.TONES, (900, 1100, 1450, 1250)))
        cls.three = dict(cls.all)
        del cls.three[mixed.TONES[1]]
        cls.full = block(cls.all)
        cls.without_second = block(cls.three)

    def test_quiet_stereo_markers_are_distinct(self):
        self.assertEqual(len(set(mixed.TONES)), 4)
        for hz in mixed.TONES:
            samples = mixed.decode_pcm(mixed.tone(hz))
            self.assertEqual(samples[::2], samples[1::2])
            self.assertLessEqual(max(map(abs, samples)), 1500)
            self.assertGreater(mixed.power(samples[:9600:2], hz), 500 ** 2)

    def test_simultaneous_tones_allow_leading_silence_and_a_partial_last_window(self):
        data = bytes(4 * 11234) + self.full * 10 + bytes(4 * 710)
        duration, peaks = mixed.verify(data)
        self.assertGreaterEqual(duration, 900)
        for level, rms in zip(self.all.values(), peaks):
            self.assertAlmostEqual(rms, level / math.sqrt(2), delta=1)

    def test_sequential_markers_and_a_single_channel_are_not_a_stereo_mix(self):
        for data in (b"".join(block({hz: 1000}) * 7 for hz in mixed.TONES),
                     block(self.all, left_only=True) * 8, self.full * 2, bytes(4 * 48000)):
            with self.subTest(length=len(data)), self.assertRaises(ValueError):
                mixed.verify(data)

    def test_missing_tone_passes_only_for_the_right_muted_stream(self):
        data = self.without_second * 10
        mixed.verify(data, muted=2)
        for muted in (None, 1, 3, 4):
            with self.subTest(muted=muted), self.assertRaises(ValueError):
                mixed.verify(data, muted=muted)

    def test_rotating_missing_stream_never_has_all_four_at_once(self):
        # Every 200 ms spectrum contains four strong bins, but each 50 ms
        # section deliberately lacks one stream.
        cycle = b"".join(block({hz: 1000 for hz in mixed.TONES if hz != missing})[:9600]
                         for missing in mixed.TONES)
        with self.assertRaises(ValueError):
            mixed.verify(cycle * 6)

    def test_no_late_or_transient_leak_is_hidden_by_a_clean_interval(self):
        for data in (self.full * 9, self.without_second * 12 + self.full * 2,
                     block({**self.three, mixed.TONES[1]: 100}) * 9):
            with self.assertRaisesRegex(ValueError, "Mars 2"):
                mixed.verify(data, muted=2)

    def test_rejects_misaligned_stereo_frames(self):
        with self.assertRaises(ValueError):
            mixed.verify(self.full * 8 + b"\0\0")


SERVER = "unix:/tmp/test-marslight/audio/socket"
SINKS = "".join(f"{n}\t{name}\tmodule-null-sink.c\ts16le 2ch 48000Hz\tIDLE\n"
                for n, name in enumerate(("qa", "mars1", "mars2", "mars3", "mars4")))
SUNSHINE = ("1\tsink-sunshine-stereo\tmodule-null-sink.c\tfloat32le 2ch 48000Hz\tIDLE\n"
            "2\tsink-sunshine-surround51\tmodule-null-sink.c\tfloat32le 6ch 48000Hz\tIDLE\n"
            "3\tsink-sunshine-surround71\tmodule-null-sink.c\tfloat32le 8ch 48000Hz\tIDLE\n")


class FixtureTests(unittest.TestCase):
    @patch.dict("os.environ", PULSE_SERVER=SERVER)
    @patch("pathlib.Path.is_socket", return_value=True)
    def test_two_host_shared_server_drives_only_the_listed_sources(self, _socket):
        pairs = "\n".join(SINKS.splitlines()[:3])
        for sinks in (pairs, SINKS):
            with self.subTest(sinks=sinks), patch.object(mixed, "pactl", side_effect=["qa", sinks]), \
                    patch.object(mixed, "capture", return_value=speakers([1], [2]) * 7) as capture, \
                    contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(mixed.main(["--positions", "left,right", "--channels", "2"]), 0)
                capture.assert_called_once_with(SERVER, [SERVER, SERVER], channels=2)

    @patch.dict("os.environ", PULSE_SERVER=SERVER)
    @patch("pathlib.Path.is_socket", return_value=True)
    def test_cli_drives_only_selected_hosts_and_captures_explicit_monitor_layout(self, _socket):
        for channels in (2, 6, 8):
            routes = {SERVER: "qa", "unix:/tmp/h/host-1/audio.socket": "mars1",
                      "unix:/tmp/h/host-2/audio.socket": "mars2"}

            def replies(server, *args):
                name = routes[server]
                if args == ("get-default-sink",):
                    return name
                count = channels if name == "qa" else 2
                return f"0 {name} module-null-sink.c s16le {count}ch 48000Hz IDLE"

            output = io.StringIO()
            recorder = Mock()
            recorder.poll.return_value = None
            recorder.communicate.return_value = (speakers([1], [], *([[]] * (channels - 2))) * 7, None)
            with self.subTest(channels=channels), patch.object(mixed, "pactl", side_effect=replies), \
                    patch("subprocess.Popen", return_value=recorder) as start, \
                    patch("subprocess.run") as play, patch("time.sleep"), contextlib.redirect_stdout(output):
                self.assertEqual(mixed.main(["--hosts", "/tmp/h", "--positions", "left,right",
                                             "--muted", "2"]), 0)
                self.assertEqual(play.call_count, 2)
                for call in play.call_args_list:
                    self.assertIn("--channels=2", call.args[0])
                command = start.call_args.args[0]
                labels = ["front-left", "front-right", "front-center", "lfe",
                          "rear-left", "rear-right", "side-left", "side-right"]
                self.assertIn("--channel-map=" + ",".join(labels[:channels]), command)
                self.assertIn("--no-remix", command)
                self.assertIn(f"--channels={channels}", command)
                self.assertIn("qa.monitor", command)
                self.assertIn("FL", output.getvalue())
                self.assertIn("muted", output.getvalue())
                self.assertNotIn("Mars 3", output.getvalue())

    @patch.dict("os.environ", PULSE_SERVER=SERVER)
    @patch("pathlib.Path.is_socket", return_value=True)
    def test_position_or_layout_mismatch_stops_before_capture(self, _socket):
        for args, count in [(["--positions", "fl,unknown"], "6ch"),
                            (["--positions", "left,right", "--muted", "3"], "6ch"),
                            (["--positions", "front,rear", "--channels", "8"], "6ch"),
                            (["--positions", "front,rear"], "4ch")]:
            qa = f"0 qa module-null-sink.c s16le {count} 48000Hz IDLE"
            with self.subTest(args=args), patch.object(mixed, "pactl", side_effect=["qa", qa]), \
                    patch.object(mixed, "capture") as capture, contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(mixed.main(["--hosts", "/tmp/h", *args]), 1)
            capture.assert_not_called()

    @patch.dict("os.environ", PULSE_SERVER=SERVER, PULSE_COOKIE="/tmp/shared-cookie")
    @patch("pathlib.Path.is_socket", return_value=True)
    def test_isolated_hosts_route_all_players_to_their_own_servers(self, _socket):
        routes = {SERVER: "qa", **{f"unix:/tmp/hosts/host-{i}/audio.socket": f"mars{i}"
                                   for i in range(1, 5)}}

        def replies(server, *args):
            name = routes[server]
            if args == ("get-default-sink",):
                return name
            return f"0 {name} module-null-sink.c\n" + (SUNSHINE if name != "qa" else "")

        recorder = Mock()
        recorder.poll.return_value = None
        data = block({hz: 1200 for hz in mixed.TONES if hz != mixed.TONES[1]}) * 8
        recorder.communicate.return_value = (data, None)
        with patch.object(mixed, "pactl", side_effect=replies), \
                patch("subprocess.Popen", return_value=recorder) as start, \
                patch("subprocess.run") as play, patch("time.sleep"), \
                contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(mixed.main(["--hosts", "/tmp/hosts", "--muted", "2"]), 0)
        self.assertIn(SERVER, start.call_args.args[0])
        self.assertIn("qa.monitor", start.call_args.args[0])
        self.assertEqual(play.call_count, 4)
        for server, sink in list(routes.items())[1:]:
            call, = [c for c in play.call_args_list if sink in c.args[0]]
            self.assertIn(server, call.args[0])
            self.assertNotIn(SERVER, call.args[0])
            self.assertNotIn("env", call.kwargs, "inherit shared PULSE_COOKIE")

    @patch.dict("os.environ", PULSE_SERVER=SERVER)
    @patch("pathlib.Path.is_socket", return_value=True)
    def test_only_hosts_accept_optional_sunshine_null_sinks(self, _socket):
        mars = "0 mars1 module-null-sink.c\n"
        for extra in ("", SUNSHINE.splitlines()[0], SUNSHINE):
            with self.subTest(extra=extra), patch.object(mixed, "pactl", side_effect=["mars1", mars + extra]):
                self.assertEqual(mixed.private_server(only="mars1"), SERVER)
        for default, sinks in (("qa", "0 qa module-null-sink.c\n" + SUNSHINE),
                               ("foreign", "0 foreign module-null-sink.c"),
                               ("mars1", SUNSHINE),
                               ("mars1", mars + SUNSHINE.replace("stereo", "stereo.2")),
                               ("mars1", mars + SUNSHINE.replace("module-null-sink.c", "module-alsa-card.c")),
                               ("mars1", mars + SUNSHINE + "4 mars2 module-null-sink.c"),
                               ("mars1", mars + "1 alsa_output module-alsa-card.c"),
                               ("mars1", mars + "1 mars1 module-null-sink.c"),
                               ("mars1", mars + "1 incomplete")):
            with self.subTest(sinks=sinks), patch.object(mixed, "pactl", side_effect=[default, sinks]), \
                    self.assertRaises(ValueError):
                mixed.private_server(only=default)

    @patch.dict("os.environ", PULSE_SERVER=SERVER)
    @patch("pathlib.Path.is_socket", return_value=True)
    def test_isolated_hosts_require_expected_default_sinks(self, _socket):
        qa = "0 qa module-null-sink.c"
        mars = "0 mars1 module-null-sink.c"
        for replies in (["qa", SINKS], ["qa", qa, "mars2"],
                        ["qa", qa, "mars1", mars + "\n1 extra module-null-sink.c"],
                        ["qa", qa, "mars1", "0 mars1 module-alsa-card.c"]):
            with patch.object(mixed, "pactl", side_effect=replies), \
                    patch.object(mixed, "capture") as capture, contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(mixed.main(["--hosts", "/tmp/hosts"]), 1)
            capture.assert_not_called()

    @patch("pathlib.Path.is_socket", return_value=True)
    def test_server_guard_fails_before_invoking_any_subprocess(self, _socket):
        for server in ("", "tcp:localhost", "unix:relative", "unix:/run/user/1000/pulse/native",
                       "unix:/var/run/pulse/native", SERVER + " tcp:localhost"):
            with self.subTest(server=server), patch.dict("os.environ", PULSE_SERVER=server), \
                    patch.object(mixed, "pactl") as run, self.assertRaises(ValueError):
                mixed.private_server()
            run.assert_not_called()

    @patch.dict("os.environ", PULSE_SERVER=SERVER)
    @patch("pathlib.Path.is_socket", return_value=True)
    def test_requires_default_qa_and_five_explicit_null_sinks(self, _socket):
        for default, sinks in (("other", SINKS), ("qa", SINKS.replace("mars2", "other")),
                               ("qa", SINKS + "5 foreign module-null-sink.c"),
                               ("qa", SINKS + "5 alsa_output module-alsa-card.c"),
                               ("qa", SINKS.replace("module-null-sink.c", "module-alsa-card.c"))):
            with patch.object(mixed, "pactl", side_effect=[default, sinks]), \
                    self.assertRaises(ValueError):
                mixed.private_server()
        with patch.object(mixed, "pactl", side_effect=["qa", SINKS]):
            self.assertEqual(mixed.private_server(), SERVER)
        with patch.object(mixed, "pactl", side_effect=["qa", SINKS + SUNSHINE]):
            self.assertEqual(mixed.private_server(), SERVER)

    @patch.object(mixed, "private_server", return_value=SERVER)
    @patch.object(mixed, "capture")
    def test_muted_cli_still_drives_all_sources(self, capture, _server):
        capture.return_value = block({hz: 1200 for hz in mixed.TONES if hz != mixed.TONES[1]}) * 8
        output = io.StringIO()
        with contextlib.redirect_stdout(output):
            self.assertEqual(mixed.main(["--muted", "2"]), 0)
        capture.assert_called_once_with(SERVER)
        self.assertIn("Mars 2", output.getvalue())

    def test_capture_starts_four_players_and_reaps_the_recorder(self):
        recorder = Mock()
        recorder.poll.return_value = None
        recorder.communicate.return_value = (b"stereo", None)
        with patch("subprocess.Popen", return_value=recorder) as start, \
                patch("subprocess.run") as play, patch("time.sleep"):
            self.assertEqual(mixed.capture(SERVER), b"stereo")
        self.assertIn("qa.monitor", start.call_args.args[0])
        self.assertEqual(start.call_args.kwargs["stdout"], subprocess.PIPE)
        self.assertEqual(play.call_count, 4)
        for n, hz in enumerate(mixed.TONES, 1):
            call, = [c for c in play.call_args_list if f"mars{n}" in c.args[0]]
            self.assertIn(SERVER, call.args[0])
            self.assertEqual(call.kwargs["input"], mixed.tone(hz))
            self.assertTrue(call.kwargs["check"])
            self.assertGreater(call.kwargs["timeout"], 0)
        recorder.terminate.assert_called_once()

    def test_timeout_stops_recording_and_fails_the_verifier(self):
        recorder = Mock()
        recorder.poll.return_value = None
        recorder.communicate.return_value = (b"", None)
        with patch("subprocess.Popen", return_value=recorder), \
                patch("subprocess.run", side_effect=subprocess.TimeoutExpired("pacat", 1)), \
                self.assertRaises(subprocess.TimeoutExpired):
            mixed.capture(SERVER)
        recorder.terminate.assert_called_once()

    def test_stalled_recorder_is_killed_and_reaped(self):
        recorder = Mock()
        recorder.poll.return_value = None
        recorder.communicate.side_effect = subprocess.TimeoutExpired("parec", 1)
        with patch("subprocess.Popen", return_value=recorder), patch("subprocess.run"), \
                patch("time.sleep"), self.assertRaises(subprocess.TimeoutExpired):
            mixed.capture(SERVER)
        recorder.kill.assert_called_once()
        recorder.wait.assert_called_once_with(timeout=2)


if __name__ == "__main__":
    unittest.main()
