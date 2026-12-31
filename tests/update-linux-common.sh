#!/usr/bin/env bash
# What the update tests for Linux share. update-linux.sh and its parts source it.
# shellcheck disable=SC2034 # The parts use these.
export LC_ALL=C.UTF-8
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
work=$(realpath "$CARGO_TARGET_DIR")
old=$work/packages/old new=$work/packages/new
kind=deb-ubuntu24.04

fail() {
    echo "FAILED: $*" >&2
    # Only ever the private display of open_display.
    if [[ -n ${private_display:-} ]] && import -window root "$work/failed.png" 2> /dev/null; then
        echo "A picture is in $work/failed.png" >&2
    fi
    exit 1
}
passed() { echo "  ok  $*"; }
version_in() { sed -n 's/^version = "\(.*\)"$/\1/p' "$1/update.toml"; }
digest() { sha256sum "$1" | cut -d' ' -f1; }

# Everything of one run is in $qa, so removing that folder is all there is to
# clean up.
make_qa() {
    [[ -s $new/update.toml ]] || fail 'Build the packages first with "build"'
    qa=$(mktemp -d "$work/run.XXXXXXXX")
    trap clean_up EXIT
    trap 'exit 1' INT TERM
    mkdir "$qa/release" "$qa/profile"
    enter_qa
}
enter_qa() {
    export MARSLIGHT_CONFIG_DIR="$qa/profile"
    current=$(version_in "$old") next=$(version_in "$new")
}
clean_up() {
    local status=${1:-$?} file
    trap - EXIT
    if ((status)); then
        for file in client.log pkexec.log profile/logs/marslight.log; do
            [[ ! -s $qa/$file ]] || { echo "--- $file" >&2; tail -n 25 "$qa/$file" >&2; }
        done
    fi
    [[ -z ${server:-} ]] || kill "$server" 2> /dev/null || true
    # An overlay leaves a folder that not even its owner can read.
    chmod -R u+rwX "$qa" 2> /dev/null || true
    rm -rf -- "${qa:?}"
    exit "$status"
}

# The stand-in for the releases on GitHub. It offers what is in $qa/release.
serve() {
    python3 -B "$repo/tests/update_server.py" "$qa/release" --port-file "$qa/port" 2>> "$qa/requests" &
    server=$!
    for _ in {1..100}; do
        [[ ! -s $qa/port ]] || break
        sleep .1
    done
    [[ -s $qa/port ]] || fail 'The update server did not start'
    export MARSLIGHT_UPDATE_URL="http://127.0.0.1:$(< "$qa/port")"
}
offer() {
    rm -f -- "${qa:?}"/release/*
    cp -- "$@" "$qa/release/"
}
misbehave() { curl -fsS --noproxy '*' -X PUT -d "$2" "$MARSLIGHT_UPDATE_URL/faults/$1"; }
behave() { curl -fsS --noproxy '*' -X DELETE "$MARSLIGHT_UPDATE_URL/faults/$1"; }

# Sign what packaging/release.py refuses to describe: describe VERSION KIND FILE [KEY]
describe() {
    local body
    body=$(cat <<TOML
version = "$1"
date = "2027-01-15"

[[packages]]
kind = "$2"
file = "${3##*/}"
size = $(stat -c %s "$3")
sha256 = "$(digest "$3")"
TOML
    )
    printf '%s\n' "$body" > "$qa/body"
    printf '# signature: %s\n' \
        "$(openssl pkeyutl -sign -rawin -inkey "${4:-$work/key.pem}" -in "$qa/body" | base64 -w0)"
    cat "$qa/body"
}

# Run a command that has to end with STATUS and say TEXT: answers STATUS TEXT COMMAND...
answers() {
    local expected=$1 text=$2 status=0
    shift 2
    answer=$(timeout 90 "$@" 2>&1) || status=$?
    [[ $status == "$expected" && $answer == *"$text"* ]] ||
        fail "Expected status $expected and '$text', got $status and: $answer"
}

# The rest needs a private network and /tmp, see private in update-linux.sh.

private_place() {
    qa=${QA:?Start tests/update-linux.sh instead}
    enter_qa
    ip link set lo up
    # Hides the display of a real desktop, and takes the mounts of AppImages.
    mkdir "$qa/tmp"
    mount --bind "$qa/tmp" /tmp
    chmod 1777 /tmp
    mkdir -m 1777 /tmp/.X11-unix
    # A program that loses its variables must not find a real profile either.
    mkdir -m 700 "$qa/home" "$qa/runtime"
    export HOME="$qa/home" XDG_RUNTIME_DIR="$qa/runtime"
    export DBUS_SESSION_BUS_ADDRESS="unix:path=$qa/none" DBUS_SYSTEM_BUS_ADDRESS="unix:path=$qa/none"
    export PULSE_SERVER="unix:$qa/none" ALSA_CONFIG_PATH=/dev/null
}
new_profile() {
    rm -rf -- "${qa:?}/profile"
    mkdir "$MARSLIGHT_CONFIG_DIR"
}

