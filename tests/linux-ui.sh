#!/usr/bin/env bash
# Opt-in regression test for the two private Xvfb displays in docs/testing.md.
# Run against an already paired, idle, single-app fixture. Never use a real desktop.
set -euo pipefail
export LC_ALL=C.UTF-8
: "${MARSLIGHT_QA_DIR:?expected the disposable Linux QA profile directory}"
: "${OUTPUT:?choose a directory for the client screenshots}"
qa=$(realpath "$MARSLIGHT_QA_DIR/..")
export XAUTHORITY="$qa/display.auth" DISPLAY=:92
for id in 91 92; do
    pid=$(cat "$qa/display-$id.pid")
    [[ $(readlink "/proc/$pid/exe") == */Xvfb ]]
    grep -Fxzq ":$id" "/proc/$pid/cmdline"
    grep -Fxzq "$XAUTHORITY" "/proc/$pid/cmdline"
done
client=$(cat "$qa/client.pid")
log="$qa/host/stream.log"
offset=$(stat -c %s "$log")
grep -Fxzq "MARSLIGHT_CONFIG_DIR=$MARSLIGHT_QA_DIR" "/proc/$client/environ"
grep -Fxq 'last_host = "127.0.0.1:48000"' "$MARSLIGHT_QA_DIR/config.toml"
grep -Fxq 'bind_address = 127.0.0.1' "$qa/host/sunshine.conf"
grep -Fxq 'sunshine_name = Marslight Linux QA' "$qa/host/sunshine.conf"
mkdir -p "$OUTPUT"

expect_idle() {
    python3 - <<'PY'
from http.client import HTTPConnection
from xml.etree import ElementTree

host = HTTPConnection("127.0.0.1", 48000, timeout=3)
host.request("GET", "/serverinfo")
response = host.getresponse()
info = ElementTree.fromstring(response.read())
if (response.status != 200 or info.get("status_code") != "200" or
        info.findtext("hostname") != "Marslight Linux QA" or
        info.findtext("currentgame") != "0" or info.findtext("state") != "SUNSHINE_SERVER_FREE"):
    raise SystemExit("Expected the idle Linux test instance on 127.0.0.1:48000")
PY
}
events() {
    tail -c "+$((offset + 1))" "$log" |
        grep -Eo 'DESTINATION :: /(launch|resume|cancel)|CLIENT (CONNECTED|DISCONNECTED)' |
        sed 's/DESTINATION :: //'
}

xdo() { timeout 5 xdotool "$@"; }
die() { echo "$*" >&2; exit 1; }
window_id() {
    local id found=
    # search matches the legacy WM_NAME. Read the UTF-8 title separately.
    while read -r id; do
        [[ $(xdo getwindowname "$id" 2>/dev/null) == "$1" ]] || continue
        [[ -z $found ]] || die "Multiple windows titled $1"
        found=$id
    done < <(xdo search --onlyvisible --name '^Marslight' 2>/dev/null)
    [[ -n $found ]] || return 1
    printf '%s\n' "$found"
}
check_window() {
    [[ $(xdo getactivewindow) == "$window" && $(xdo getwindowpid "$window") == "$client" ]] ||
        die "Marslight window $window exited or lost focus"
}
activate() {
    window=$1
    [[ $(xdo getwindowpid "$window") == "$client" ]] || die "Unexpected window owner"
    xdo windowactivate --sync "$window"
    check_window
}
player_window() {
    local id title='Marslight — Marslight Linux QA / Desktop'
    for _ in {1..150}; do
        kill -0 "$client" || die 'Launcher exited'
        if id=$(window_id "$title"); then
            [[ $id != "$launcher" && $(xdo getwindowpid "$id") == "$client" ]] ||
                die "Expected a distinct player window owned by the test client"
            # Use identical window-relative crops across launch and resume.
            xdo windowsize "$id" 1180 760
            xdo windowmove "$id" 24 24
            activate "$id"
            echo "Player  $title  ($id)"
            return
        fi
        sleep .1
    done
    die "Missing player window: $title"
}
back_to_library() {
    for _ in {1..120}; do
        kill -0 "$client" || die 'Launcher exited with its player'
        # Closing the player destroys its window, not the shared GPUI process.
        if ! xdo getwindowname "$window" &>/dev/null &&
            [[ $(events | tail -n 1) == 'CLIENT DISCONNECTED' ]]; then
            activate "$launcher"
            return
        fi
        sleep .1
    done
    die "Player window $window did not close and disconnect"
}
click() { check_window; xdo mousemove --window "$window" "$1" "$2" click 1; }
key() { check_window; xdo key "$1"; }
snap() {
    check_window
    timeout 8 import -window "$window" -depth 8 "$OUTPUT/$1.png"
}
read_label() {
    convert "$OUTPUT/$1.png" -crop "$2" +repage -resize 200% -colorspace Gray \
        -negate -threshold 60% png:- | tesseract stdin stdout --psm "${3:-7}" 2>/dev/null
}
expect() {
    local name=$1 area=$2 pattern=$3 actual
    for _ in {1..25}; do
        snap "$name"
        actual=$(read_label "$name" "$area" "${4:-7}")
        if [[ $actual =~ $pattern ]]; then
            echo "$name  $actual"
            return
        fi
        sleep .2
    done
    echo "Expected $pattern in $name, saw '$actual'" >&2
    exit 1
}

