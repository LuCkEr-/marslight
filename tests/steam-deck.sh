#!/usr/bin/env bash
# Verify the delivered AppImage, including the mounted entry point and private codecs.
set -euo pipefail
# The oldest glibc that docs/usage.md promises to support. A newer build
# machine raises it without any other sign, so fail here instead.
MAX_GLIBC=2.38
repo=$(cd "$(dirname "$0")/.." && pwd)
image=${1:-"$repo/target/linux-release/Marslight.AppImage"}
[[ -x $image ]] || { echo "Missing executable AppImage: $image" >&2; exit 1; }
qa=$(mktemp -d)
trap 'rm -rf -- "$qa"' EXIT
install -Dm755 "$image" "$qa/Deck Apps/Marslight.AppImage"
cd "$qa"
export MARSLIGHT_CONFIG_DIR="$qa/test profile"
mkdir "$MARSLIGHT_CONFIG_DIR"
image="$qa/Deck Apps/Marslight.AppImage"
"$image" --appimage-extract >/dev/null
app="$qa/squashfs-root"
[[ -x $app/AppRun && -s $app/.DirIcon ]]
grep -Fxq 'Name=Marslight' "$app/com.marslight.client.desktop"
for file in LICENSE VENDOR_NOTICES.md THIRD_PARTY_LICENSES.html docs/usage.md \
    ffmpeg-COPYING.LGPLv2.1 nv-codec-headers-LICENSE appimage-runtime-LICENSE; do
    [[ -s $app/usr/share/doc/marslight/$file ]] || { echo "Missing $file" >&2; exit 1; }
done
# Weak version references, such as Rust's optional pidfd calls, do not count.
glibc=$(readelf -VW "$app/usr/bin/marslight" "$app"/usr/lib/*.so.* |
    sed -nE 's/.*Name: GLIBC_([0-9.]+) +Flags: none.*/\1/p' | sort -V | tail -1)
if [[ -z $glibc || $(printf '%s\n' "$glibc" "$MAX_GLIBC" | sort -V | tail -1) != "$MAX_GLIBC" ]]; then
    echo "The package needs glibc ${glibc:-unknown}, but the documented minimum is $MAX_GLIBC" >&2
    exit 1
fi

# Poison the inherited library path. A host with FFmpeg installed could
# otherwise hide an AppRun that loads the wrong copy or drops the arguments.
mkdir incompatible
for library in libavcodec.so.60 libavutil.so.58; do
    [[ -s $app/usr/lib/$library ]]
    readelf -d "$app/usr/bin/marslight" | grep -F "[$library]" >/dev/null
    touch "incompatible/$library"
done
LD_LIBRARY_PATH="$app/usr/lib" ldd -r "$app/usr/bin/marslight" > dependencies
if grep -E 'not found|undefined symbol' dependencies; then exit 1; fi
# Ask the decoders themselves. The library also contains its configure line,
# which names every hwaccel even if configure left it out.
LD_LIBRARY_PATH="$app/usr/lib" python3 -I - <<'EOF'
import ctypes
import itertools
import sys

avutil = ctypes.CDLL("libavutil.so.58")
avcodec = ctypes.CDLL("libavcodec.so.60")
avutil.av_hwdevice_get_type_name.restype = ctypes.c_char_p
avcodec.avcodec_find_decoder_by_name.restype = ctypes.c_void_p
# AVCodecHWConfig: pixel format, methods, device type.
avcodec.avcodec_get_hw_config.restype = ctypes.POINTER(ctypes.c_int * 3)
avcodec.avcodec_get_hw_config.argtypes = [ctypes.c_void_p, ctypes.c_int]

for codec in ("h264", "hevc", "av1"):
    decoder = avcodec.avcodec_find_decoder_by_name(codec.encode())
    configs = (avcodec.avcodec_get_hw_config(decoder, index) for index in itertools.count())
    offered = {
        avutil.av_hwdevice_get_type_name(config.contents[2]).decode()
        for config in itertools.takewhile(bool, configs)
    }
    if missing := {"cuda", "vaapi"} - offered:
        sys.exit(f"The bundled {codec} decoder lacks {', '.join(sorted(missing))}")
EOF
export LD_LIBRARY_PATH="$qa/incompatible"
timeout 15 "$image" list > mounted.txt
timeout 15 "$app/AppRun" list > extracted.txt
grep -Fxq 'No saved hosts.' mounted.txt
cmp mounted.txt extracted.txt
# An older version starts the new one like this before it takes its place.
timeout 15 "$image" --version | grep -Exq 'marslight [0-9]+\.[0-9]+\.[0-9]+'
# The program has to know its package, or it never updates. Only one from a
# package asks the server, which does not exist here, and only one from a .deb
# would accept the second command.
answer=$(MARSLIGHT_UPDATE_URL=http://127.0.0.1:9 timeout 15 "$image" update --check 2>&1) || true
answer+=$(timeout 15 "$image" install-update "$qa" 2>&1) || true
[[ $answer == *'could not reach the download server'*'not installed by a package manager'* ]] ||
    { echo "The program does not know that it is an AppImage: $answer" >&2; exit 1; }
# The program is inside the mount, but the folder is beside the AppImage.
mkdir "$qa/Deck Apps/portable"
printf '[[hosts]]\nname = "Carried"\naddress = "carried.local"\n' > "$qa/Deck Apps/portable/config.toml"
XDG_CONFIG_HOME="$qa/unused" timeout 15 env -u MARSLIGHT_CONFIG_DIR "$image" list > portable.txt
grep -Fxq $'Carried\tcarried.local\tunpaired' portable.txt
echo 'Steam Deck package checks passed'
