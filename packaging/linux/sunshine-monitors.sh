#!/usr/bin/env bash
# Extra Sunshine instances for one to three additional Linux displays.
# Run as the desktop user. The stock Sunshine instance remains monitor 1.
set -euo pipefail
umask 077

usage() {
    cat <<'HELP'
  bash sunshine-monitors.sh list
  bash sunshine-monitors.sh configure [--name PC] [--base-port 48089] OUTPUT [OUTPUT ...]
  bash sunshine-monitors.sh start [2|3|4] [--sunshine /path/to/sunshine]
  bash sunshine-monitors.sh status [2|3|4]
  bash sunshine-monitors.sh stop [2|3|4]

Use the connected output names or numeric IDs in Sunshine's startup log.
List reads the latest detection block from the stock Sunshine log.
Start requires Sunshine v2026.516 or newer, iproute2 and curl. Run it in the
desktop session.
For example, configure DP-2 HDMI-A-1 assigns M2 and M3, in that order.
Keep the original display on M1. Each extra instance serves Desktop only.
Only M1 streams host audio to avoid playing the same sound multiple times.
M2 defaults to the stock HTTP port plus 100 and later ports step by 100.
With --base-port, keep M1 at M2 minus 100 for Monitors → Find and Open ready.
Only localhost can access each admin UI.
Open each PIN URL locally to set up its login and accept pairing requests.
Run stop before changing the display list. Reconfiguration replaces managed
configuration and keeps existing pairings, login credentials and host keys.

All commands accept --root DIRECTORY and --dry-run. The default root is
${XDG_CONFIG_HOME:-$HOME/.config}/marslight/sunshine-monitors.
HELP
}
die() { echo "sunshine-monitors: $*" >&2; exit 1; }
root="${XDG_CONFIG_HOME:-$HOME/.config}/marslight/sunshine-monitors"
stock="${XDG_CONFIG_HOME:-$HOME/.config}/sunshine"
binary=${SUNSHINE_BIN:-sunshine}
name=$(hostname -s)
base=
dry=0
args=()
while (($#)); do
    case $1 in
        -h|--help) usage; exit 0 ;;
        --dry-run) dry=1 ;;
        --root|--name|--base-port|--sunshine)
            [[ -n ${2:-} ]] || die "$1 requires a value"
            case $1 in
                --root) root=$2 ;;
                --name) name=$2 ;;
                --base-port) base=$2 ;;
                --sunshine) binary=$2 ;;
            esac
            shift ;;
        -*) die "Unknown option $1" ;;
        *) args+=("$1") ;;
    esac
    shift
