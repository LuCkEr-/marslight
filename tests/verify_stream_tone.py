"""Verify Windows test card playback from 48 kHz stereo s16le PCM on stdin.

Feed only the monitor of the isolated Marslight playback sink. No recording
is written. Require both the frequencies and the timing of the four bursts.
Use --diagnose to show raw activity on stderr, including partial bursts
before a later complete match. All timestamps start at the first input frame.
"""
import argparse
import array
import itertools
import math
import sys

RATE = 48000
BLOCK = RATE // 20
DIAGNOSTIC_BLOCK = RATE // 100
TONES = (997, 1481)


def power(samples, frequency):
    """Goertzel bin, normalized to mean square amplitude."""
    coeff = 2 * math.cos(math.tau * frequency / RATE)
    a = b = 0.0
    for sample in samples:
        a, b = sample + coeff * a - b, a
    return 2 * (a*a + b*b - coeff*a*b) / (len(samples) ** 2)


def mean_square(samples):
    return sum(x*x for x in samples) / len(samples)


def identify(samples):
    energy = mean_square(samples)
    if energy > 16:
        for hz in TONES:
            if power(samples, hz) > energy * .65:
                return hz
    return None


def decode_pcm(data):
    pcm = array.array("h")
    pcm.frombytes(data)
    if sys.byteorder != "little":
        pcm.byteswap()
    return pcm


def diagnostics(pcm):
    """Keep short runs and holes intact. The verifier uses separate blocks."""
    first = None
    runs = {}
    for channel, name in enumerate(("L", "R")):
        samples = pcm[channel::2]
        blocks = []
        size = DIAGNOSTIC_BLOCK
        for start in range(0, len(samples), size):
            block = samples[start:start + size]
            if (first is None or start < first) and mean_square(block) > 16:
                first = start
            # A very short final fragment can imply almost any frequency.
            # Keep its onset, but require 5 ms to attribute a pitch.
            blocks.append(identify(block) if len(block) >= size // 2 else None)
        start = 0
        for hz, group in itertools.groupby(blocks):
            end = min(start + sum(1 for _ in group) * size, len(samples))
            if hz is not None:
                runs.setdefault((start, end - start, hz), []).append(name)
            start = end

    if first is None:
        yield "No non-silent block observed (10 ms blocks, RMS > 4)"
    else:
        yield f"First non-silent block at {first * 1000 // RATE} ms (10 ms blocks, RMS > 4)"
    for (start, length, hz), channels in sorted(runs.items()):
        yield (f"Raw run {'+'.join(channels)} {hz} Hz at {start * 1000 // RATE} ms "
               f"for {length * 1000 / RATE:g} ms")


def check(data):
    return verify(decode_pcm(data))


def verify(pcm):
    left = pcm[::2]
    blocks = [identify(left[i:i+BLOCK]) for i in range(0, len(left)-BLOCK+1, BLOCK)]
    # Permit a single damaged or inaudible 50 ms interval in a burst.
    for i in range(1, len(blocks)-1):
        if blocks[i] is None and blocks[i-1] == blocks[i+1]:
            blocks[i] = blocks[i-1]
    runs = []
    start = 0
    for hz, group in itertools.groupby(blocks):
        count = len(list(group))
        if hz is not None and count >= 2:
            runs.append((hz, start * 50, count * 50))
        start += count
    for i in range(len(runs)-3):
        match = runs[i:i+4]
        if (tuple(hz for hz, _, _ in match) == TONES * 2
                and all(350 <= ms <= 600 for _, _, ms in match)
                and all(abs(t - match[0][1] - k * 500) <= 100
                        for k, (_, t, _) in enumerate(match))):
            return match
    raise ValueError(f"Expected four alternating half-second tones. Measured {runs}")


def main(argv=None, source=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--diagnose", action="store_true",
                        help="report first non-silent block and all raw marker runs to stderr")
    args = parser.parse_args(argv)
    if source is None:
        source = sys.stdin.buffer
    try:
        pcm = decode_pcm(source.read())
        if args.diagnose:
            for line in diagnostics(pcm):
                print(line, file=sys.stderr)
        match = verify(pcm)
    except ValueError as error:
        print(error, file=sys.stderr)
        return 1
    for frequency, timestamp, duration in match:
        print(f"{frequency} Hz at {timestamp} ms for {duration} ms")
    return 0


if __name__ == "__main__":
    sys.exit(main())
