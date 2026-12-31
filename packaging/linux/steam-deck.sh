#!/usr/bin/env bash
# Build the native x86-64 AppImage. Only the packaging host needs the build
# tools. Keep the system's own Mesa, VA-API, NVIDIA and audio drivers.
# The result needs the glibc of the build machine or newer, see MAX_GLIBC in
# tests/steam-deck.sh. Releases are built on Ubuntu 24.04.
set -euo pipefail
cd "$(dirname "$0")/../.."
[[ $(uname -sm) == 'Linux x86_64' ]] || { echo 'Requires Linux x86-64' >&2; exit 1; }
out=$(realpath -m "${CARGO_TARGET_DIR:-target}/linux-release")
cache="${XDG_CACHE_HOME:-$HOME/.cache}/marslight/packaging"
mkdir -p "$out" "$cache"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT

fetch() {
    local url=$1 file=$2 digest=$3
    if [[ ! -f $file ]]; then
        curl -fsSL --retry 3 "$url" -o "$work/download"
        echo "$digest  $work/download" | sha256sum --check
        install -m644 "$work/download" "$file"
    fi
    echo "$digest  $file" | sha256sum --check
}

runtime="$cache/runtime-20251108-x86_64"
fetch https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-x86_64 \
    "$runtime" 2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d
fetch https://raw.githubusercontent.com/AppImage/type2-runtime/20251108/LICENSE \
    "$cache/runtime-20251108-LICENSE" aa154fc9070614bbe7921f89db11efd1dba7a1f3a41685958110e2230f9c0ca1
fetch https://ffmpeg.org/releases/ffmpeg-6.1.7.tar.xz \
    "$cache/ffmpeg-6.1.7.tar.xz" bda602e66efa78163a8c6d3280b984f75e680d6fe4d521761fa8d72c816e2e08

# NVIDIA's decoder needs these headers to build and its driver only at run time.
# This version works with drivers from 470.57 on and FFmpeg 6.1 accepts it. The
# commit id covers the content, and git checks what it receives against it.
headers=nv-codec-headers-11.1.5.3
headers_commit=43d91706e097565f57b311e567f0219838bcc2f6
headers_git="$cache/$headers.git"
git init -q --bare "$headers_git"
git -C "$headers_git" cat-file -e "$headers_commit^{commit}" 2>/dev/null ||
    git -C "$headers_git" fetch -q --depth 1 \
        https://github.com/FFmpeg/nv-codec-headers.git "$headers_commit"
git -C "$headers_git" archive --prefix="$headers/" -o "$work/$headers.tar.gz" "$headers_commit"
tar -xf "$work/$headers.tar.gz" -C "$work"
make -C "$work/$headers" PREFIX="$work/nvcodec" install

# The regular Ubuntu libavcodec pulls in an entire desktop media stack.
# Build just Marslight's three codecs with NVDEC, VA-API and the matching ABI.
# Configure stops if a library named here is missing, but not for a hwaccel,
# so tests/steam-deck.sh checks those.
# FFmpeg 6.1.7's AV1 decoder uses ff_av1_framerate from the AV1 parser.
tar -xf "$cache/ffmpeg-6.1.7.tar.xz" -C "$work"
(
    cd "$work/ffmpeg-6.1.7"
    PKG_CONFIG_PATH="$work/nvcodec/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}" \
        ./configure --prefix=/usr --disable-autodetect --disable-static --enable-shared \
        --disable-doc --disable-programs --disable-debug --disable-network \
        --disable-everything --disable-avformat --disable-avfilter --disable-avdevice \
        --disable-swresample --disable-swscale --enable-vaapi --enable-libdrm \
        --enable-ffnvcodec --enable-cuda --enable-nvdec --enable-parser=av1 \
        --extra-ldflags=-Wl,-z,defs --enable-decoder=h264,hevc,av1 \
        --enable-hwaccel=h264_vaapi,hevc_vaapi,av1_vaapi,h264_nvdec,hevc_nvdec,av1_nvdec
    make -j"${JOBS:-$(nproc)}"
    make DESTDIR="$work/ffmpeg" install
)
# Link against this copy, so the FFmpeg version of the build machine does not
# matter. Its .pc files name the final /usr prefix.
sed -i "s#^prefix=.*#prefix=$work/ffmpeg/usr#; s#^\(libdir\|includedir\)=/usr#\1=\${prefix}#" \
    "$work"/ffmpeg/usr/lib/pkgconfig/*.pc
# The program updates itself only from a package of this kind.
MARSLIGHT_PACKAGE=appimage PKG_CONFIG_PATH="$work/ffmpeg/usr/lib/pkgconfig" \
    cargo build --locked --release --bin marslight

app="$work/Marslight.AppDir"
doc="$app/usr/share/doc/marslight"
id=com.marslight.client
DESTDIR="$app" MARSLIGHT_BIN="${CARGO_TARGET_DIR:-target}/release/marslight" bash packaging/linux/install.sh /usr
bash packaging/notices.sh x86_64-unknown-linux-gnu "$doc"
mkdir -p "$app/usr/lib"
for lib in libavcodec.so.60 libavutil.so.58; do
    install -m755 "$work/ffmpeg/usr/lib/$lib" "$app/usr/lib/$lib"
done
cp "$app/usr/share/applications/$id.desktop" "$app/"
ln -s "usr/share/icons/hicolor/256x256/apps/$id.png" "$app/$id.png"
ln -s "$id.png" "$app/.DirIcon"
# This script is the build recipe for the bundled FFmpeg, as the LGPL asks.
install -m644 "$work/ffmpeg-6.1.7/COPYING.LGPLv2.1" "$doc/ffmpeg-COPYING.LGPLv2.1"
# The headers have no licence file. Each one begins with its own.
for header in "$work/$headers"/include/ffnvcodec/*.h; do
    echo "${header##*/}"
    sed '/\*\//q' "$header"
done > "$doc/nv-codec-headers-LICENSE"
install -m644 "$cache/runtime-20251108-LICENSE" "$doc/appimage-runtime-LICENSE"
install -Dm644 packaging/linux/steam-deck.sh "$doc/packaging/linux/steam-deck.sh"
cat > "$app/AppRun" <<'EOF'
#!/bin/sh
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
export LD_LIBRARY_PATH="$root/usr/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
exec "$root/usr/bin/marslight" "$@"
EOF
chmod 755 "$app/AppRun"
mksquashfs "$app" "$work/image.squashfs" -noappend -all-root -comp zstd -no-progress
cat "$runtime" "$work/image.squashfs" > "$work/Marslight.AppImage"
chmod 755 "$work/Marslight.AppImage"
bash tests/steam-deck.sh "$work/Marslight.AppImage"
install -m755 "$work/Marslight.AppImage" "$out/Marslight.AppImage"
# The LGPL asks for the source of the bundled FFmpeg next to the binary, with
# the headers that became part of it.
install -m644 "$cache/ffmpeg-6.1.7.tar.xz" "$work/$headers.tar.gz" "$out"
(cd "$out" && for file in Marslight.AppImage ffmpeg-6.1.7.tar.xz "$headers.tar.gz"; do
    sha256sum "$file" > "$file.sha256"
done)
echo "Built $out/Marslight.AppImage"
