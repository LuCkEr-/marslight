"""Verify simultaneous Marslight streams on a private PulseAudio server.

Run with PULSE_SERVER=unix:/path/to/private/socket. Use --muted 2 after
muting the second player. Use --hosts DIR for separate host audio servers.
By default, expect all four markers on both stereo channels. With
--positions, send one marker per listed host, including a muted host,
and verify speaker isolation on the stereo, 5.1 or 7.1 client sink.
Use left,right for side by side, front,rear for stacked, and fl,fr,rl,rr
for four corners. Rear speakers fold onto the same side in stereo.
Only qa.monitor is read and the recording stays in memory.
"""
import argparse
import array
from concurrent.futures import ThreadPoolExecutor, as_completed
import math
import os
from pathlib import Path, PurePosixPath
import signal
import subprocess
import sys
import time

from verify_stream_tone import RATE, decode_pcm, mean_square, power

# Whole cycles in a 5 ms audio packet keep the bins distinct even if a
# packet goes missing. The worst-case sum still has over 15 dB of headroom.
TONES = (600, 1400, 2200, 3800)
STEP = RATE // 10
WINDOW = 2 * STEP
SLICE = RATE // 50
MIN_DURATION_MS = 600
MIN_RMS = 60
MAX_MUTED_RMS = 30
TIMEOUT = 9
FIXTURE_SINKS = frozenset({"qa", "mars1", "mars2", "mars3", "mars4"})
SUNSHINE_SINKS = frozenset({"sink-sunshine-stereo", "sink-sunshine-surround51",
                           "sink-sunshine-surround71"})
SPEAKERS = ("front-left", "front-right", "front-center", "lfe",
            "rear-left", "rear-right", "side-left", "side-right")
LABELS = ("FL", "FR", "FC", "LFE", "RL", "RR", "SL", "SR")
LAYOUTS = (2, 6, 8)
ROUTES = {"left": (0,), "right": (1,), "fl": (0,), "fr": (1,), "rl": (4,), "rr": (5,),
          "front": (0, 1), "rear": (4, 5)}


