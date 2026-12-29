#!/usr/bin/env bash
# Install the built program, its launcher entry and icons.
#   bash packaging/linux/install.sh                          for this user, in ~/.local
#   sudo bash packaging/linux/install.sh /usr/local          for every user
#   bash packaging/linux/install.sh --uninstall [PREFIX]     remove the same files
# MARSLIGHT_BIN selects another binary. The packaging scripts set DESTDIR.
set -euo pipefail
cd "$(dirname "$0")/../.."
remove=0
if [[ ${1:-} == --uninstall ]]; then remove=1; shift; fi
prefix=${1:-$HOME/.local}
[[ $prefix == /* ]] || { echo "Give an absolute prefix, not $prefix" >&2; exit 1; }
root="${DESTDIR:-}$prefix"
binary=${MARSLIGHT_BIN:-${CARGO_TARGET_DIR:-target}/release/marslight}
id=com.marslight.client

files=("bin/marslight" "share/applications/$id.desktop" "share/metainfo/$id.metainfo.xml")
for size in 16 24 32 48 64 128 256; do
    files+=("share/icons/hicolor/${size}x$size/apps/$id.png")
done

if ((remove)); then
    for file in "${files[@]}"; do rm -f -- "$root/$file"; done
    echo "Removed Marslight from $root. Settings and pairings stay in ~/.config/marslight."
else
    [[ -x $binary ]] || { echo "Missing $binary. Run cargo build --locked --release first." >&2; exit 1; }
    for file in "${files[@]}"; do
        case $file in
            bin/*) install -Dm755 "$binary" "$root/$file" ;;
            share/icons/*) install -Dm644 "packaging/linux/${file#share/}" "$root/$file" ;;
            *) install -Dm644 "packaging/linux/${file##*/}" "$root/$file" ;;
        esac
    done
fi

# Package managers refresh these caches themselves.
if [[ -z ${DESTDIR:-} ]]; then
    update-desktop-database "$root/share/applications" 2>/dev/null || true
    gtk-update-icon-cache -q -t "$root/share/icons/hicolor" 2>/dev/null || true
    if ((!remove)) && [[ :$PATH: != *":$prefix/bin:"* ]]; then
        echo "Add $prefix/bin to PATH, or the launcher entry cannot find marslight." >&2
    fi
fi
