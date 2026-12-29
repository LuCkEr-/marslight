#!/usr/bin/env bash
# Four real Sunshine desktops, one launcher, four simultaneously visible players.
# Use the prerequisites in docs/testing.md. Run inside a fresh network namespace
# with only lo up, or allow the script to create one with unshare -Urn.
# QA_SPATIAL=1 adds speaker isolation checks to the private audio fixture.
# QA_BOARD=1 selects the tiled player instead of separate windows.
# tests/linux-monitors.sh adds real monitor profiles and UI pairing.
# QA_POINTER=1 tests uncaptured pointing on the board, including a 4K
# fullscreen desktop. Add QA_ABSOLUTE=1 for the explicit absolute setting.
set -euo pipefail
umask 077
export LC_ALL=C.UTF-8
for tool in Xvfb xauth xclock xsetroot xdotool xdpyinfo openbox tesseract import convert \
            ip ss mcookie setsid timeout; do
    command -v "$tool" >/dev/null || { echo "Missing $tool" >&2; exit 1; }
done
if [[ $(ip -o link show | wc -l) != 1 ]]; then
    exec unshare -Urn bash -c 'ip link set lo up; exec bash "$@"' bash "$0" "$@"
fi
ip -o -4 addr show dev lo | grep -q 'inet 127\.0\.0\.1/' ||
    { echo "Run inside a private network namespace with lo up" >&2; exit 1; }

here=$(cd "$(dirname "$0")" && pwd)
remote_hosts=0
if [[ -n ${QA_AUDIO_SOCKET:-} ]]; then remote_hosts=1; fi
if [[ ${QA_POINTER:-0} == 1 ]]; then
    QA_BOARD=1
    remote_hosts=1
    source "$here/linux-pointer.sh"
fi
client_bin=$(realpath "${MARSLIGHT_BIN:-$here/../target/release/marslight}")
server_bin=$(realpath "${SUNSHINE_BIN:-$(command -v sunshine)}")
OUTPUT=$(realpath -m "${OUTPUT:-$here/../target/linux-qa/multistream}")
[[ -x $client_bin && -x $server_bin ]]
mkdir -p "$OUTPUT"

qa=$(mktemp -d /tmp/marslight-multi.XXXXXXXX)
groups=()
addresses=()
displays=()
servers=()
players=()
colors=('' '#20588a' '#914124' '#1e7654' '#743c8d')
die() { echo "$*" >&2; exit 1; }

