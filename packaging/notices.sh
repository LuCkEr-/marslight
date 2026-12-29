#!/usr/bin/env bash
# Collect the manual, licences and notices that every package ships.
#   bash packaging/notices.sh TARGET_TRIPLE DIRECTORY
# Files keep their repository paths, so links between the documents still work.
# Such a document must not link to a file that is not copied here.
set -euo pipefail
cd "$(dirname "$0")/.."
target=${1:?target triple} out=${2:?output directory}
mkdir -p "$out"
# Git Bash prints a path that Windows programs understand with -W.
out=$(cd "$out" && { pwd -W 2>/dev/null || pwd; })

if ! command -v cargo-about >/dev/null; then
    cat >&2 <<'HELP'
cargo-about is missing. A package must carry the licence text of every crate
it links. Install the tool, then build the package again:
  cargo install --locked --features cli cargo-about@0.9.3
HELP
    exit 1
fi
cargo about generate --locked --fail --target "$target" \
    --output-file "$out/THIRD_PARTY_LICENSES.html" about.hbs
for crate in openh264-sys2 opus-pure ring; do
    grep -q "<li>$crate " "$out/THIRD_PARTY_LICENSES.html" ||
        { echo "THIRD_PARTY_LICENSES.html does not mention $crate" >&2; exit 1; }
done

find vendor assets/icons -type f \( -name 'LICENSE*' -o -name 'COPYING*' \) -exec cp --parents '{}' "$out" \;
cp --parents LICENSE VENDOR_NOTICES.md docs/usage.md packaging/MONITORS.md \
    packaging/linux/sunshine-monitors.sh packaging/windows/sunshine-monitors.ps1 "$out"

# These crates bundle C or assembly with several notices in one file, which
# cargo-about cannot attribute. Ship the files as published.
crates=${CARGO_HOME:-$HOME/.cargo}
if command -v cygpath >/dev/null; then crates=$(cygpath -u "$crates"); fi
for notice in aws-lc-sys/LICENSE openh264-sys2/upstream/LICENSE \
    ring/LICENSE ring/LICENSE-BoringSSL ring/LICENSE-other-bits; do
    crate=${notice%%/*}
    version=$(tr -d '\r' < Cargo.lock | grep -A1 -Fx "name = \"$crate\"" | sed -n 's/^version = "\(.*\)"$/\1/p')
    source=$(find "$crates"/registry/src/*/"$crate-$version" -maxdepth 0 -print -quit)
    install -Dm644 "$source/${notice#*/}" "$out/crates/$notice"
done
