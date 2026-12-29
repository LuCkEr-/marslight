#!/usr/bin/env bash
# Exercise the same depacketizer and Reed-Solomon codec as the native client.
set -euo pipefail
cd "$(dirname "$0")/../vendor/moonlight-common-c"
binary=$(mktemp)
trap 'rm -f -- "$binary"' EXIT
ulimit -c 0
"${CC:-cc}" -std=gnu11 -Wall -Wextra -Wno-unused-parameter -Werror \
    -Isrc -Ienet/include -Inanors -Inanors/deps -Inanors/deps/obl \
    ../../tests/rtp_video_stats.c src/RtpVideoQueue.c nanors/rs.c \
    nanors/deps/obl/{oblas_common,oblas_lite}.c -o "$binary"
"$binary"