done
action=${args[0]:-}
args=("${args[@]:1}")
displays() {
    [[ -r $stock/sunshine.log ]] || return 0
    awk '
        /Detecting displays/ {n=0}
        /Detected display: .* \(id: [0-9]+\) connected: (true|1)/ {
            sub(/^.*Detected display: /,"")
            names[++n]=$1; ids[n]=$3; sub(/\).*/,"",ids[n])
        }
        END {for(i=1;i<=n;i++) print names[i], ids[i]}
    ' "$stock/sunshine.log"
}
display_key() {
    local connector number
    while read -r connector number; do
        if [[ $1 == "$connector" || $1 == "$number" ]]; then echo "$connector"; return; fi
    done <<< "$available"
    if [[ -n $available && -n $1 ]]; then
        die "No connected output $1 in $stock/sunshine.log. Check list or refresh Sunshine's startup log."
    fi
    echo "$1"
}
case $action in
    list)
        available=$(displays)
        [[ -n $available ]] || die "No connected outputs in $stock/sunshine.log. Check Sunshine's startup log."
        printf '%s\n' "$available"
        exit 0 ;;
    configure)
        (( ${#args[@]} >= 1 && ${#args[@]} <= 3 )) || die "Choose one to three additional outputs"
        [[ $name =~ ^[[:alnum:]][[:alnum:]._\ -]*$ ]] || die "Invalid PC name"
        [[ -z $base || $base =~ ^[1-9][0-9]{3,4}$ ]] || die "Invalid first port"
        available=$(displays)
        original='' configured=''
        stock_port=47989
        if [[ -r $stock/sunshine.conf ]]; then
            original=$(sed -nE 's/^[[:space:]]*output_name[[:space:]]*=[[:space:]]*([^ #]+).*/\1/p' "$stock/sunshine.conf" | tail -1)
            configured=$(sed -nE 's/^[[:space:]]*port[[:space:]]*=[[:space:]]*([1-9][0-9]{3,4}).*/\1/p' "$stock/sunshine.conf" | tail -1)
            stock_port=${configured:-47989}
        fi
        base=${base:-$((stock_port + 100))}
        if [[ -n $configured ]] && ((base != stock_port + 100)); then
            echo "For Monitors → Find, M2 should use port $((stock_port + 100))." >&2
        fi
        original=$(display_key "$original")
        for i in "${!args[@]}"; do
            output=${args[i]}
            [[ $output =~ ^[[:alnum:]][[:alnum:]_.:-]*$ ]] || die "Invalid display ID $output"
            keys[i]=$(display_key "$output")
            [[ ${keys[i]} != "$original" ]] || die "Stock Sunshine already uses $output"
            for ((j=0; j<i; j++)); do
                [[ ${keys[i]} != "${keys[j]}" ]] || die "Repeated display ID $output"
            done
            port=$((base + 100 * i))
            (( port >= 1029 && port <= 65514 && (port < stock_port - 26 || port > stock_port + 26) )) ||
                die "Port family $port is out of range or overlaps stock Sunshine"
        done ;;
    start|stop|status)
        (( ${#args[@]} <= 1 )) && [[ ${args[0]:-2} =~ ^[234]$ ]] ||
            die "Select one managed monitor number between 2 and 4, or omit it for all" ;;
    *) usage >&2; exit 2 ;;
esac
root=$(realpath -m -- "$root")
[[ $root != *'#'* && ! $root =~ [[:cntrl:]] ]] || die "Invalid profile directory"
if [[ $action == configure && $dry == 0 ]]; then mkdir -p -- "$root"; fi
if [[ -d $root ]]; then
    [[ -O $root ]] || die "Choose a profile directory owned by the current user"
    exec 9<"$root"
    flock -n 9 || die "Another monitor operation is in progress"
fi

# The kernel start time prevents an old pid file from matching a reused PID.
# The parenthesized process name may itself contain spaces or parentheses.
start_time() {
    awk '{sub(/^.*\) /,""); print $20}' "/proc/$1/stat" 2>/dev/null
}
running() {
    local token
    [[ -f $dir/process ]] && read -r pid token < "$dir/process" &&
        [[ $pid =~ ^[1-9][0-9]+$ && -O /proc/$pid && $(readlink "/proc/$pid/cwd") == "$dir" ]] &&
        [[ -n $token && $(start_time "$pid") == "$token" ]] &&
        grep -Fxzq -- "$dir/sunshine.conf" "/proc/$pid/cmdline" 2>/dev/null
}
summary() {
    printf 'M%s  %s  output %s  port %s  https://localhost:%s/pin  %s\n' \
        "$slot" "$label" "$output" "$port" "$((port+1))" "$1"
}
profile() {
    cat <<EOF
sunshine_name = $label
output_name = $output
port = $port
address_family = ipv4
origin_web_ui_allowed = pc
upnp = disabled
system_tray = disabled
stream_audio = disabled
file_apps = $dir/apps.json
file_state = $dir/state.json
credentials_file = $dir/credentials.json
cert = $dir/host.crt
pkey = $dir/host.key
log_path = $dir/sunshine.log
EOF
}
if [[ $action == configure ]]; then
    for slot in 2 3 4; do
        dir="$root/M$slot"
        [[ ! -L $dir && ( ! -e $dir || ( -d $dir && -O $dir && -f $dir/.managed ) ) ]] ||
            die "Refusing to overwrite unmanaged directory $dir"
        if running; then die "Stop M$slot before reconfiguring"; fi
    done
    for i in "${!args[@]}"; do
        slot=$((i + 2))
        dir="$root/M$slot"
        output=${args[i]}
        label="$name [M$slot]"
        port=$((base + 100 * i))
        if ((dry)); then summary planned; profile; continue; fi
        mkdir -p "$dir"
        touch "$dir/.managed"
        profile > "$dir/sunshine.conf.new"
        mv -T "$dir/sunshine.conf.new" "$dir/sunshine.conf"
        printf '%s\n' '{"env":{},"apps":[{"name":"Desktop","image-path":"desktop.png"}]}' > "$dir/apps.json.new"
        mv -T "$dir/apps.json.new" "$dir/apps.json"
        summary configured
    done
    if ((!dry)); then
        echo "$slot" > "$root/last-slot.new"
        mv -T "$root/last-slot.new" "$root/last-slot"
    fi
    exit 0
fi

[[ -f $root/last-slot ]] || die 'Run configure first'
last=$(cat "$root/last-slot")
[[ $last =~ ^[234]$ && ${args[0]:-2} -le $last ]] || die 'Monitor is not configured'
if [[ $action == start && $dry == 0 ]]; then
    binary=$(type -P -- "$binary") || die 'Install Sunshine or pass --sunshine /path/to/sunshine'
    binary=$(realpath -- "$binary")
    command -v ss >/dev/null && command -v curl >/dev/null || die 'Install iproute2 and curl for startup checks'
    identities=()
fi
listening() {
    ss -ltnHp "sport = :$1" | grep -F "pid=$pid," >/dev/null
}
check_ports() {
    local protocol offset
    for protocol in tcp udp; do
        local ports=(-5 0 1 21)
        if [[ $protocol == udp ]]; then ports=(9 10 11 13 21); fi
        for offset in "${ports[@]}"; do
            [[ -z $(ss -H -ln --"$protocol" "sport = :$((port+offset))") ]] ||
                die "$protocol port $((port+offset)) is already in use"
        done
    done
}
verify_identity() {
    local response id seen
    response=$(curl -fsS --noproxy '*' --max-time 3 "http://127.0.0.1:$port/serverinfo") ||
        die "M$slot did not answer serverinfo"
    [[ $response == *"<hostname>$label</hostname>"* ]] || die "Unexpected host on port $port"
    id=$(sed -nE 's#.*<uniqueid>([^<]+)</uniqueid>.*#\1#p' <<< "$response")
    [[ -n $id ]] || die "Missing identity for M$slot"
    for seen in "${identities[@]}"; do
        [[ $id != "$seen" ]] || die "Duplicate Sunshine identity on M$slot"
    done
    identities+=("$id")
}
# Sunshine packages carry a file capability, which makes the kernel hide the
# working directory and sockets of the process from its owner. Versions from
# v2026.516 undo that at startup. An exiting process has no directory either.
hidden() {
    ! readlink "/proc/$pid/cwd" >/dev/null &&
        [[ $(awk '{sub(/^.*\) /,""); print $1}' "/proc/$pid/stat" 2>/dev/null) =~ ^[RSD]$ ]]
}
start() {
    if ((dry)); then summary "would start $binary $dir/sunshine.conf"; return; fi
    if running; then verify_identity; summary running; return; fi
    check_ports
    (
        exec 9<&-
        cd "$dir"
        export XDG_CONFIG_HOME="$dir/config" XDG_DATA_HOME="$dir/data"
        exec nohup "$binary" "$dir/sunshine.conf"
    ) </dev/null >"$dir/console.log" 2>&1 &
    pid=$!
    local hidden_checks=0
    echo "$pid $(start_time "$pid")" > "$dir/process"
    for _ in {1..150}; do
        kill -0 "$pid" 2>/dev/null || break
        if listening "$port" && listening "$((port + 1))"; then
            verify_identity
            summary running
            return
        fi
        if hidden && ((++hidden_checks == 20)); then
            die "Cannot manage this Sunshine because the system hides its process. Update to v2026.516 or newer."
        fi
        sleep .1
    done
    die "M$slot did not start. Check $dir/console.log and port family $port"
}
terminate() {
    kill -TERM "$pid"
    for _ in {1..100}; do
        if ! running; then return; fi
        sleep .1
    done
    echo "Sunshine did not stop. Check $dir/console.log" >&2
    return 1
}
stop() {
    if ! running; then summary stopped; return; fi
    if ((dry)); then summary "would stop PID $pid"; return; fi
    terminate
    summary stopped
}
rollback() {
    (($? != 0)) || return 0
    # These are children of this shell, so signal them without running(),
    # which cannot recognise a process that the kernel hides.
    local child
    for child in $(jobs -pr); do kill -TERM "$child" 2>/dev/null || true; done
    for _ in {1..100}; do
        [[ -n $(jobs -pr) ]] || return 0
        sleep .1
    done
    echo "Sunshine did not stop. End these processes yourself: $(jobs -pr | xargs)" >&2
}
if [[ $action == start && $dry == 0 ]]; then trap rollback EXIT; fi
for ((slot=${args[0]:-2}; slot<=${args[0]:-$last}; slot++)); do
    dir="$root/M$slot"
    [[ ! -L $dir && -O $dir && -f $dir/.managed && -f $dir/sunshine.conf ]] ||
        die "Missing managed profile M$slot"
    label=$(sed -n 's/^sunshine_name = //p' "$dir/sunshine.conf")
    output=$(sed -n 's/^output_name = //p' "$dir/sunshine.conf")
    port=$(sed -n 's/^port = //p' "$dir/sunshine.conf")
    [[ $port =~ ^[1-9][0-9]{3,4}$ ]] || die "Invalid port in $dir/sunshine.conf"
    case $action in
        start) start ;;
        stop) stop ;;
        status) if running; then summary running; else summary stopped; fi ;;
    esac
done