# Stop the client before hosts, and hosts before their X servers.
cleanup() {
    local result=$? group index
    trap - EXIT INT TERM
    set +e
    if (( result != 0 )) && [[ -n ${client:-} ]]; then
        timeout 5 import -window root -depth 8 "$OUTPUT/failed.png" 2>/dev/null
        for i in 1 2 3 4; do
            echo "Mars $i events:" >&2
            events "$i" >&2
            grep -Ei 'Error: |Warning: |Fatal: ' "$qa/host-$i/stream.log" |
                grep -viE 'cert|secret|password|token|key|sessionurl' | tail -6 >&2
        done
        grep -Ei 'failed|panic|error' client.log |grep -viE 'cert|secret|password|token|key|sessionurl'| tail -8 >&2
    fi
    for ((index=${#groups[@]}-1; index>=0; index--)); do
        group=${groups[index]}
        if kill -TERM -- "-$group" 2>/dev/null; then
            for _ in {1..40}; do
                kill -0 -- "-$group" 2>/dev/null || break
                sleep .1
            done
            kill -KILL -- "-$group" 2>/dev/null
        fi
        wait "$group" 2>/dev/null
    done
    if [[ $qa == /tmp/marslight-multi.???????? ]]; then rm -rf -- "$qa"; fi
    exit "$result"
}
trap cleanup EXIT
trap 'exit 1' INT TERM
unset WAYLAND_DISPLAY ZED_HEADLESS ZED_DEVICE_ID SESSION_MANAGER
export HOME="$qa/env" XDG_CONFIG_HOME="$qa/env/config" XDG_DATA_HOME="$qa/env/data"
export XDG_RUNTIME_DIR="$qa/runtime" XDG_CACHE_HOME="$qa/cache"
export XAUTHORITY="$qa/display.auth" MARSLIGHT_CONFIG_DIR="$qa/profile"
# A system Avahi daemon could advertise through its own network namespace.
export DBUS_SYSTEM_BUS_ADDRESS="unix:path=$qa/no-system-bus"
export DBUS_SESSION_BUS_ADDRESS="unix:path=$qa/no-bus" PULSE_SERVER="unix:$qa/no-audio"
export NO_PROXY='127.0.0.1,localhost' no_proxy='127.0.0.1,localhost'
if [[ ${QA_SPATIAL:-0} == 1 && -z ${QA_AUDIO_SOCKET:-} ]]; then
    die 'QA_SPATIAL requires QA_AUDIO_SOCKET on a private PulseAudio server'
fi
if [[ -n ${QA_AUDIO_SOCKET:-} ]]; then
    # Opt in only with a dedicated test daemon.
    [[ -S $QA_AUDIO_SOCKET && $QA_AUDIO_SOCKET = /* ]]
    export PULSE_SERVER="unix:$QA_AUDIO_SOCKET" NO_PROXY='*' no_proxy='*'
    : "${QA_PULSE_HOME:?Set the path to the test PulseAudio installation}"
    : "${PULSE_COOKIE:?Expected the private test daemon cookie}"
    [[ $(pactl get-default-sink) == qa ]]
    [[ $(pactl list short sinks | wc -l) == 1 ]]
    pactl list short sinks | grep -Eq '^[0-9]+[[:space:]]+qa[[:space:]]+module-null-sink.c'
    [[ -z $(pactl list short sink-inputs) ]]
fi
mkdir -p "$HOME" "$XDG_RUNTIME_DIR" "$MARSLIGHT_CONFIG_DIR"
touch "$XAUTHORITY"
cd "$qa"

# Keep CPU-only X11 capture and software decoding affordable on CI runners.
cat > "$MARSLIGHT_CONFIG_DIR/config.toml" <<'EOF'
[stream]
width = 640
height = 360
fps = 30
bitrate_mbps = 3
auto_adjust_bitrate = false
codec = "H264"
enable_gamepad = false
keep_awake = false
EOF
if [[ ${QA_EXPECT_VAAPI:-0} == 1 ]]; then
    echo 'hardware_acceleration = true' >> "$MARSLIGHT_CONFIG_DIR/config.toml"
else
    echo 'hardware_acceleration = false' >> "$MARSLIGHT_CONFIG_DIR/config.toml"
fi
if [[ ${QA_POINTER:-0} == 1 ]]; then
    echo 'system_shortcuts = false' >> "$MARSLIGHT_CONFIG_DIR/config.toml"
    if [[ ${QA_ABSOLUTE:-0} == 1 ]]; then
        echo 'absolute_mouse_mode = true' >> "$MARSLIGHT_CONFIG_DIR/config.toml"
    fi
fi

for id in {101..199}; do
    [[ ! -e /tmp/.X11-unix/X$id && ! -e /tmp/.X$id-lock ]] || continue
    displays+=(":$id")
    xauth add ":$id" MIT-MAGIC-COOKIE-1 "$(mcookie)"
    size=640x360
    if (( ${#displays[@]} == 1 )); then
        size=2544x936
        if [[ ${QA_POINTER:-0} == 1 ]]; then size=3840x2160; fi
    fi
    isolate=()
    run_display=()
    if (( remote_hosts && ${#displays[@]} > 1 )); then
        isolate=(unshare -n)
    fi
    setsid "${isolate[@]}" Xvfb ":$id" -auth "$XAUTHORITY" -nolisten tcp -noreset -screen 0 "${size}x24" \
        >"xvfb-$id.log" 2>&1 &
    groups+=("$!")
    if [[ ${#isolate[@]} -gt 0 ]]; then
        run_display=(nsenter -t "${groups[-1]}" -n --)
    fi
    for _ in {1..50}; do
        if DISPLAY=:$id "${run_display[@]}" xdpyinfo &>/dev/null; then break; fi
        sleep .1
    done
    kill -0 "${groups[-1]}"
    DISPLAY=:$id "${run_display[@]}" xdpyinfo >/dev/null
    if (( ${#displays[@]} == 5 )); then break; fi
done
[[ ${#displays[@]} == 5 ]] || die 'Five free X displays required'
export DISPLAY=${displays[0]}
setsid openbox --sm-disable >openbox.log 2>&1 &
groups+=("$!")
xsetroot -solid '#14141a'

if [[ -n ${QA_MONITORS:-} ]]; then
    source "$here/linux-monitors.sh"
    monitor_setup
fi

events() {
    grep -Eo 'DESTINATION :: /(launch|resume|cancel)|CLIENT (CONNECTED|DISCONNECTED)' \
        "$qa/host-$1/stream.log" | sed 's/DESTINATION :: //' || true
}
ready() {
    "${run_host[@]}" ss -lntHp "sport = :$1" | grep -F "$address:$1 " | grep -q "pid=$2,"
}
for i in 1 2 3 4; do
    port=$((48000 + 100 * i))
    host="$qa/host-$i"
    mkdir "$host"
    host_audio="$PULSE_SERVER"
    run_host=()
    address=127.0.0.1
    sink=qa
    if (( remote_hosts )); then
        # One private virtual link per PC, no bridge or default route.
        ns=${groups[i]}
        [[ $(readlink "/proc/$ns/ns/net") != "$(readlink /proc/self/ns/net)" ]]
        run_host=(nsenter -t "$ns" -n --)
        ip link add "pc$i" type veth peer name link0 netns "$ns"
        ip addr add "10.77.$i.1/24" dev "pc$i"
        ip link set "pc$i" up
        address="10.77.$i.2"
        "${run_host[@]}" ip link set lo up
        "${run_host[@]}" ip addr add "$address/24" dev link0
        "${run_host[@]}" ip link set link0 up
    fi
    if [[ -n ${QA_AUDIO_SOCKET:-} ]]; then
        sink="mars$i"
        # Sunshine may switch the default sink on connection. Give each
        # server its own mixer so it can never capture the client's return.
        host_audio="unix:$host/audio.socket"
        (
            lib="$QA_PULSE_HOME/lib/x86_64-linux-gnu"
            modules=$(find "$QA_PULSE_HOME/lib" -type d -path '*/pulse-*/modules' -print -quit)
            export LD_LIBRARY_PATH="$lib:$lib/pulseaudio:$modules"
            export HOME="$host" PULSE_SERVER="$host_audio" PULSE_RUNTIME_PATH="$host"
            exec setsid "${run_host[@]}" "$QA_PULSE_HOME/bin/pulseaudio" -n --daemonize=no \
                --use-pid-file=no --exit-idle-time=-1 --disable-shm --high-priority=no --realtime=no \
                --dl-search-path="$modules" \
                -L "module-native-protocol-unix socket=$host/audio.socket auth-cookie=$PULSE_COOKIE" \
                -L "module-null-sink sink_name=$sink rate=48000 channels=2"
        ) >"$host/pulse.log" 2>&1 &
        groups+=("$!")
        for _ in {1..50}; do
            if [[ -S $host/audio.socket ]]; then break; fi
            sleep .05
        done
        [[ $(pactl -s "$host_audio" get-default-sink) == "$sink" ]] ||
            { tail -5 "$host/pulse.log"; die "Mars $i audio server did not start"; }
    fi
    addresses[i]="$address"
    DISPLAY=${displays[i]} "${run_host[@]}" xsetroot -solid "${colors[i]}"
    DISPLAY=${displays[i]} "${run_host[@]}" xdotool mousemove 620 340
    DISPLAY=${displays[i]} setsid "${run_host[@]}" xclock -digital -update 1 -strftime '%H:%M:%S' \
        -geometry 328x100+156+130 -face 'DejaVu Sans Mono:bold:size=40' \
        -padding 32 -bg '#102030' -fg '#fff4cc' -borderwidth 0 >"$host/clock.log" 2>&1 &
    groups+=("$!")
    echo '{"env":{},"apps":[{"name":"Desktop","image-path":"desktop.png"}]}' >"$host/apps.json"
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
audio_sink = $sink
min_log_level = 0
file_apps = $host/apps.json
credentials_file = $host/state.json
file_state = $host/state.json
cert = $host/host.crt
pkey = $host/host.key
log_path = $host/stream.log
EOF
    if [[ -n ${QA_MONITORS:-} ]]; then monitor_profile "$i"; fi
    # One private stdin per host. Queue its PIN before starting the CLI
    # handshake, so the two ends never block waiting on one another.
    mkfifo "$host/pin"
    exec 8<>"$host/pin"
    (
        cd "$host"
        export DISPLAY=${displays[i]} QT_QPA_PLATFORM=xcb HOME="$host" PULSE_SINK="$sink" PULSE_SERVER="$host_audio"
        export XDG_CONFIG_HOME="$host/config" XDG_DATA_HOME="$host/data"
        exec setsid "${run_host[@]}" "$server_bin" -0 "$host/sunshine.conf" <&8 8>&-
    ) >"$host/console.log" 2>&1 &
    servers[i]=$!
    groups+=("${servers[i]}")
    for _ in {1..120}; do
        kill -0 "${servers[i]}" || die "Mars $i exited before pairing"
        if ready "$port" "${servers[i]}"; then break; fi
        sleep .1
    done
    ready "$port" "${servers[i]}" || die "Mars $i did not bind $address:$port"
    if [[ -n ${QA_MONITORS:-} ]]; then
        # The host keeps the FIFO open. Supply the actual UI-generated PIN later.
        exec 8>&-
        continue
    fi
    printf -v pin '%04d' "$((RANDOM % 10000))"
    printf '%s\n' "$pin" >&8
    exec 8>&-
    timeout 35 "$client_bin" pair "$address:$port" "$pin"
    unset pin
    [[ -s $host/host.crt && -s $host/host.key ]]
done
config="$MARSLIGHT_CONFIG_DIR/config.toml"

xdo() { timeout 5 xdotool "$@"; }
window_id() {
    local id found=
    # search matches the legacy WM_NAME bytes. getwindowname reads the
    # UTF-8 _NET_WM_NAME that the window manager actually displays.
    while read -r id; do
        [[ $(xdo getwindowname "$id" 2>/dev/null) == "$1" ]] || continue
        [[ -z $found ]] || return 1
        found=$id
    done < <(xdo search --onlyvisible --name '^Marslight' 2>/dev/null)
    [[ -n $found ]] || return 1
    printf '%s\n' "$found"
}
wait_window() {
    local title=$1 id pid
    for _ in {1..150}; do
        kill -0 "$client" || die 'Launcher exited'
        if id=$(window_id "$title"); then
            pid=$(xdo getwindowpid "$id")
            [[ $pid == "$client" ]] || die "Unexpected owner for $title"
            grep -Fxzq "MARSLIGHT_CONFIG_DIR=$MARSLIGHT_CONFIG_DIR" "/proc/$pid/environ" ||
                die "Unexpected test profile for $title"
            printf '%s\n' "$id"
            return
        fi
        sleep .1
    done
    xdo search --onlyvisible --name 'Marslight' getwindowname %@ >&2 || true
    die "Missing window: $title"
}
activate() {
    [[ $(xdo getwindowpid "$1") == "$client" ]] || die "Unexpected window owner"
    xdo windowactivate --sync "$1"
    [[ $(xdo getactivewindow) == "$1" ]] || die "Could not activate window $1"
}
snap() { timeout 8 import -window "$1" -depth 8 "$2"; }
click() {
    [[ $(xdo getactivewindow) == "$launcher" ]] || die 'Launcher lost focus'
    xdo mousemove --window "$launcher" "$1" "$2" click 1
}

# Click a button or a menu item that changes what several streams sound like.
choose_mix() {
    local desired=$1 x=$2 y=$3
    if grep -Fqx "sound_mix = \"$desired\"" "$config"; then
        die "The sound was $desired before the click"
    fi
    click "$x" "$y"
    xdo mousemove 2530 920
    for _ in {1..30}; do
        if grep -Fqx "sound_mix = \"$desired\"" "$config"; then return; fi
        sleep .1
    done
    die "The sound did not change to $desired"
}

# Keep the ordinary four-host test intact. The optional checks also verify
# every unassigned speaker, including center, LFE and side channels.
verify_mix() {
    local stage=$1 positions=$2 target=root
    shift 2
    if [[ ${QA_SPATIAL:-0} == 1 ]]; then
        if [[ ${QA_BOARD:-0} == 1 ]]; then target=$launcher; fi
        sleep .35
        snap "$target" "$OUTPUT/spatial-$stage.png"
        echo "$stage  Mars positions in host order  $positions"
        python3 "$here/verify_mixed_streams.py" --hosts "$qa" --positions "$positions" "$@"
    else
        python3 "$here/verify_mixed_streams.py" --hosts "$qa" "$@"
    fi
}

mix_preferences() {
    local desired=$1 item
    case $desired in All) item=320 ;; Placed) item=354 ;; Selected) item=388 ;; esac
    activate "$launcher"
    click 76 727
    sleep .35
    click 358 120
    sleep .35
    snap "$launcher" "$OUTPUT/sound-before-$desired.png"
    click 1016 276
    sleep .35
    choose_mix "$desired" 1016 "$item"
    sleep .35
    snap "$launcher" "$OUTPUT/sound-$desired.png"
    click 1102 56
    sleep .35
}

# Put a player into the numbered position in the 2 x 2 window arrangement.
place_player() {
    local index=$1 slot=$2
    [[ $(xdo getwindowpid "${players[index]}") == "$client" ]] || die "Unexpected Mars $index owner"
    xdo windowmove "${players[index]}" "$((1208 + (slot-1)%2*664))" "$((12 + (slot-1)/2*464))"
}

# Detect the caption on the real GPUI tile or resume button. Click only
# when the launcher selection and the visible text agree.
launch() {
    local host_index=$1 action=$2 port caption crop left top label coords title
    port=$((48000 + 100 * host_index))
    activate "$launcher"
    click 104 "$((164 + (host_index - 1) * 68))"
    caption=Desktop
    left=272 top=532 crop=150x48
    if [[ $action == resume ]]; then
        caption=Resume
        left=267 top=154 crop=192x50
    fi
    for _ in {1..40}; do
        if grep -Fqx "last_host = \"${addresses[host_index]}:$port\"" "$config"; then
            snap "$launcher" launcher.png
            label=$(convert launcher.png -crop "$crop+$left+$top" +repage -resize 250% \
                -colorspace Gray -negate -threshold 60% png:- |
                tesseract stdin stdout --psm 7 tsv 2>/dev/null)
            coords=$(awk -v word="$caption" -v x="$left" -v y="$top" \
                '$12==word {print int(x+($7+$9/2)/2.5), int(y+($8+$10/2)/2.5); exit}' <<< "$label")
            if [[ $coords =~ ^([0-9]+)\ ([0-9]+)$ ]]; then
                cp launcher.png "$OUTPUT/$action-$host_index.png"
                click "${BASH_REMATCH[1]}" "${BASH_REMATCH[2]}"
                break
            fi
        fi
        sleep .2
    done
    [[ -n ${coords:-} ]] || die "Could not select $caption on Mars $host_index"
    if [[ ${QA_BOARD:-0} == 1 ]]; then
        players[host_index]=$launcher
    else
        title="Marslight — Mars $host_index / Desktop"
        players[host_index]=$(wait_window "$title")
        activate "${players[host_index]}"
        xdo windowsize "${players[host_index]}" 640 408
        place_player "$host_index" "$host_index"
        xdo mousemove 2530 920
    fi
    echo "$action  Mars $host_index  window ${players[host_index]}"
    for _ in {1..100}; do
        if [[ $(events "$host_index" | tail -1) == 'CLIENT CONNECTED' ]]; then return; fi
        xdo getwindowname "${players[host_index]}" >/dev/null 2>&1 || break
        sleep .1
    done
    die "Mars $host_index did not connect"
}

# Check host identity from the decoded background, independent of the window
# title. Two OCR samples of the clock detect frozen background players.
read_clock() {
    local index=$1 rgb color=${colors[$1]#\#} r g b clock
    if [[ ${QA_BOARD:-0} == 1 ]]; then
        snap "$launcher" board.png || return 1
        convert board.png -crop "640x408+${tile_x[index]}+${tile_y[index]}" +repage frame.png
    else
        snap "${players[index]}" frame.png || return 1
    fi
    rgb=$(convert frame.png -format '%[fx:round(255*p{55,120}.r)] %[fx:round(255*p{55,120}.g)] %[fx:round(255*p{55,120}.b)]' info:)
    read -r r g b <<< "$rgb"
    (( (r-16#${color:0:2})**2 + (g-16#${color:2:2})**2 + (b-16#${color:4:2})**2 < 40**2 )) || return 1
    clock=$(convert frame.png -crop 328x100+156+178 +repage -resize 200% \
        -colorspace Gray -negate -threshold 60% png:- |
        tesseract stdin stdout --psm 7 -c tessedit_char_whitelist=0123456789: 2>/dev/null)
    [[ $clock =~ ^([01][0-9]|2[0-3]):[0-5][0-9]:[0-5][0-9]$ ]] || return 1
    echo "$clock"
}
live() {
    local stage=$1 index pass value
    local -a first=()
    shift
    activate "$launcher"
    for pass in start live; do
        for index in "$@"; do
            if [[ ${QA_BOARD:-0} == 1 ]]; then
                [[ $(xdo search --onlyvisible --name '^Marslight') == "$launcher" ]] ||
                    die "Found an extra player window"
            else
                [[ $(window_id "Marslight — Mars $index / Desktop") == "${players[index]}" ]] ||
                    die "Mars $index changed windows"
            fi
            for _ in {1..25}; do
                if value=$(read_clock "$index") && [[ $value != "${first[index]:-}" ]]; then break; fi
                sleep .2
            done
            [[ -n $value && $value != "${first[index]:-}" ]] ||
                die "Mars $index video is missing, incorrect or frozen"
            first[index]=$value
            echo "$stage-$pass  Mars $index  $value"
        done
        if [[ ${QA_BOARD:-0} == 1 ]]; then
            snap "$launcher" "$OUTPUT/$stage-$pass.png"
        else
            snap root "$OUTPUT/$stage-$pass.png"
        fi
        if [[ $pass == start ]]; then sleep 2; fi
    done
}
close_player() {
    local index=$1
    activate "$launcher"
    click 104 "$((164 + (index - 1) * 68))"
    sleep .25
    click 931 315
    for _ in {1..35}; do
        if [[ $(xdo getactivewindow) == "${players[index]}" ]]; then break; fi
        sleep .1
    done
    [[ $(xdo getactivewindow) == "${players[index]}" ]] || die 'Show stream selected the wrong player'
    activate "$launcher"
    click 1070 315
    for _ in {1..100}; do
        if ! xdo getwindowname "${players[index]}" &>/dev/null &&
            [[ $(events "$index" | tail -n 1) == 'CLIENT DISCONNECTED' ]]; then
            unset 'players[index]'
            return
        fi
        sleep .1
    done
    die "Mars $index did not disconnect"
}

setsid "$client_bin" >client.log 2>&1 &
client=$!
groups+=("$client")
launcher=$(wait_window Marslight)
xdo windowmove "$launcher" 8 72
activate "$launcher"
if [[ -n ${QA_MONITORS:-} ]]; then monitor_pair_all; fi
[[ $(grep -c '^paired = true$' "$config") == 4 ]]
for field in server_cert uuid; do
    [[ $(grep "^$field = " "$config" | sort -u | wc -l) == 4 ]] ||
        die "Expected four distinct values for $field"
done
# The saved host on first paint is Mars 4. Wait for discovery to finish
# before clicking the sidebar, which is intentionally disabled while busy.
for _ in {1..40}; do
    snap "$launcher" launcher.png
    if convert launcher.png -crop 150x48+272+532 +repage -resize 250% -colorspace Gray \
        -negate -threshold 60% png:- | tesseract stdin stdout --psm 7 2>/dev/null | grep -q Desktop; then
        break
    fi
    sleep .2
done
if [[ -n ${QA_MONITORS:-} ]]; then
    monitor_streams
elif [[ ${QA_BOARD:-0} == 1 ]]; then
    source "$here/linux-board.sh"
else
    # Use the same switch the user does, starting from the default profile.
    click 76 727
    sleep .35
    click 512 120
    sleep .35
    snap "$launcher" "$OUTPUT/main-window.png"
    click 1110 436
    for _ in {1..30}; do
        if grep -Fqx 'separate_windows = true' "$config"; then break; fi
        sleep .1
    done
    grep -Fqx 'separate_windows = true' "$config" || die 'Window mode was not saved'
    snap "$launcher" "$OUTPUT/separate-windows.png"
    click 1102 56
    sleep .35
    for i in 1 2 3 4; do launch "$i" launch; done
    live four 1 2 3 4
    if [[ -n ${QA_AUDIO_SOCKET:-} ]]; then
        pactl list short sink-inputs
        for i in 1 2 3 4; do
            pactl -s "unix:$qa/host-$i/audio.socket" list short sinks
        done
        if [[ ${QA_SPATIAL:-0} == 1 ]]; then
            mix_preferences Placed
            verify_mix windows fl,fr,rl,rr
            # Move diagonally so even on stereo both moved hosts change sides.
            place_player 1 4
            place_player 4 1
            verify_mix windows-swapped rr,fr,rl,fl
            place_player 1 1
            place_player 4 4
        fi
        verify_mix windows-restored fl,fr,rl,rr
        activate "${players[2]}"
        xdo mousemove --window "${players[2]}" 386 24 click 1
        sleep .2
        snap root "$OUTPUT/muted.png"
        verify_mix windows-muted fl,fr,rl,rr --muted 2
        xdo mousemove --window "${players[2]}" 386 24 click 1
        sleep .2
        verify_mix windows-unmuted fl,fr,rl,rr
        if [[ ${QA_SPATIAL:-0} == 1 ]]; then
            mix_preferences All
            verify_mix windows-off front,front,front,front
            mix_preferences Placed
        fi
    fi
    close_player 2
    live three 1 3 4
    launch 2 resume
    live resumed 1 2 3 4
    if [[ ${QA_SPATIAL:-0} == 1 ]]; then verify_mix windows-resumed fl,fr,rl,rr; fi
fi
activate "$launcher"
sleep .25
xdo key alt+F4
for _ in {1..110}; do
    kill -0 "$client" 2>/dev/null || break
    sleep .1
done
if kill -0 "$client" 2>/dev/null; then die 'Launcher did not exit'; fi
wait "$client"
for i in 1 2 3 4; do
    expected=$'/launch\nCLIENT CONNECTED\nCLIENT DISCONNECTED'
    if [[ $i == 2 && -z ${QA_MONITORS:-} ]]; then expected+=$'\n/resume\nCLIENT CONNECTED\nCLIENT DISCONNECTED'; fi
    for _ in {1..40}; do
        [[ $(events "$i") == "$expected" ]] && break
        sleep .1
    done
    [[ $(events "$i") == "$expected" ]] || die "Unexpected Mars $i launch or disconnect sequence"
    echo "Mars $i"
    events "$i"
done
if [[ -n ${QA_MONITORS:-} ]]; then
    echo "Verified monitor groups $QA_MONITORS and all four disconnects. Screenshots in $OUTPUT"
else
    echo "Verified four concurrent streams and independent resume. Screenshots in $OUTPUT"
fi
