#!/usr/bin/env bash
# Four streams on one PC, then two on each of two PCs. The shared harness
# supplies private X servers, network namespace, clock checks and cleanup.
set -euo pipefail
if [[ ${BASH_SOURCE[0]} == "$0" ]]; then
    here=$(cd "$(dirname "$0")" && pwd)
    dest=${OUTPUT:-$here/../target/linux-qa/monitors}
    if (($# == 0)); then set -- 4 2+2; fi
    for group in "$@"; do
        [[ $group == 4 || $group == 2+2 ]] || { echo 'Choose 4 or 2+2' >&2; exit 1; }
        QA_MONITORS=$group OUTPUT="$dest/$group" bash "$here/linux-multistream.sh"
    done
    exit 0
fi

monitor_setup() {
    [[ $remote_hosts == 0 ]] || die 'Run monitor grouping separately from input/audio tests'
    export NO_PROXY='*' no_proxy='*'
    QA_BOARD=1
    local helper="$here/../packaging/linux/sunshine-monitors.sh"
    case $QA_MONITORS in
        4)
            bash "$helper" configure --name 'Mars 1' --root "$qa/pc1" 1 2 3 ;;
        2+2)
            bash "$helper" configure --name 'Mars 1' --root "$qa/pc1" 1
            bash "$helper" configure --name 'Mars 2' --root "$qa/pc2" --base-port 48489 1 ;;
        *) die 'Choose 4 or 2+2 for the monitor test' ;;
    esac
}

# Each display has its own Xvfb server, so output 0 is the only connected
# output on each. Keep the helper's actual ports, identity and Desktop files.
monitor_profile() {
    local index=$1 pc=1 slot=$1 base=47989
    if [[ $QA_MONITORS == 2+2 && $index -gt 2 ]]; then
        pc=2
        slot=$((index - 2))
        base=48389
    fi
    address="127.0.0.$pc"
    port=$((base + 100 * (slot - 1)))
    if ((slot == 1)); then
        sed -i -e "s/^sunshine_name = .*/sunshine_name = Mars $pc/" \
            -e "s/^bind_address = .*/bind_address = $address/" \
            -e "s/^port = .*/port = $port/" "$host/sunshine.conf"
    else
        ln -s "$qa/pc$pc/M$slot/sunshine.log" "$host/stream.log"
        host="$qa/pc$pc/M$slot"
        grep -Fxq "port = $port" "$host/sunshine.conf"
        grep -Fxq "output_name = $((slot-1))" "$host/sunshine.conf"
        sed -i 's/^output_name = .*/output_name = 0/' "$host/sunshine.conf"
        cat >> "$host/sunshine.conf" <<EOF
bind_address = $address
capture = x11
encoder = software
sw_preset = ultrafast
keyboard = disabled
mouse = disabled
controller = disabled
min_log_level = 0
EOF
    fi
    monitor_endpoints[index]="$address:$port"
    if ((port == 47989)); then monitor_endpoints[index]=$address; fi
    monitor_pins[index]="$host/pin"
}

monitor_pair_all() {
    local index endpoint tries pin scale y method
    for index in 1 2 3 4; do
        endpoint=${monitor_endpoints[index]}
        if [[ $QA_MONITORS == 4 && $index -gt 1 ]]; then
            # M3 and M4 are intentionally found from a secondary monitor.
            # Its own port must not become the base of a new monitor group.
            method='Monitors → Find'
            click 1015 279
            sleep .45
            snap "$launcher" "$OUTPUT/find-$index.png"
            click 1085 "$((255 + 93 * (index - 2)))"
        else
            method='Add computer'
            # Discovery is isolated in this namespace. Each new row adds 68 px.
            y=$((153 + 68 * (index - 1)))
            for tries in {1..25}; do
                click 94 "$y"
                sleep .2
                if import -window "$launcher" -crop 505x120+254+42 png:- |
                    convert - +repage -resize 180% -colorspace Gray -negate -threshold 60% png:- |
                    tesseract stdin stdout --psm 6 2>/dev/null | grep -qi 'Add computer'; then break; fi
            done
            xdo type --delay 35 "$endpoint"
            xdo key Return
        fi
        for tries in {1..60}; do
            if grep -Fqx "last_host = \"$endpoint\"" "$config"; then break; fi
            sleep .1
        done
        grep -Fqx "last_host = \"$endpoint\"" "$config" || die "Could not add $endpoint"
        sleep .3
        click 348 369
        for scale in 250 200 300 175 225 275; do
            sleep .25
            pin=$(import -window "$launcher" -crop 287x86+266+261 png:- |
                convert - +repage -resize "$scale%" -colorspace Gray -negate -threshold 60% png:- |
                tesseract stdin stdout --psm 7 -c tessedit_char_whitelist=0123456789 2>/dev/null)
            if [[ $pin =~ ^[0-9]{4}$ ]]; then break; fi
        done
        [[ $pin =~ ^[0-9]{4}$ ]] || die "Could not read the PIN for $endpoint"
        # A failed Sunshine process must not block opening a FIFO forever.
        exec 8<>"${monitor_pins[index]}"
        printf '%s\n' "$pin" >&8
        exec 8>&-
        unset pin
        for tries in {1..70}; do
            if [[ $(grep -c '^paired = true$' "$config") == "$index" ]]; then break; fi
            sleep .1
        done
        [[ $(grep -c '^paired = true$' "$config") == "$index" ]] || die "Pairing failed for $endpoint"
        echo "Paired $endpoint through $method"
        sleep .35
    done
}

monitor_open() {
    local first=$1 last=$2 index tries
    click 104 "$((164 + (first - 1) * 68))"
    for tries in {1..40}; do
        if grep -Fqx "last_host = \"${monitor_endpoints[first]}\"" "$config"; then break; fi
        sleep .1
    done
    grep -Fqx "last_host = \"${monitor_endpoints[first]}\"" "$config" || die "Could not select PC at row $first"
    sleep .45
    snap "$launcher" "$OUTPUT/library-$first.png"
    click 1015 279
    sleep .6
    snap "$launcher" "$OUTPUT/monitors-$first.png"
    click 1065 52
    for ((index=first; index<=last; index++)); do
        for tries in {1..120}; do
            if [[ $(events "$index" | tail -1) == 'CLIENT CONNECTED' ]]; then break; fi
            sleep .1
        done
        [[ $(events "$index" | tail -1) == 'CLIENT CONNECTED' ]] || die "Monitor endpoint $index did not connect"
    done
    sleep .5
    snap "$launcher" "$OUTPUT/group-$first.png"
}

monitor_streams() {
    if [[ $QA_MONITORS == 4 ]]; then
        monitor_open 1 4
    else
        monitor_open 1 2
        [[ -z $(events 3) && -z $(events 4) ]] || die 'Opened monitors belonging to another PC'
        click 48 26
        sleep .5
        monitor_open 3 4
    fi
    xdo windowmove "$launcher" 8 6
    xdo windowsize "$launcher" 1286 874
    sleep .5
    local -a tile_x=(0 0 646 0 646) tile_y=(0 52 52 466 466)
    live monitors 1 2 3 4
}