def tone(hz):
    """Three seconds of a quiet stereo sine wave in 48 kHz s16le."""
    cycle = array.array("h")
    for frame in range(RATE // 200):
        sample = round(1400 * math.sin(math.tau * hz * frame / RATE))
        cycle.extend((sample, sample))
    if sys.byteorder != "little":
        cycle.byteswap()
    return cycle.tobytes() * 600


def pactl(server, *args):
    return subprocess.run(["pactl", "--server", server, *args], check=True,
                          capture_output=True, timeout=3, text=True).stdout.strip()


def private_server(server=None, *, only=None):
    return inspect_server(server, only=only)[0]


def inspect_server(server=None, *, only=None, count=len(TONES)):
    """Fail closed before sending audio or reading a monitor."""
    if server is None:
        server = os.environ.get("PULSE_SERVER", "")
    if not server.startswith("unix:/") or any(c.isspace() or c in ",;" for c in server):
        raise ValueError("Set PULSE_SERVER to a single absolute private unix: socket")
    path = Path(server.removeprefix("unix:"))
    if path.resolve().name == "native" or not path.is_socket():
        raise ValueError("Expected a non-default PulseAudio Unix socket")
    if only is not None and only not in FIXTURE_SINKS:
        raise ValueError(f"Unknown fixture sink {only}")
    default = only or "qa"
    if pactl(server, "get-default-sink") != default:
        raise ValueError(f"The default sink on {server} must be {default}")
    required = {only} if only else {"qa", *(f"mars{i}" for i in range(1, count + 1))}
    # Sunshine creates optional virtual devices when streaming. Permit only
    # its exact null sink names on host mixers, never on a dedicated client.
    allowed = {only} if only else FIXTURE_SINKS
    if only != "qa":
        allowed = allowed | SUNSHINE_SINKS
    sinks = set()
    channels = None
    for line in pactl(server, "list", "short", "sinks").splitlines():
        fields = line.split()
        if len(fields) < 3 or fields[2] != "module-null-sink.c":
            raise ValueError(f"Expected only null sinks on {server}")
        name = fields[1]
        if name not in allowed or name in sinks:
            raise ValueError(f"Unexpected sink {name} on {server}")
        if name == "qa" and len(fields) >= 5 and fields[4].endswith("ch"):
            channels = int(fields[4][:-2])
        sinks.add(name)
    if missing := required - sinks:
        raise ValueError(f"Missing fixture sinks on {server}: {', '.join(sorted(missing))}")
    return server, channels


def capture(server, hosts=None, *, channels=2):
    """Drive each sink independently, draining the monitor while players run."""
    flags = ["--raw", "--rate=48000", "--format=s16le", "--latency-msec=20"]
    if hosts is None:
        hosts = [server] * len(TONES)
    if channels not in LAYOUTS or not 2 <= len(hosts) <= len(TONES):
        raise ValueError("Expected 2–4 hosts and a stereo, 5.1 or 7.1 monitor")
    monitor = [f"--channels={channels}", "--channel-map=" + ",".join(SPEAKERS[:channels]),
               "--no-remix"]
    with ThreadPoolExecutor(max_workers=len(hosts) + 1) as pool:
        recorder = subprocess.Popen(["parec", "--server", server, "--device", "qa.monitor",
                                     *flags, *monitor],
                                    stdin=subprocess.DEVNULL, stdout=subprocess.PIPE)
        recording = pool.submit(recorder.communicate, timeout=TIMEOUT + 2)
        try:
            players = [
                pool.submit(subprocess.run,
                            ["pacat", "--playback", "--server", hosts[i - 1],
                             "--device", f"mars{i}", *flags, "--channels=2"],
                            input=tone(hz), timeout=TIMEOUT, check=True)
                for i, hz in enumerate(TONES[:len(hosts)], 1)
            ]
            for player in as_completed(players):
                player.result()
            # Include the last packets still travelling through the decoders.
            time.sleep(.4)
            if recorder.poll() is not None:
                raise ValueError("qa.monitor recording ended unexpectedly")
        finally:
            if recorder.poll() is None:
                recorder.terminate()
            try:
                data, _ = recording.result(timeout=2)
            except (TimeoutError, subprocess.TimeoutExpired):
                recorder.kill()
                recorder.wait(timeout=2)
                raise
    return data


def check_positions(positions, muted):
    if not 2 <= len(positions) <= len(TONES) or any(p not in ROUTES for p in positions):
        raise ValueError(f"Expected 2–4 comma-separated positions from {', '.join(ROUTES)}")
    if muted is not None and not 1 <= muted <= len(positions):
        raise ValueError("The muted player must be included in the positions")


def peak_rms(powers):
    # Average the individual 20 ms bin energies over 200 ms. Short transients
    # at packet boundaries can spread into nearby bins. Averaging power also
    # prevents two opposite-phase leaks from cancelling each other out.
    width = min(len(powers), WINDOW // SLICE)
    if not width:
        return 0.
    return math.sqrt(max(sum(powers[i:i + width]) for i in range(len(powers) - width + 1)) / width)


def report(positions, muted, peaks):
    labels = "".join(f"{c:>8}" for c in LABELS[:len(peaks[0])])
    rows = ["Peak RMS by speaker", f"{'Host    Marker   Route  State':33}{labels}"]
    for i, (position, levels) in enumerate(zip(positions, peaks), 1):
        state = "muted" if muted == i else "playing"
        rows.append(f"Mars {i}  {TONES[i - 1]:4} Hz  {position:5}  {state:9}" +
                    "".join(f"{rms:8.1f}" for rms in levels))
    return "\n".join(rows)


def verify_channels(data, positions, channels, muted=None):
    """Check all assigned speakers simultaneously and every other speaker for leakage."""
    check_positions(positions, muted)
    if channels not in LAYOUTS or len(data) % (2 * channels):
        raise ValueError("Expected complete stereo, 5.1 or 7.1 s16le frames")
    pcm = decode_pcm(data)
    frames = len(pcm) // channels
    expected = [[] for _ in range(channels)]
    for host, position in enumerate(positions):
        if host + 1 != muted:
            for speaker in ROUTES[position]:
                # Rear speakers fold onto their corresponding side in stereo.
                if channels == 2 and speaker >= 4:
                    speaker -= 4
                expected[speaker].append(host)

    # Measure each slice once. A rotating set of incomplete mixes must never
    # look simultaneous just because all tones occurred within one window.
    matches = [True] * (frames // SLICE)
    starts = list(range(0, frames - SLICE + 1, SLICE))
    if starts and frames % SLICE:
        # Cover the trailing fragment for leakage without extending the match.
        starts.append(frames - SLICE)
    peaks = [[] for _ in positions]
    for channel, required in enumerate(expected):
        samples = pcm[channel::channels]
        powers = [[] for _ in positions]
        for index, start in enumerate(starts):
            chunk = samples[start:start + SLICE]
            for bins, hz in zip(powers, TONES):
                bins.append(max(0., power(chunk, hz)))
            if required and index < len(matches) and matches[index]:
                energy = mean_square(chunk)
                bins = [powers[host][-1] for host in required]
                matches[index] = (min(bins) >= max(MIN_RMS ** 2, .04 * energy)
                                  and sum(bins) >= .55 * energy)
        for levels, bins in zip(peaks, powers):
            levels.append(peak_rms(bins))

    # Require the whole set in at least eight of ten slices in each
    # consecutive 200 ms window, allowing two brief packet losses.
    run = longest = 0
    size, step = WINDOW // SLICE, STEP // SLICE
    for start in range(0, len(matches) - size + 1, step):
        run = run + 1 if sum(matches[start:start + size]) >= 8 else 0
        longest = max(longest, run)
    duration = (WINDOW + (longest - 1) * STEP) * 1000 // RATE if longest else 0
    for host, levels in enumerate(peaks):
        for speaker, level in enumerate(levels):
            if host not in expected[speaker] and level > MAX_MUTED_RMS:
                state = " while muted" if host + 1 == muted else ""
                raise ValueError(f"Mars {host + 1} leaked{state} into {LABELS[speaker]} "
                                 f"(peak RMS {level:.1f})\n{report(positions, muted, peaks)}")
    if duration < MIN_DURATION_MS:
        raise ValueError(f"Only {duration} ms of simultaneous tones on the required speakers.\n"
                         f"{report(positions, muted, peaks)}")
    return duration, peaks


def verify(data, muted=None):
    """Retain the four-host stereo API and report one peak per marker."""
    duration, peaks = verify_channels(data, ("front",) * len(TONES), 2, muted)
    return duration, tuple(map(max, peaks))


def host_servers(directory, count):
    directory = directory if directory.is_absolute() else Path(directory).resolve()
    return [private_server(f"unix:{directory}/host-{i}/audio.socket", only=f"mars{i}")
            for i in range(1, count + 1)]


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--hosts", type=PurePosixPath, metavar="DIR",
                        help="use private Unix sockets DIR/host-N/audio.socket")
    parser.add_argument("--muted", type=int, choices=range(1, 5),
                        help="expect silence from just this player")
    parser.add_argument("--positions", metavar="LIST",
                        help="2–4 destinations in host order from " + ", ".join(ROUTES))
    parser.add_argument("--channels", type=int, choices=LAYOUTS,
                        help="require this qa channel count, otherwise detect it with --positions")
    args = parser.parse_args(argv)
    try:
        if args.positions is not None or args.channels is not None:
            positions = (tuple(p.strip().lower() for p in args.positions.split(","))
                         if args.positions is not None else ("front",) * len(TONES))
            check_positions(positions, args.muted)
            count = len(positions)
            client, channels = inspect_server(only="qa" if args.hosts else None, count=count)
            if channels not in LAYOUTS or (args.channels and args.channels != channels):
                raise ValueError(f"Expected {args.channels or '2, 6 or 8'} channels on qa, got {channels}")
            hosts = host_servers(args.hosts, count) if args.hosts else [client] * count
            data = capture(client, hosts, channels=channels)
            duration, peaks = verify_channels(data, positions, channels, args.muted)
            print(f"Simultaneous playback for {duration} ms on a {channels}-channel monitor")
            print(report(positions, args.muted, peaks))
            return 0

        if args.hosts is None:
            data = capture(private_server())
        else:
            client = private_server(only="qa")
            data = capture(client, host_servers(args.hosts, len(TONES)))
        duration, levels = verify(data, args.muted)
    except (ValueError, OSError, subprocess.SubprocessError) as error:
        print(error, file=sys.stderr)
        return 1
    print(f"Simultaneous stereo playback for {duration} ms")
    for i, (hz, rms) in enumerate(zip(TONES, levels), 1):
        state = "muted" if i == args.muted else "playing"
        print(f"Mars {i}  {hz} Hz  {state}  peak RMS {rms:.1f}")
    return 0


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, signal.default_int_handler)
    sys.exit(main())
