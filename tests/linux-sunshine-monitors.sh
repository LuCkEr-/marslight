#!/usr/bin/env bash
# Profile generation only. No Sunshine instance, display or listening socket required.
set -euo pipefail
repo=$(cd "$(dirname "$0")/.." && pwd)
script="$repo/packaging/linux/sunshine-monitors.sh"
qa=$(mktemp -d)
trap 'rm -rf -- "$qa"' EXIT
export HOME="$qa/home" XDG_CONFIG_HOME="$qa/private config"
root="$XDG_CONFIG_HOME/marslight/sunshine-monitors"
stock="$XDG_CONFIG_HOME/sunshine"
mkdir -p "$stock"
echo untouched > "$stock/sunshine.conf"
run() { bash "$script" "$@"; }
reject() {
    if run "$@" >"$qa/error" 2>&1; then
        echo "Unexpected success for $*" >&2
        exit 1
    fi
}

run configure --dry-run --name Atlas DP-1 HDMI-A-2 3 > "$qa/plan"
[[ ! -e $root ]]
grep -Fq 'Atlas [M2]' "$qa/plan"
grep -Fq 'https://localhost:48290/pin' "$qa/plan"
reject configure
reject configure 1 2 3 4
reject configure DP-1 DP-1
reject configure --name $'Host\nupnp = enabled' DP-1
reject configure $'DP-1\nupnp = enabled'
reject configure --base-port 47989 DP-2
reject configure --base-port 65490 1 2
[[ ! -e $root ]]

cat > "$stock/sunshine.log" <<'LOG'
Info: Detecting displays
Info: Detected display: DP-5 (id: 5) connected: true
Info: Detecting displays
Info: Detected display: DP-1 (id: 1) connected: true
Info: Detected display: HDMI-A-2 (id: 2) connected: true
Info: Detected display: DP-3 (id: 3) connected: true
Info: Detected display: DP-4 (id: 4) connected: false
LOG
run list > "$qa/screens"
grep -Fq 'DP-1' "$qa/screens"
grep -Fq 'HDMI-A-2' "$qa/screens"
[[ $(wc -l < "$qa/screens") == 3 ]]
printf '%s\n' 'port = 51089' 'output_name = 1' > "$stock/sunshine.conf"
run configure --dry-run 2 | grep -Fx 'port = 51189' >/dev/null
reject configure --base-port 51100 2
reject configure 1
reject configure DP-1
reject configure 2 HDMI-A-2
reject configure DP-4
reject configure 7
echo untouched > "$stock/sunshine.conf"
mv "$stock/sunshine.log" "$qa/old.log"

run configure --name 'Studio PC' DP-1 HDMI-A-2 3
outputs=('' '' DP-1 HDMI-A-2 3)
for slot in 2 3 4; do
    dir="$root/M$slot"
    conf="$dir/sunshine.conf"
    [[ $(stat -c %a "$dir") == 700 && $(stat -c %a "$conf") == 600 ]]
    grep -Fxq "output_name = ${outputs[slot]}" "$conf"
    grep -Fxq "sunshine_name = Studio PC [M$slot]" "$conf"
    grep -Fxq "port = $((47989 + (slot - 1) * 100))" "$conf"
    grep -Fxq 'origin_web_ui_allowed = pc' "$conf"
    grep -Fxq 'upnp = disabled' "$conf"
    grep -Fxq 'stream_audio = disabled' "$conf"
    grep -Fxq "file_state = $dir/state.json" "$conf"
    grep -Fxq "credentials_file = $dir/credentials.json" "$conf"
    grep -Fxq "file_apps = $dir/apps.json" "$conf"
    grep -Fxq "cert = $dir/host.crt" "$conf"
    grep -Fxq "pkey = $dir/host.key" "$conf"
    grep -Fxq "log_path = $dir/sunshine.log" "$conf"
    python3 - "$dir/apps.json" <<'PY'
import json, sys
with open(sys.argv[1]) as file:
    assert json.load(file) == {"env": {}, "apps": [{"name": "Desktop", "image-path": "desktop.png"}]}
PY
    [[ ! -e $dir/state.json && ! -e $dir/credentials.json ]]
    for file in state.json credentials.json host.crt host.key; do
        echo "preserve-$slot" > "$dir/$file"
    done