open_display() {
    # Mesa's software driver has the processor in its name on newer systems.
    VK_ICD_FILENAMES=$(compgen -G '/usr/share/vulkan/icd.d/lvp_icd*.json' | head -n 1) ||
        fail 'Install mesa-vulkan-drivers'
    export VK_ICD_FILENAMES DISPLAY=:77
    Xvfb :77 -screen 0 1280x800x24 -noreset -nolisten tcp &> "$qa/xvfb.log" &
    for _ in {1..50}; do
        ! xdpyinfo &> /dev/null || break
        sleep .1
    done
    xdpyinfo > /dev/null || fail 'Xvfb did not start'
    private_display=yes
    # With the first key, the server changes to the keyboard of xdotool. openbox
    # then sets up its shortcuts again and would miss the one that was pressed.
    xdotool key Shift_L
    openbox --sm-disable &> "$qa/openbox.log" &
}

# Start a program and wait for its window: open_window COMMAND...
open_window() {
    "$@" &>> "$qa/client.log" &
    client=$!
    find_window
}
find_window() {
    for _ in {1..150}; do
        kill -0 "$client" 2> /dev/null || fail 'Marslight ended'
        window=$(xdotool search --onlyvisible --name '^Marslight$' 2> /dev/null | head -n 1) || true
        # It can be the one that a restart is about to close.
        if [[ -n $window ]] &&
            xdotool windowsize "$window" 1180 760 windowmove "$window" 20 30 2> /dev/null; then
            return
        fi
        sleep .1
    done
    fail 'Marslight has no window'
}
close_window() {
    within 10 'The window does not become the active one' is_active
    # Like the button of the window. "xdotool windowclose" would cut it off. It
    # fails if the window is gone before the keys are up.
    xdotool key --clearmodifiers alt+F4 2> /dev/null || true
    within 10 'Marslight does not close' has_ended
    wait "$client" || fail "Marslight ended with status $?"
}
is_active() { [[ $(xdotool getactivewindow 2> /dev/null) == "$window" ]]; }
has_ended() { ! kill -0 "$client" 2> /dev/null; }

# Give a CONDITION some time: within SECONDS TEXT CONDITION...
within() {
    local end=$((SECONDS + $1)) text=$2
    shift 2
    until "$@"; do
        ((SECONDS < end)) || fail "$text"
        sleep .1
    done
}

# Print where TEXT is in the bar above the page, and on standard error what the
# bar says.
find_in_bar() {
    timeout 10 import -window "$window" -crop 940x52+238+0 +repage "$qa/bar.png" 2> /dev/null || return
    convert "$qa/bar.png" -resize 300% -colorspace Gray -negate -depth 8 "$qa/bar.pgm"
    tesseract "$qa/bar.pgm" "$qa/bar" --psm 11 tsv 2> /dev/null
    python3 - "$qa/bar.tsv" "$1" <<'PY'
import csv
import sys

with open(sys.argv[1], encoding="utf-8") as file:
    rows = csv.DictReader(file, delimiter="\t", quoting=csv.QUOTE_NONE)
    words = [row for row in rows if row["text"].strip()]
wanted = sys.argv[2].split()
print(*(word["text"] for word in words), file=sys.stderr)
for start in range(len(words) - len(wanted) + 1):
    found = words[start:start + len(wanted)]
    if [word["text"] for word in found] == wanted:
        left, right = int(found[0]["left"]), int(found[-1]["left"]) + int(found[-1]["width"])
        top, height = int(found[0]["top"]), int(found[0]["height"])
        print(238 + (left + right) // 6, (top + height // 2) // 3)
        sys.exit()
sys.exit(1)
PY
}
# Wait until the bar says TEXT: see TEXT [SECONDS]
see() {
    local end=$((SECONDS + ${2:-20}))
    until place=$(find_in_bar "$1" 2> "$qa/bar.txt"); do
        kill -0 "$client" 2> /dev/null || fail "Marslight ended before its bar said '$1'"
        ((SECONDS < end)) || fail "The bar does not say '$1' but: $(cat "$qa/bar.txt")"
        # A restart opens another window.
        find_window
        sleep .3
    done
}
press() {
    see "$1"
    # shellcheck disable=SC2086 # Two numbers.
    xdotool mousemove --window "$window" $place click 1
    # Away from the button, whose color changes below the pointer. The window
    # can be gone by now.
    xdotool mousemove 1270 790
}
