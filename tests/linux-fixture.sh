#!/usr/bin/env bash
# Start a disposable X11 host and client. Only screenshots leave the fixture.
set -euo pipefail
umask 077
export LC_ALL=C.UTF-8
here=$(cd "$(dirname "$0")" && pwd)
client_bin=$(realpath "${MARSLIGHT_BIN:-$here/../target/release/marslight}")
server_bin=$(realpath "${SUNSHINE_BIN:-$(command -v sunshine)}")
export OUTPUT=$(realpath -m "${OUTPUT:-$here/../target/linux-qa/release}")
for tool in Xvfb xauth xclock xsetroot xdotool xdpyinfo openbox tesseract import convert python3 ss mcookie setsid timeout; do
    command -v "$tool" >/dev/null || { echo "Missing $tool" >&2; exit 1; }
done
[[ -x $client_bin && -x $server_bin ]]
for id in 91 92; do
    [[ ! -e /tmp/.X11-unix/X$id && ! -e /tmp/.X$id-lock ]] ||
        { echo "X display :$id is already in use" >&2; exit 1; }
done
if ss -lntH 'sport = :48000' | grep -q .; then
    echo "Port 48000 is already in use" >&2
    exit 1
fi
qa=$(mktemp -d /tmp/marslight-ui.XXXXXXXX)
children=()
wait_for_exit() {
    local pid=$1
    for _ in {1..50}; do
        if ! kill -0 -- "$pid" 2>/dev/null; then return; fi
        sleep .1
    done
    echo "Timed out waiting for fixture child $pid" >&2
    return 1
}
cleanup() {
    trap - EXIT INT TERM
    if [[ -s "$qa/client.log" ]]; then
        grep -iE 'using software decoding|vaapi|va-api|decoder failed|hardware device|libva (error|info)' "$qa/client.log" |
            tail -12 || true
    fi
    # Sunshine still needs its X server during shutdown. Stop the client
    # and server before the window manager and displays, even after errors.
    for ((i=${#children[@]}-1; i>=0; i--)); do
        pid=${children[i]}
        # Stop the private client process group if playback checks failed.
        target=$pid
        if [[ $pid == "${client:-}" ]]; then target="-$pid"; fi
        if kill -TERM -- "$target" 2>/dev/null && ! wait_for_exit "$target"; then
            kill -KILL -- "$target" 2>/dev/null || true
        fi
        wait "$pid" 2>/dev/null || true
    done
    if [[ $qa == /tmp/marslight-ui.???????? ]]; then rm -rf -- "$qa"; fi
}
trap cleanup EXIT
trap 'exit 1' INT TERM
unset WAYLAND_DISPLAY ZED_HEADLESS ZED_DEVICE_ID SESSION_MANAGER
export HOME="$qa/env" XDG_CONFIG_HOME="$qa/env/config" XDG_DATA_HOME="$qa/env/data"
export MARSLIGHT_CONFIG_DIR="$qa/profile" MARSLIGHT_QA_DIR="$qa/profile"
export XAUTHORITY="$qa/display.auth" DISPLAY=:92
export XDG_RUNTIME_DIR="$qa/runtime" XDG_CACHE_HOME="$qa/cache"
export DBUS_SYSTEM_BUS_ADDRESS="unix:path=$qa/no-system-bus"
export DBUS_SESSION_BUS_ADDRESS="unix:path=$qa/no-bus"
# Never route a fixture to the user's sound server.
export PULSE_SERVER="unix:${QA_AUDIO_SOCKET:-$qa/no-audio}"
mkdir -p "$HOME" "$qa/host" "$qa/profile" "$OUTPUT" "$XDG_RUNTIME_DIR"
# linux-ui.sh checks separate player windows, including window teardown.
case ${QA_STREAM_SIZE:-1920x1080} in
    1920x1080) width=1920 height=1080 ;;
    3840x2160) width=3840 height=2160 ;;
    *) echo 'Unrecognized QA_STREAM_SIZE' >&2; exit 1 ;;
esac
cat > "$MARSLIGHT_CONFIG_DIR/config.toml" <<EOF
[stream]
width = $width
height = $height
fps = 60
bitrate_mbps = 20
separate_windows = true
EOF
case ${QA_VIDEO_CODEC:-Auto} in
    Auto) ;;
    H264|Hevc|Av1) printf 'codec = "%s"\n' "$QA_VIDEO_CODEC" >> "$MARSLIGHT_CONFIG_DIR/config.toml" ;;
    *) echo 'Unrecognized QA_VIDEO_CODEC' >&2; exit 1 ;;
esac
touch "$XAUTHORITY"
for id in 91 92; do
    xauth add ":$id" MIT-MAGIC-COOKIE-1 "$(mcookie)"
    geometry=1280x720
    if [[ $id == 92 ]]; then geometry=${QA_CLIENT_DISPLAY:-1280x840}; fi
    Xvfb ":$id" -auth "$XAUTHORITY" -nolisten tcp -noreset -screen 0 "${geometry}x24" >"$qa/xvfb-$id.log" 2>&1 &
    children+=("$!")
    echo "$!" > "$qa/display-$id.pid"
    for _ in {1..50}; do
        if DISPLAY=:$id xdpyinfo &>/dev/null; then break; fi
        sleep .1
    done
    DISPLAY=:$id xdpyinfo >/dev/null
done
DISPLAY=:91 xclock -digital -update 1 -strftime 'SUNSHINE   /   LINUX     %H:%M:%S' \
    -geometry 1080x150+100+284 -face 'DejaVu Sans Mono:bold:size=32' \
    -bg '#102a3c' -fg '#ffe79a' -padding 40 -borderwidth 0 &