# Verify the clock inside the video, away from client decorations and stats.
clock='[0-9]{2}:[0-9]{2}:[0-9]{2}'
moving_video() {
    local name=$1 first area=210x65+742+360
    expect "$name" "$area" "$clock"
    first=$(read_label "$name" "$area")
    # Allow a second statistics sample after the audio encoder starts.
    sleep 4
    expect "$name-live" "$area" "$clock"
    [[ $first != "$(read_label "$name-live" "$area")" ]] ||
        { echo 'Frozen video' >&2; exit 1; }
}

# Inspect the real rendered text. The fixture can negotiate different
# decoders, and idle-screen bitrate and FPS can stay nearly constant.
# The decoded frame count must keep rising across a fullscreen round trip.
diagnostics_on() {
    local name=$1 previous=${2:-0} mode text
    for _ in {1..15}; do
        snap "$name"
        for mode in 6 11; do
            text=$(read_label "$name" 1130x235+12+525 "$mode" | tr '\n' ' ')
            text=${text,,}
            [[ $text == *'stream diagnostics'* && $text == *network* &&
                $text == *decode* && $text == *playback* ]] || continue
            [[ $text =~ (h[. ]?26[45]|hevc|av1) &&
                $text =~ [0-9]+([.,][0-9]+)?[[:space:]]*mbps &&
                $text =~ [1-9][0-9]*([.,][0-9]+)?[[:space:]]*fps &&
                $text =~ ([0-9]+)[[:space:]]+frames ]] || continue
            diagnostics_frames=$((10#${BASH_REMATCH[1]}))
            if [[ ${QA_STREAM_SIZE:-} == 3840x2160 ]]; then
                [[ $text =~ 3840[[:space:]]*[^0-9[:space:]]?[[:space:]]*2160 ]] || continue
            fi
            case ${QA_VIDEO_CODEC:-Auto} in
                H264) [[ $text =~ h[.[:space:]]?264 ]] || continue ;;
                Hevc) [[ $text =~ (hevc|h[.[:space:]]?265) ]] || continue ;;
                Av1) [[ $text =~ av1 ]] || continue ;;
            esac
            if [[ ${QA_EXPECT_VAAPI:-0} == 1 ]]; then
                [[ ${text//[^a-z]/} == *decodervaapi* ]] || continue
            fi
            if (( diagnostics_frames > previous )); then
                # The last line should contain readable guidance. The
                # previous layout rendered only an ellipsis at its left.
                [[ $(convert "$OUTPUT/$name.png" -crop 350x20+65+713 +repage \
                    -colorspace Gray -threshold 45% -format '%[fx:mean>0.01]' info:) == 1 ]] ||
                    die "Diagnostics advice is missing or clipped in $name"
                echo "$name  $text"
                return
            fi
        done
        sleep .2
    done
    die "Expected live diagnostics above $previous frames in $name, saw '$text'"
}
diagnostics_off() {
    local name=$1 height=$2
    # The fixture has no bright content under this panel. Test the pixels
    # directly so an OCR failure can never count as a successful dismissal.
    for _ in {1..20}; do
        snap "$name"
        # The independent bitrate suggestion can still appear in the
        # bottom-right of a windowed stream with diagnostics dismissed.
        if [[ $(convert "$OUTPUT/$name.png" -crop "630x235+12+$((height-235))" \
                +repage -colorspace Gray -format '%[fx:maxima<0.7]' info:) == 1 ]]; then
            echo "$name  Diagnostics hidden"
            return
        fi
        sleep .15
    done
    die "Diagnostics still visible in $name"
}

launcher=$(window_id 'Marslight') || die 'Expected a single Marslight launcher'
activate "$launcher"
expect library 480x60+261+83 '^Marslight Linux QA$'
expect library 148x38+274+531 '^Desktop$'
expect_idle
DISPLAY=:91 xsetroot -solid '#21435e'
click 357 424
player_window
expect player 96x38+1062+5 'Disconnect'
click 966 24
xdo mousemove --window "$window" 907 63
moving_video playing
diagnostics_on diagnostics-launch
if [[ ${QA_PROFILE_VIDEO:-0} == 1 ]]; then
    # Keep OCR off the render path. Collect one point per diagnostic update
    # at a fixed window size, then read the saved images after disconnect.
    for sample in {01..15}; do
        sleep 1.03
        snap "profile-$sample"
    done
fi
click 1090 24
back_to_library
expect disconnected 182x39+267+152 'Resume Desktop'
DISPLAY=:91 xsetroot -solid '#86421f'
click 355 171
player_window
expect resume-player 96x38+1062+5 'Disconnect'
moving_video resumed
# The host changed from blue to orange while disconnected. Sample an
# unobstructed area and tolerate the color conversion performed by H.264.
for state in playing-live resumed-live; do
    blue=$(convert "$OUTPUT/$state.png" -format '%[fx:p{180,186}.b>p{180,186}.r]' info:)
    if [[ $state == playing-live ]]; then
        [[ $blue == 1 ]]
    else
        [[ $blue == 0 ]]
    fi
done
click 966 24
xdo mousemove --window "$window" 907 63
diagnostics_on diagnostics-resume
key F11
# Scale the clock crop with the centered 16:9 video, including letterboxing.
read -r dw dh < <(xdo getdisplaygeometry)
vw=$((dw * 9 <= dh * 16 ? dw : dh * 16 / 9))
crop_w=$((222 * vw / 1280))
crop_h=$((58 * vw / 1280))
crop_x=$((dw / 2 + 170 * vw / 1280))
crop_y=$((dh / 2 - 41 * vw / 1280))
expect fullscreen "${crop_w}x${crop_h}+${crop_x}+${crop_y}" "$clock"
[[ $(identify -format '%wx%h' "$OUTPUT/fullscreen.png") == "${dw}x${dh}" ]]
key ctrl+alt+shift+s
diagnostics_off diagnostics-fullscreen "$dh"
key ctrl+alt+shift+s
key F11
expect restored 96x38+1062+5 'Disconnect'
diagnostics_on diagnostics-restored "$diagnostics_frames"
click 966 24
xdo mousemove --window "$window" 907 63
diagnostics_off diagnostics-dismissed 760
key ctrl+alt+shift+q
back_to_library
expect disconnected-again 182x39+267+152 'Resume Desktop'
sequence=$'/launch\nCLIENT CONNECTED\nCLIENT DISCONNECTED\n/resume\nCLIENT CONNECTED\nCLIENT DISCONNECTED'
[[ $(events) == "$sequence" ]]
click 500 171
expect confirm 504x40+258+254 'Quit Desktop on Marslight Linux QA'
grep -Fxq 'last_host = "127.0.0.1:48000"' "$MARSLIGHT_QA_DIR/config.toml"
click 410 364
expect ended 148x38+274+531 '^Desktop$'
expect_idle

# Verify the library itself fills a docked display, as well as the video.
key F11
for _ in {1..25}; do
    snap library-fullscreen
    if [[ $(identify -format '%wx%h' "$OUTPUT/library-fullscreen.png") == "${dw}x${dh}" ]]; then break; fi
    sleep .2
done
[[ $(identify -format '%wx%h' "$OUTPUT/library-fullscreen.png") == "${dw}x${dh}" ]]
# The host heading moves with the responsive banner. Read the whole block.
expect library-fullscreen 480x200+261+35 'Marslight Linux QA' 6
key F11

# A new launch instead of resume, an early cancel, or extra connections fail.
events
[[ $(events) == "$sequence"$'\n/cancel' ]]
