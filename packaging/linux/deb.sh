#!/usr/bin/env bash
# Build a .deb for the Debian or Ubuntu release this runs on. It uses the
# distribution's FFmpeg, so build it once per release.
set -euo pipefail
cd "$(dirname "$0")/../.."
[[ $(uname -sm) == 'Linux x86_64' ]] || { echo 'Requires Linux x86-64' >&2; exit 1; }
command -v dpkg-shlibdeps >/dev/null || { echo 'Install dpkg-dev' >&2; exit 1; }
target=$(realpath -m "${CARGO_TARGET_DIR:-target}")
out="$target/linux-release"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT

# shellcheck source=/dev/null
release=$(. /etc/os-release && echo "$ID$VERSION_ID")
# The program updates itself only from a package of this kind. The kind names
# the release, because the FFmpeg of another one has other library versions.
MARSLIGHT_PACKAGE="deb-$release" cargo build --locked --release --bin marslight
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)
version="$version-1~$release"
package="$work/package"
doc="$package/usr/share/doc/marslight"
policy=usr/share/polkit-1/actions/com.marslight.client.policy
DESTDIR="$package" MARSLIGHT_BIN="$target/release/marslight" bash packaging/linux/install.sh /usr
# install.sh leaves it out, because a copy built by hand does not update itself.
install -Dm644 "packaging/linux/${policy##*/}" "$package/$policy"
bash packaging/notices.sh x86_64-unknown-linux-gnu "$doc"
cat > "$doc/copyright" <<'COPYRIGHT'
Marslight is free software under the GNU General Public License, version 3 or
later. The full text is in /usr/share/common-licenses/GPL-3. VENDOR_NOTICES.md
and THIRD_PARTY_LICENSES.html in this directory cover the bundled code.
COPYRIGHT

# dpkg-shlibdeps finds what the binary links. Vulkan, Wayland and fontconfig
# are opened at run time and have to be named.
mkdir -p "$work/debian" "$package/DEBIAN"
printf 'Source: marslight\n\nPackage: marslight\nArchitecture: amd64\n' > "$work/debian/control"
depends=$(cd "$work" && dpkg-shlibdeps -O --ignore-missing-info package/usr/bin/marslight |
    sed -n 's/^shlibs:Depends=//p')
[[ $depends == *libavcodec* ]] || { echo 'FFmpeg is not linked. Install its development packages.' >&2; exit 1; }
cat > "$package/DEBIAN/control" <<CONTROL
Package: marslight
Version: $version
Architecture: amd64
Section: games
Priority: optional
Maintainer: Marslight contributors <contributors@marslight.invalid>
Installed-Size: $(du -sk "$package/usr" | cut -f1)
Depends: $depends, libvulkan1, libwayland-client0, libfontconfig1
Recommends: mesa-vulkan-drivers | vulkan-icd, va-driver-all | va-driver, fonts-dejavu-core, pkexec
Description: Sunshine and GameStream desktop streaming client
 Stream up to four desktops at once in one window or separate windows.
 Decodes H.264, HEVC and AV1 with VA-API or NVDEC and falls back to software.
CONTROL
(cd "$package" && find usr -type f -print0 | LC_ALL=C sort -z | xargs -0 md5sum) > "$package/DEBIAN/md5sums"
chmod -R u=rwX,go=rX "$package"
# GitHub renames uploads with a ~, which would break the published checksums.
file="marslight_${version//\~/.}_amd64.deb"
dpkg-deb --root-owner-group --build "$package" "$work/$file"

# Start the packaged binary against the installed libraries and an empty profile.
dpkg-deb --extract "$work/$file" "$work/check"
export MARSLIGHT_CONFIG_DIR="$work/profile"
"$work/check/usr/bin/marslight" list | grep -Fxq 'No saved hosts.'
# polkit compares this path as text. If it is wrong or missing, updates still
# ask for a password, but with a prompt that explains nothing.
program=$(sed -n 's#.*exec\.path">\(.*\)</annotate>#\1#p' "$work/check/$policy")
[[ -n $program && -x $work/check$program ]] ||
    { echo "$policy does not name the packaged program" >&2; exit 1; }
# Only a program that was built for a .deb looks for an update in that folder.
# Ask the program, because the optimizer does not keep the kind as one readable
# text in the file.
answer=$("$work/check$program" install-update "$work/none" 2>&1) || true
[[ $answer == *'no update information'* ]] ||
    { echo "The packaged program does not know that it is in a .deb: $answer" >&2; exit 1; }
mkdir -p "$out"
install -m644 "$work/$file" "$out/$file"
(cd "$out" && sha256sum "$file" > "$file.sha256")
echo "Built $out/$file"
