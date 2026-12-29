"""Play quiet markers in WSL for the Windows spatial audio test.

Run with the private fixture's PULSE_COOKIE and --hosts DIR --order 1,3,4,2.
Each selected host plays its own tone simultaneously. No recording is made.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import math
from pathlib import PurePosixPath
import struct
import subprocess
import sys

from verify_mixed_streams import RATE, TONES, private_server


def marker(host, seconds):
    """48 kHz stereo s16le at just under 0.008 peak per channel."""
    hz = TONES[host - 1]
    peak = int(32768 * .008)
    # All fixture frequencies complete an integer number of cycles in 5 ms.
    block = bytearray()
    for frame in range(RATE // 200):
        sample = round(peak * math.sin(math.tau * hz * frame / RATE))
        block.extend(struct.pack("<hh", sample, sample))
    return bytes(block) * (seconds * 200)


def host_order(value):
    hosts = tuple(int(item) for item in value.split(","))
    if (not 2 <= len(hosts) <= len(TONES) or len(set(hosts)) != len(hosts)
            or any(i not in range(1, len(TONES) + 1) for i in hosts)):
        raise argparse.ArgumentTypeError("Expected 2–4 distinct host IDs from 1 to 4")
    return hosts


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--hosts", type=PurePosixPath, required=True, metavar="DIR",
                        help="absolute WSL directory containing host-N/audio.socket")
    parser.add_argument("--order", type=host_order, default="1,2,3,4",
                        help="comma-separated host IDs in screen order (default 1,2,3,4)")
    parser.add_argument("--seconds", type=int, choices=range(1, 9), default=3)
    args = parser.parse_args(argv)
    if not args.hosts.is_absolute():
        parser.error("--hosts must be an absolute WSL directory")

    try:
        # Validate all target servers before starting even one pacat process.
        # Never use the ambient PULSE_SERVER, which may be the desktop mixer.
        targets = []
        for i in args.order:
            socket = args.hosts / f"host-{i}" / "audio.socket"
            server = private_server(f"unix:{socket}", only=f"mars{i}")
            targets.append((i, server, marker(i, args.seconds)))
        labels = [f"Mars {i} {TONES[i - 1]} Hz" for i in args.order]
        print(f"Playing for {args.seconds} s  " + "  |  ".join(labels), flush=True)
        with ThreadPoolExecutor(max_workers=len(targets)) as pool:
            players = [
                pool.submit(subprocess.run,
                            ["pacat", "--playback", "--server", server, "--device", f"mars{i}",
                             "--raw", f"--rate={RATE}", "--format=s16le", "--channels=2",
                             "--latency-msec=20"],
                            input=data, timeout=args.seconds + 5, check=True)
                for i, server, data in targets
            ]
            for player in players:
                player.result()
    except (ValueError, OSError, subprocess.SubprocessError) as error:
        print(error, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
