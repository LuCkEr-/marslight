# Sourced by linux-multistream.sh with QA_POINTER=1. The four isolated
# Sunshine processes log received packets before the disabled mouse backend.
# Read only the packet type and coordinates, never the rest of the host log.
pointer_packets() {
    tail -c "+$(($2 + 1))" "$qa/host-$1/stream.log" | awk -F '[][]' '
        /--begin absolute mouse move packet--/ { abs_move=1; x=y=w=h=""; next }
        abs_move && /^x +\[/      { x=$2 }
        abs_move && /^y +\[/      { y=$2 }
        abs_move && /^width +\[/  { w=$2 }
        abs_move && /^height +\[/ { h=$2 }
        /--end absolute mouse move packet--/ { print x,y,w,h; abs_move=0 }
        /--end relative mouse move packet--/ { print "relative" }
        /--end mouse button packet--/ { print "button" }
    '
}

# Check both a click (including the position before the first button) and
# a later, unclicked move. A visible cursor must align at either setting.
pointer_probe() {
    local host=$1 x=$2 y=$3 want_x=$4 want_y=$5 action=$6
    local idx packets position px py w h
    local -a offsets
    for idx in 1 2 3 4; do
        offsets[idx]=$(stat -c %s "$qa/host-$idx/stream.log")
    done
    if [[ $action == click ]]; then
        click "$x" "$y"
    else
        [[ $(xdo getactivewindow) == "$launcher" ]] || die 'Launcher lost focus'
        xdo mousemove --window "$launcher" "$x" "$y"
    fi
    for _ in {1..40}; do
        packets=$(pointer_packets "$host" "${offsets[host]}")
        if [[ $action == click ]]; then
            [[ $packets == *button*button* ]] && break
        elif [[ -n $packets ]]; then break; fi
        sleep .05
    done
    # A motion can precede the explicit positioning packet on button down.
    # It is the last position before the first button that determines the hit.
    position=${packets%%$'\n'button*}
    position=${position##*$'\n'}
    # Moonlight sends the inclusive maximum, one less than the frame size.
    read -r px py w h <<< "$position"
    if [[ $w != 639 || $h != 359 || $packets == *relative* ]] ||
        (( px < want_x-1 || px > want_x+1 || py < want_y-1 || py > want_y+1 )); then
        die "Mars $host $action at ($x,$y) expected ($want_x,$want_y) in 640x360, received [${packets:-nothing}]"
    fi
    if [[ $action == click && $packets != *button*button* ]]; then
        die "Mars $host did not receive a complete click"
    fi
    for idx in 1 2 3 4; do
        [[ $idx == "$host" || -z $(pointer_packets "$idx" "${offsets[idx]}") ]] ||
            die "Mars $idx received input intended for Mars $host"
    done
    echo "Mars $host $action ($x,$y) received ($px,$py)"
}

pointer_first_stream() {
    local picture
    xdo key F11
    for _ in {1..30}; do
        snap "$launcher" "$OUTPUT/pointer-4k.png"
        # Fullscreen also hides the output-device notice on a mixerless client.
        picture=$(convert "$OUTPUT/pointer-4k.png" -format '%wx%h %[fx:p{110,20}.b>p{110,20}.r+0.2]' info:)
        if [[ $picture == '3840x2160 1' ]]; then break; fi
        sleep .15
    done
    [[ $picture == '3840x2160 1' ]] || die 'Expected Mars 1 to fill the 4K fullscreen player'
    pointer_probe 1 480 270 80 45 click
    pointer_probe 1 3360 1890 560 315 move
    xdo key F11
    sleep .5
    # 1180x760 window, 52px board heading, 48px controls and a centered
    # 16:9 picture in the remaining 1180x660 area.
    pointer_probe 1 590 430 320 180 click
    pointer_probe 1 150 678 80 315 move
}

pointer_grid() {
    local index left top
    # Run once, before the diagonal swap changes the host order.
    if (( tile_x[1] == 0 && tile_y[1] == 52 )); then pointer_diagnostics; fi
    for index in 1 2 3 4; do
        left=${tile_x[index]}
        top=${tile_y[index]}
        click "$((left + 60))" "$((top + 24))"
        sleep .25
        pointer_probe "$index" "$((left+80))" "$((top+48+45))" 80 45 click
        pointer_probe "$index" "$((left+560))" "$((top+48+315))" 560 315 move
    done
}

pointer_diagnostics() {
    local mode text compact=
    pointer_grid_picture diagnostics-before diagnostics-off
    click 467 76
    xdo mousemove --window "$launcher" 700 25
    # Read the compact layout at 640x360. Sparse text segmentation handles
    # the columns, whereas block mode handles adjacent headings and values.
    for mode in 6 11 6 11; do
        pointer_grid_picture diagnostics-on diagnostics-on
        text=$(convert "$OUTPUT/pointer-diagnostics-on.png" -crop 624x164+8+288 +repage \
            -resize 300% -colorspace Gray -negate -threshold 60% png:- |
            tesseract stdin stdout --psm "$mode" 2>/dev/null)
        compact+=$(tr -cd '[:alnum:]' <<< "$text" | tr '[:upper:]' '[:lower:]')
        if [[ $compact == *streamdiagnostics* && $compact == *network* &&
              $compact == *decode* && $compact == *playback* && $compact == *fps* &&
              ( ${QA_EXPECT_VAAPI:-0} != 1 || $compact == *decodervaapi* ) ]]; then
            echo 'Verified compact stream diagnostics on Mars 1 only'
            click 467 76
            xdo mousemove --window "$launcher" 700 25
            pointer_grid_picture diagnostics-off diagnostics-off
            return
        fi
        sleep .25
    done
    die "Could not read the compact stream diagnostics: $text"
}

# The private desktops have solid backgrounds behind their centered clocks.
# Read the actual pixels on both sides of each seam and under each potential
# overlay. A one-pixel focus line or a status banner must fail fullscreen.
pointer_grid_picture() {
    local file="$OUTPUT/pointer-$1.png" result
    for _ in {1..16}; do
        snap "$launcher" "$file"
        if result=$(python3 - "$file" "$2" "${colors[@]:1}" <<'PY'
import subprocess
import sys

file, mode, *colors = sys.argv[1:]
full = mode == "fullscreen"
width, height = (3840, 2160) if full else (1286, 874)
size = subprocess.check_output(["identify", "-format", "%wx%h", file]).decode()
if size != f"{width}x{height}":
    print(f"unexpected geometry {size}")
    sys.exit(1)
rgb = subprocess.check_output(["convert", file, "-depth", "8", "rgb:-"])
if len(colors) != 4 or len(rgb) != 3 * width * height:
    sys.exit("Expected four host colors and a complete RGB screenshot")
for index, color in enumerate(colors):
    left = index % 2 * (1920 if full else 646)
    top = index // 2 * (1080 if full else 414) + (0 if full else 52)
    expected = bytes.fromhex(color[1:])
    if full:
        probes = [(x, y, True) for x in (0, 1919) for y in (0, 1079)]
        probes += [(110, 20, True), (48, 76, True), (100, 1050, True)]
    else:
        # Header, per-tile toolbar and video after leaving fullscreen.
        probes = [(110, 20, False), (60, 170, True)]
        if index < 2:
            probes.append((110, -30, False))
        # The lower strip is below the changing host clock and away from
        # the host cursor. Only Mars 1 should be covered during this check.
        if mode in ("diagnostics-on", "diagnostics-off"):
            uncovered = mode != "diagnostics-on" or index != 0
            probes += [(x, y, uncovered) for x, y in ((35, 325), (97, 354), (180, 378))]
    for x, y, video in probes:
        offset = ((top + y) * width + left + x) * 3
        pixel = rgb[offset:offset+3]
        match = sum((a - b) ** 2 for a, b in zip(pixel, expected)) < 40**2
        if match != video:
            print(f"Mars {index+1} at ({left+x},{top+y}) saw #{pixel.hex()} in {mode}")
            sys.exit(1)
PY
        ); then return; fi
        sleep .1
    done
    die "$1 failed: $result"
}

pointer_fullscreen_grid() {
    local index left top other
    local -a offsets
    pointer_grid_picture before-f11 windowed
    # Enter via the header button. Keyboard focus must return to the player
    # when that button disappears.
    click 1258 26
    pointer_grid_picture four-4k fullscreen
    # pointer_grid leaves 4 focused. Each first click now changes the host.
    # Wait for the next movement to reach Sunshine before checking that the
    # focus click never reached any host as a button press.
    for index in 1 2 3 4; do
        left=$(( (index-1)%2 * 1920 ))
        top=$(( (index-1)/2 * 1080 ))
        for other in 1 2 3 4; do
            offsets[other]=$(stat -c %s "$qa/host-$other/stream.log")
        done
        click "$((left+960))" "$((top+540))"
        pointer_probe "$index" "$((left+240))" "$((top+135))" 80 45 move
        for other in 1 2 3 4; do
            [[ $(pointer_packets "$other" "${offsets[other]}") != *button* ]] ||
                die "Selecting Mars $index clicked through to Mars $other"
        done
        pointer_probe "$index" "$((left+1680))" "$((top+945))" 560 315 click
        # F11 must exit from every tile, including the three that didn't
        # have keyboard focus when fullscreen started.
        xdo key F11
        pointer_grid_picture "restored-$index" windowed
        if (( index < 4 )); then
            xdo key F11
            pointer_grid_picture "reentered-$index" fullscreen
        fi
    done
}
