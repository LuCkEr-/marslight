#!/usr/bin/env bash
# Four disposable Sunshine servers for the native Windows UI. Run on WSL2 NAT.
# Supply SUNSHINE_BIN, QA_PULSE_HOME and a fresh portable Windows CLIENT_EXE.
set -euo pipefail
umask 077
die() { echo "$*" >&2; exit 1; }
[[ $(wslinfo --networking-mode) == nat ]] || die 'A private WSL2 NAT network is required'
address=$(ip -4 -o addr show dev eth0 scope global | awk 'NR==1 {sub(/\/.*/,"",$4); print $4}')
python3 -c 'import ipaddress,sys; sys.exit(not ipaddress.ip_address(sys.argv[1]).is_private)' "$address"
client=$(realpath "${CLIENT_EXE:?}")
server=$(realpath "${SUNSHINE_BIN:?}")
pulse=$(realpath "${QA_PULSE_HOME:?}")
modules=$(find "$pulse/lib" -type d -path '*/pulse-*/modules' -print -quit)
lib="$pulse/lib/x86_64-linux-gnu"
[[ -d $modules && -x $server && -x $client && -x $pulse/bin/pulseaudio ]]
config=$(dirname "$client")/portable/config.toml
[[ -f $config && ! -L $config && -z ${MARSLIGHT_CONFIG_DIR:-} ]] || die "Create a fresh portable test profile"
[[ $("$client" list | tr -d '\r') == "No saved hosts." ]] || die "Use an empty profile"
for tool in Xvfb xauth xdpyinfo xclock xsetroot ss mcookie setsid pactl pacat; do command -v "$tool" >/dev/null; done
qa=$(mktemp -d /tmp/marslight-windows.XXXXXXXX)
groups=()
cleanup() {
    local status=$? i pid
    trap - EXIT INT TERM
    set +e
    for ((i=${#groups[@]}-1;i>=0;i--)); do
        pid=${groups[i]}
        if kill -TERM -- "-$pid" 2>/dev/null; then
            for _ in {1..40}; do kill -0 -- "-$pid" 2>/dev/null || break; sleep .1; done
            kill -KILL -- "-$pid" 2>/dev/null
        fi
        wait "$pid" 2>/dev/null
    done
    [[ $qa == /tmp/marslight-windows.???????? ]] && rm -rf -- "$qa"
    exit "$status"
}
trap cleanup EXIT
trap 'exit 1' INT TERM
unset WAYLAND_DISPLAY SESSION_MANAGER
export DBUS_SYSTEM_BUS_ADDRESS="unix:path=$qa/no-system-bus" DBUS_SESSION_BUS_ADDRESS="unix:path=$qa/no-bus"
export XAUTHORITY="$qa/display.auth" PULSE_COOKIE="$qa/cookie"
touch "$XAUTHORITY"
head -c 256 /dev/urandom > "$PULSE_COOKIE"
colors=('' '#20588a' '#914124' '#1e7654' '#743c8d')
echo "QA_HOSTS=$qa"
d=140
for i in 1 2 3 4; do
    host="$qa/host-$i"
    mkdir -p "$host/config" "$host/data"
    while [[ -e /tmp/.X11-unix/X$d || -e /tmp/.X$d-lock ]]; do ((d+=1)); done
    export DISPLAY=:$d HOME="$host" XDG_CONFIG_HOME="$host/config" XDG_DATA_HOME="$host/data"
    export XDG_RUNTIME_DIR="$host" PULSE_RUNTIME_PATH="$host" PULSE_SINK="mars$i" PULSE_SERVER="unix:$host/audio.socket"
    xauth add "$DISPLAY" MIT-MAGIC-COOKIE-1 "$(mcookie)"
    setsid Xvfb "$DISPLAY" -auth "$XAUTHORITY" -nolisten tcp -noreset -nocursor -dpi 96 -screen 0 640x360x24 >"$host/x.log" 2>&1 &
    groups+=("$!")
    for _ in {1..60}; do xdpyinfo >/dev/null 2>&1 && break; sleep .05; done
    xdpyinfo >/dev/null 2>&1 || die "Failed to start display $i"
    xsetroot -solid "${colors[i]}"
    setsid xclock -digital -update 1 -strftime "Mars $i  %H:%M:%S" -geometry 460x100+90+130 \
        -face 'DejaVu Sans Mono:bold:size=26' -padding 25 -bg '#102030' -fg '#fff4cc' -borderwidth 0 >"$host/clock.log" 2>&1 &
    groups+=("$!")
    LD_LIBRARY_PATH="$lib:$lib/pulseaudio:$modules" setsid "$pulse/bin/pulseaudio" -n \
        --daemonize=no --use-pid-file=no --exit-idle-time=-1 --disable-shm --high-priority=no --realtime=no \
        --dl-search-path="$modules" -L "module-native-protocol-unix socket=$host/audio.socket auth-cookie=$PULSE_COOKIE" \
        -L "module-null-sink sink_name=mars$i rate=48000 channels=2" >"$host/audio.log" 2>&1 &
    groups+=("$!")
    for _ in {1..50}; do [[ -S $host/audio.socket ]] && break; sleep .05; done
    [[ $(pactl get-default-sink) == "mars$i" ]] || die "Failed to start mixer $i"
    port=$((48000+100*i))
    echo '{"env":{},"apps":[{"name":"Desktop","image-path":"desktop.png"}]}' > "$host/apps.json"
    cat > "$host/sunshine.conf" <<EOF
port = $port
address_family = ipv4
bind_address = $address
origin_web_ui_allowed = pc
upnp = disabled
sunshine_name = Mars $i
capture = x11
encoder = software
sw_preset = ultrafast
system_tray = disabled
keyboard = disabled
mouse = disabled
controller = disabled
audio_sink = mars$i
min_log_level = 0
file_apps = $host/apps.json
credentials_file = $host/state.json
file_state = $host/state.json
cert = $host/host.crt
pkey = $host/host.key
log_path = $host/stream.log
EOF
    mkfifo "$host/pin"
    exec 8<>"$host/pin"
    (cd "$host"; export QT_QPA_PLATFORM=xcb; exec setsid "$server" -0 "$host/sunshine.conf" <&8 8>&-) >"$host/console.log" 2>&1 &
    pid=$!
    groups+=("$pid")
    ready() { ss -lntHp "sport = :$port" | grep -F "$address:$port " | grep -q "pid=$pid,"; }
    for _ in {1..100}; do ready && break; kill -0 "$pid" || break; sleep .1; done
    ready || die "Mars $i failed to listen on its private WSL address"
    printf -v pin '%04d' "$((RANDOM % 10000))"
    printf '%s\n' "$pin" >&8
    exec 8>&-
    timeout 35 "$client" pair "$address:$port" "$pin"
    unset pin
    [[ -s $host/host.crt && -s $host/host.key ]]
    ((d+=1))
done
[[ $(grep -c '^paired = true' "$config") == 4 ]] || die 'Pairings were not saved in the disposable profile'
echo "Ready. Launch the portable Windows client. Stop with Ctrl+C or touch $qa/stop"
for _ in {1..2400}; do
    [[ ! -f $qa/stop ]] || break
    sleep 1
done