done
run --dry-run start > "$qa/start"
grep -Fq "$root/M3/sunshine.conf" "$qa/start"
run status 2 > "$qa/status"
grep -Fq 'https://localhost:48090/pin' "$qa/status"
[[ $(wc -l < "$qa/status") == 1 ]]
reject start --dry-run 1
reject start --dry-run 5
reject configure DP-3 '#'
grep -Fxq 'output_name = DP-1' "$root/M2/sunshine.conf"
run configure --base-port 51000 0
run status > "$qa/status"
grep -Fq 'https://localhost:51001/pin' "$qa/status"
[[ $(wc -l < "$qa/status") == 1 ]]
reject start --dry-run 3
for slot in 2 3 4; do
    for file in state.json credentials.json host.crt host.key; do
        grep -Fxq "preserve-$slot" "$root/M$slot/$file"
    done
done
run stop
run stop
[[ $(cat "$stock/sunshine.conf") == untouched ]]

# A process double records its environment and sleeps. No display, sockets
# or real Sunshine credentials are involved in this lifecycle test.
mkdir "$qa/bin"
cat > "$qa/bin/sunshine" <<'STUB'
#!/usr/bin/env bash
set -eu
[[ $1 == "$PWD/sunshine.conf" ]]
[[ $XDG_CONFIG_HOME == "$PWD/config" && $XDG_DATA_HOME == "$PWD/data" ]]
echo "$$" > "$PWD/test-pid"
trap 'exit 0' TERM
for _ in {1..100}; do sleep .1; done
STUB
cat > "$qa/bin/ss" <<'STUB'
#!/usr/bin/env bash
set -eu
if [[ $1 != -ltnHp ]]; then
    [[ ${!#} != "sport = :${TEST_OCCUPIED_PORT:-none}" ]] || echo occupied
    exit 0
fi
case $2 in
    'sport = :51000'|'sport = :51001') slot=2 ;;
    'sport = :51100'|'sport = :51101') slot=3 ;;
    *) exit 1 ;;
esac
pid=$(cat "$XDG_CONFIG_HOME/marslight/sunshine-monitors/M$slot/test-pid" 2>/dev/null) || exit 0
readlink "/proc/$pid/cwd" >/dev/null || exit 0
echo "pid=$pid,fd=0"
STUB
cat > "$qa/bin/curl" <<'STUB'
#!/usr/bin/env bash
set -eu
case ${!#} in
    http://127.0.0.1:51000/serverinfo) slot=2 ;;
    http://127.0.0.1:51100/serverinfo) slot=3 ;;
    *) exit 1 ;;
esac
echo "<root><hostname>$(hostname -s) [M$slot]</hostname><uniqueid>same-id</uniqueid></root>"
STUB
chmod +x "$qa/bin/"*
export PATH="$qa/bin:$PATH" SUNSHINE_BIN="$qa/bin/sunshine"
run start
started=$(cat "$root/M2/test-pid")
run status | grep -q ' running$'
run start
[[ $(cat "$root/M2/test-pid") == "$started" ]]
reject configure 1
run --dry-run stop | grep -q "would stop PID $started"
run stop
run status | grep -q ' stopped$'
run stop
run configure --base-port 51000 1 2
TEST_OCCUPIED_PORT=51010 reject start
grep -q '51010' "$qa/error"
reject start
grep -qi 'duplicate' "$qa/error"
[[ $(run status | grep -c ' stopped$') == 2 ]]

# Sunshine packages carry a file capability, and versions before v2026.516 keep
# it. The kernel then hides the details that the helper identifies instances by.
cat > "$qa/bin/hidden-sunshine" <<'STUB'
#!/usr/bin/env python3
import ctypes, os, time
PR_SET_DUMPABLE = 4
assert ctypes.CDLL(None).prctl(PR_SET_DUMPABLE, 0) == 0
with open("test-pid", "w") as file:
    file.write(str(os.getpid()))
time.sleep(30)
STUB
chmod +x "$qa/bin/hidden-sunshine"
rm -f "$root/M2/test-pid"
SUNSHINE_BIN="$qa/bin/hidden-sunshine" reject start 2
hidden=$(cat "$root/M2/test-pid")
if [[ -e /proc/$hidden ]]; then
    kill "$hidden"
    echo 'A failed start left Sunshine running' >&2
    exit 1
fi
grep -Fq 'v2026.516' "$qa/error"

mkdir "$qa/unmanaged"
ln -s "$stock" "$qa/unmanaged/M2"
reject configure --root "$qa/unmanaged" 1
[[ $(cat "$stock/sunshine.conf") == untouched ]]
echo 'Sunshine monitor profile tests passed'
