"""Synthetic marker tests. Neither PulseAudio nor Windows audio is opened."""
import contextlib
import io
import subprocess
import threading
import unittest
from unittest.mock import patch

import verify_mixed_streams as mixed
import windows_spatial_tones as tones


ROOT = "/tmp/marslight-test"
HOSTS = ["--hosts", ROOT]


def fixture(server, *args):
    host = {f"unix:{ROOT}/host-{i}/audio.socket": i for i in range(1, 5)}[server]
    if args == ("get-default-sink",):
        return f"mars{host}"
    if args != ("list", "short", "sinks"):
        raise AssertionError(args)
    return (f"1 mars{host} module-null-sink.c s16le 2ch 48000Hz IDLE\n"
            "2 sink-sunshine-stereo module-null-sink.c s16le 2ch 48000Hz IDLE")


class FixtureToneTests(unittest.TestCase):
    def test_quiet_stereo_markers_match_host_numbers_in_any_order(self):
        for i, hz in enumerate((600, 1400, 2200, 3800), 1):
            with self.subTest(host=i):
                samples = mixed.decode_pcm(tones.marker(i, 1))
                self.assertEqual(len(samples), 2 * mixed.RATE)
                self.assertEqual(samples[::2], samples[1::2])
                self.assertLessEqual(max(map(abs, samples)), .008 * 32768)
                for start in range(0, len(samples), 9600):
                    block = samples[start:start + 9600:2]
                    self.assertGreater(mixed.power(block, hz), 175 ** 2)
                    for other in mixed.TONES:
                        if other != hz:
                            self.assertLess(mixed.power(block, other), 1)

    @patch.dict("os.environ", PULSE_SERVER="unix:/run/user/1000/pulse/native",
                PULSE_COOKIE="/tmp/marslight-test/cookie")
    @patch("pathlib.Path.is_socket", return_value=True)
    @patch.object(mixed, "pactl", side_effect=fixture)
    def test_all_selected_hosts_play_in_parallel_on_private_sinks(self, pactl, _socket):
        for order, duration in [((4, 2), 8), ((2, 1, 3), 1), ((1, 3, 4, 2), 3)]:
            with self.subTest(order=order):
                pactl.reset_mock()
                # All pacat calls must overlap. A serial sender breaks the barrier.
                started = threading.Barrier(len(order), timeout=3)

                def player(*args, **kwargs):
                    self.assertEqual(pactl.call_count, 2 * len(order))
                    started.wait()

                output = io.StringIO()
                args = [*HOSTS, "--order", ",".join(map(str, order)), "--seconds", str(duration)]
                with patch("subprocess.run", side_effect=player) as play, \
                        contextlib.redirect_stdout(output):
                    self.assertEqual(tones.main(args), 0)
                self.assertEqual(play.call_count, len(order))
                cursor = 0
                for i in order:
                    text = f"Mars {i} {mixed.TONES[i - 1]} Hz"
                    cursor = output.getvalue().index(text, cursor) + len(text)
                    call, = [c for c in play.call_args_list if f"mars{i}" in c.args[0]]
                    command = call.args[0]
                    self.assertEqual(command[0], "pacat")
                    self.assertIn("--playback", command)
                    self.assertEqual(command[command.index("--device") + 1], f"mars{i}")
                    self.assertEqual(command[command.index("--server") + 1],
                                     f"unix:{ROOT}/host-{i}/audio.socket")
                    for flag in ("--raw", "--rate=48000", "--format=s16le", "--channels=2"):
                        self.assertIn(flag, command)
                    self.assertNotIn("env", call.kwargs, "inherit private PULSE_COOKIE")
                    self.assertEqual(call.kwargs["input"], tones.marker(i, 1) * duration)
                    self.assertTrue(call.kwargs["check"])
                    self.assertGreater(call.kwargs["timeout"], duration)

    @patch("pathlib.Path.is_socket", return_value=True)
    @patch("subprocess.run")
    def test_unsafe_final_host_prevents_playback_on_every_host(self, play, _socket):
        for default, sinks in [
                ("speakers", "0 speakers module-alsa-card.c"),
                ("mars4", "0 mars4 module-alsa-card.c"),
                ("mars4", "0 mars4 module-null-sink.c\n1 extra module-null-sink.c"),
                ("mars4", "0 sink-sunshine-stereo module-null-sink.c")]:
            with self.subTest(sinks=sinks), patch.object(
                    mixed, "pactl", side_effect=["mars2", "0 mars2 module-null-sink.c", default, sinks]
            ), contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(tones.main([*HOSTS, "--order", "2,4"]), 1)
                play.assert_not_called()

    @patch("pathlib.Path.is_socket", return_value=False)
    @patch("subprocess.run")
    def test_missing_socket_never_falls_back_to_defaults(self, run, _socket):
        with contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(tones.main(HOSTS), 1)
        run.assert_not_called()

    @patch("subprocess.run")
    def test_invalid_cli_rejected_before_any_subprocess(self, run):
        for args in ([], ["--hosts", "relative"], ["--hosts", "tcp:example"],
                     [*HOSTS, "--order", "4"], [*HOSTS, "--order", "1,2,2"],
                     [*HOSTS, "--order", "1,0"], [*HOSTS, "--order", "5,2"],
                     [*HOSTS, "--order", "2,,3"], [*HOSTS, "--order", "qa,4"],
                     [*HOSTS, "--seconds", "0"], [*HOSTS, "--seconds", "9"]):
            with self.subTest(args=args), contextlib.redirect_stderr(io.StringIO()), \
                    self.assertRaises(SystemExit) as failure:
                tones.main(args)
            self.assertEqual(failure.exception.code, 2)
        run.assert_not_called()

    @patch("pathlib.Path.is_socket", return_value=True)
    @patch.object(mixed, "pactl", side_effect=fixture)
    def test_default_drives_four_hosts_and_reports_playback_failure(self, _pactl, _socket):
        with patch("subprocess.run", side_effect=subprocess.TimeoutExpired("pacat", 5)) as play, \
                contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(tones.main(HOSTS), 1)
        self.assertEqual(play.call_count, 4)
        for call in play.call_args_list:
            self.assertEqual(len(call.kwargs["input"]), mixed.RATE * 4 * 3)


if __name__ == "__main__":
    unittest.main()