children+=("$!")
openbox --sm-disable >"$qa/openbox.log" 2>&1 &
children+=("$!")
cd "$qa/host"
echo '{"env":{},"apps":[{"name":"Desktop","image-path":"desktop.png"}]}' > apps.json
cat > sunshine.conf <<EOF
port = 48000
address_family = ipv4
bind_address = 127.0.0.1
origin_web_ui_allowed = pc
upnp = disabled
sunshine_name = Marslight Linux QA
capture = x11
encoder = software
sw_preset = ultrafast
system_tray = disabled
keyboard = disabled
mouse = disabled
controller = disabled
audio_sink = qa
min_log_level = 0
file_apps = $qa/host/apps.json
credentials_file = $qa/host/state.json
file_state = $qa/host/state.json
cert = $qa/host/host.crt
pkey = $qa/host/host.key
log_path = $qa/host/stream.log
EOF
case ${QA_VIDEO_CODEC:-Auto} in
    Hevc) echo 'hevc_mode = 2' >> sunshine.conf ;;
    Av1) echo 'av1_mode = 2' >> sunshine.conf ;;
esac
mkfifo pin
exec 8<>pin
DISPLAY=:91 QT_QPA_PLATFORM=xcb "$server_bin" -0 "$qa/host/sunshine.conf" <&8 >console.log 2>&1 &
server=$!
children+=("$server")
for _ in {1..80}; do
    if ! kill -0 "$server" 2>/dev/null; then
        grep -Ei 'error: |warning: |fatal: ' console.log |
            grep -viE 'cert|secret|password|token|key|sessionurl' | tail -10 >&2 || true
        echo 'Sunshine stopped during fixture startup' >&2
        exit 1
    fi
    if ss -lntHp 'sport = :48000' | grep -F '127.0.0.1:48000' | grep -q "pid=$server,"; then break; fi
    sleep .1
done
ss -lntHp 'sport = :48000' | grep -F '127.0.0.1:48000' | grep -q "pid=$server,"
setsid "$client_bin" 8>&- >"$qa/client.log" 2>&1 &
client=$!
children+=("$client")
echo "$client" > "$qa/client.pid"

xdo() { timeout 5 xdotool "$@"; }
check_launcher() {
    [[ $(xdo getactivewindow) == "$launcher" && $(xdo getwindowpid "$launcher") == "$client" ]] ||
        { echo 'Test launcher exited or lost focus' >&2; exit 1; }
}
for _ in {1..100}; do
    kill -0 "$client"
    if launcher=$(xdo getactivewindow 2>/dev/null) &&
        [[ $(xdo getwindowpid "$launcher" 2>/dev/null) == "$client" &&
           $(xdo getwindowname "$launcher" 2>/dev/null) == Marslight ]]; then
        break
    fi
    sleep .1
done
check_launcher

# The discovered computer count moves the Add computer button vertically.
# Find its text instead of assuming a particular machine is on this LAN.
for _ in {1..35}; do
    kill -0 "$client"
    y=$(import -window "$launcher" -crop 215x490+13+122 png:- |
        convert - +repage -resize 200% -colorspace Gray -negate -threshold 60% png:- |
        tesseract stdin stdout --psm 6 tsv 2>/dev/null |
        awk '$12=="Add" {print int(122+($8+$10/2)/2)}')
    if [[ $y =~ ^[0-9]+$ ]]; then break; fi
    sleep .2
done
[[ $y =~ ^[0-9]+$ ]]
check_launcher
xdo mousemove --window "$launcher" 98 "$y" click 1
sleep .4
check_launcher
xdo type --delay 50 '127.0.0.1:48000'
xdo key Return
for _ in {1..25}; do
    label=$(import -window "$launcher" -crop 480x60+261+83 png:- |
        convert - +repage -resize 200% -colorspace Gray -negate -threshold 60% png:- |
        tesseract stdin stdout --psm 7 2>/dev/null)
    if [[ $label == 'Marslight Linux QA' ]]; then break; fi
    sleep .2
done
[[ $label == 'Marslight Linux QA' ]]
check_launcher
xdo mousemove --window "$launcher" 0 0
import -window "$launcher" -depth 8 "$OUTPUT/unpaired.png"
xdo mousemove --window "$launcher" 348 369 click 1
for scale in 250 200 300 175 225 275; do
    sleep .25
    check_launcher
    pin=$(import -window "$launcher" -crop 287x86+266+261 png:- |
        convert - +repage -resize "$scale%" -colorspace Gray -negate -threshold 60% png:- |
        tesseract stdin stdout --psm 7 -c tessedit_char_whitelist=0123456789 2>/dev/null)
    if [[ $pin =~ ^[0-9]{4}$ ]]; then break; fi
done
[[ $pin =~ ^[0-9]{4}$ ]] || { echo "Could not read the test PIN" >&2; exit 1; }
printf '%s\n' "$pin" >&8
unset pin
for _ in {1..50}; do
    if grep -Fq 'paired = true' "$qa/profile/config.toml" 2>/dev/null; then break; fi
    sleep .2
done
grep -Fq 'paired = true' "$qa/profile/config.toml"
echo 'Paired the temporary Linux profile'
bash "$here/linux-ui.sh"
check_launcher
xdo key alt+F4
wait_for_exit "$client"
wait "$client"
if kill -0 -- "-$client" 2>/dev/null; then
    echo "Client process group still alive after exit" >&2
    exit 1
fi
unset 'children[-1]'
