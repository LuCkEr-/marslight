# At this window size every grid tile is 640 x 408, including its
# 48px controls. Use the same decoded-frame check as separate windows.
declare -a tile_x tile_y
grid() {
    local stage=$1 index pos=0
    shift
    for index in "$@"; do
        tile_x[index]=$((pos % 2 * 646))
        tile_y[index]=$((52 + pos / 2 * 414))
        if [[ $# == 3 && $pos == 2 ]]; then tile_x[index]=323; fi
        ((pos+=1))
    done
    live "$stage" "$@"
}
for i in 1 2 3 4; do
    launch "$i" launch
    sleep .45
    snap "$launcher" "$OUTPUT/board-$i.png"
    if [[ ${QA_POINTER:-0} == 1 && $i == 1 ]]; then pointer_first_stream; fi
    if (( i == 2 )); then
        if [[ ${QA_SPATIAL:-0} == 1 ]]; then
            # The automatic split is horizontal at 1180 x 760.
            choose_mix Placed 493 26
            verify_mix auto left,right
            # At the minimum supported width, Auto must change the speakers
            # at the same breakpoint as the video, without another click.
            xdo windowsize "$launcher" 920 760
            verify_mix narrow front,rear
            xdo windowsize "$launcher" 1180 760
            sleep .4
        fi
        click 905 26
        sleep .4
        snap "$launcher" "$OUTPUT/stacked.png"
        convert "$OUTPUT/stacked.png" -format '%[fx:p{411,210}.b>p{411,210}.r+0.2&&p{411,554}.r>p{411,554}.b+0.2]' info: |
            grep -q '^1' || die 'Stacked split did not show Mars 1 above Mars 2'
        if [[ ${QA_SPATIAL:-0} == 1 ]]; then verify_mix stacked front,rear; fi
        click 791 26
        sleep .4
        snap "$launcher" "$OUTPUT/side-by-side.png"
        convert "$OUTPUT/side-by-side.png" -format '%[fx:p{100,410}.b>p{100,410}.r+0.2&&p{688,410}.r>p{688,410}.b+0.2]' info: |
            grep -q '^1' || die 'Side by side split did not show both videos'
        if [[ ${QA_SPATIAL:-0} == 1 ]]; then verify_mix side-by-side left,right; fi
    fi
    if (( i == 3 )) && [[ ${QA_SPATIAL:-0} == 1 ]]; then
        verify_mix three fl,fr,rear
    fi
    if (( i != 4 )); then click 48 26; sleep .4; fi
done
# Open Preferences from the library while all four sessions are active.
# Window mode must stay locked until they disconnect.
click 48 26
sleep .4
click 76 727
sleep .35
click 512 120
sleep .35
click 1110 436
sleep .25
snap "$launcher" "$OUTPUT/locked.png"
grep -Fqx 'separate_windows = false' "$config" || die 'Changed window mode during playback'
click 1102 56
sleep .35
click 98 683
sleep .45
xdo windowmove "$launcher" 8 6
xdo windowsize "$launcher" 1286 874
sleep .5
grid four 1 2 3 4
if [[ ${QA_POINTER:-0} == 1 ]]; then
    pointer_grid
    pointer_fullscreen_grid
fi
if [[ ${QA_SPATIAL:-0} == 1 ]]; then verify_mix corners fl,fr,rl,rr; fi
# Swap non-adjacent tiles by dragging the computer name onto the destination.
drag_diagonal(){
    xdo mousemove --window "$launcher" 60 76 mousedown 1 sleep .15 \
        mousemove --window "$launcher" 102 76 sleep .2 \
        mousemove --window "$launcher" 741 491 sleep .3 mouseup 1
    sleep .4
}
drag_diagonal
snap "$launcher" "$OUTPUT/dragged.png"
grid drag 4 2 3 1
if [[ ${QA_POINTER:-0} == 1 ]]; then pointer_grid; fi
if [[ ${QA_SPATIAL:-0} == 1 ]]; then verify_mix dragged rr,fr,rl,fl; fi
drag_diagonal
if [[ ${QA_SPATIAL:-0} == 1 ]]; then verify_mix drag-restored fl,fr,rl,rr; fi
# Select Mars 1, move it one position, then enlarge it.
click 96 76
sleep .3
click 1120 26
sleep .4
snap "$launcher" "$OUTPUT/reordered.png"
grid order 2 1 3 4
click 1182 26
sleep .4
snap "$launcher" "$OUTPUT/expanded.png"
# The selected desktop is blue and fills the middle of the window.
convert "$OUTPUT/expanded.png" -format '%[fx:p{158,640}.b>p{158,640}.r+0.2]' info: | grep -q '^1' ||
    die 'Enlarge did not show Mars 1'
if [[ ${QA_SPATIAL:-0} == 1 ]]; then verify_mix enlarged fr,fl,rl,rr; fi
xdo key F11
sleep .6
snap "$launcher" "$OUTPUT/fullscreen.png"
# Sample outside the optional sound status banner on the upper left.
convert "$OUTPUT/fullscreen.png" -format '%[fx:p{1300,8}.b>p{1300,8}.r+0.2]' info: | grep -q '^1' ||
    die 'Focused stream did not occupy the full height'
xdo key F11
sleep .6
click 1182 26
sleep .4
grid restored 2 1 3 4
if [[ -n ${QA_AUDIO_SOCKET:-} ]]; then
    # Mars 2 moved to the upper left and Mars 1 to the upper right.
    verify_mix reordered fr,fl,rl,rr
    click 426 76
    sleep .4
    snap "$launcher" "$OUTPUT/muted.png"
    verify_mix muted fr,fl,rl,rr --muted 2
    click 426 76
    sleep .4
    verify_mix unmuted fr,fl,rl,rr
    if [[ ${QA_SPATIAL:-0} == 1 ]]; then
        choose_mix All 826 26
        verify_mix off front,front,front,front
        choose_mix Placed 902 26
    fi
fi
click 575 76
for _ in {1..100}; do
    [[ $(events 2 | tail -1) == 'CLIENT DISCONNECTED' ]] && break
    sleep .1
done
[[ $(events 2 | tail -1) == 'CLIENT DISCONNECTED' ]] || die 'Wrong tile disconnected'
grid three 1 3 4
click 48 26
sleep .5
xdo windowsize "$launcher" 1180 760
sleep .4
launch 2 resume
xdo windowsize "$launcher" 1286 874
sleep .5
grid resumed 1 3 4 2
if [[ ${QA_SPATIAL:-0} == 1 ]]; then verify_mix resumed fl,rr,fr,rl; fi
