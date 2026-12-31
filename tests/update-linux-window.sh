#!/usr/bin/env bash
# The AppImage updates itself while its window is open. tests/update-linux.sh
# starts this in a place where it reaches no other display, sound or network.
set -euo pipefail
# shellcheck source=tests/update-linux-common.sh
source "$(dirname "$0")/update-linux-common.sh"
private_place
open_display
offer "$new"/{update.toml,Marslight.AppImage}
serve

image="$qa/My apps/Marslight.AppImage"
install -Dm755 "$old/Marslight.AppImage" "$image"
is_new() { [[ $(digest "$image") == "$(digest "$new/Marslight.AppImage")" ]]; }
one_is_mounted() { [[ $(grep -c ' /tmp/\.mount_' /proc/self/mounts) == 1 ]]; }

# Nobody touches anything until the new version is in place.
open_window "$image"
! is_new || fail 'The AppImage was replaced before the window was there'
see "Marslight $next is ready." 40
is_new || fail 'The window says that the new version is ready, but the file is the old one'
passed 'the open window gets the new version ready by itself'
mv "$image" "$qa/elsewhere"
press 'Restart to update'
see 'Marslight was moved or deleted'
passed 'the window stays open if the file is not there any more'
mv "$qa/elsewhere" "$image"
press 'Try again'
see "Marslight was updated to $next." 30
within 10 'The old image is still mounted' one_is_mounted
passed 'a click opens the new version in the same process'
close_window

# The other choice: nothing happens before the click, and everything after it.
install -m755 "$old/Marslight.AppImage" "$image"
new_profile
echo 'updates = "notify"' > "$MARSLIGHT_CONFIG_DIR/config.toml"
open_window "$image"
see "Marslight $next is available." 40
! is_new || fail 'The AppImage was replaced although nobody chose Update'
press Update
see "Marslight was updated to $next." 60
is_new || fail 'The window says that it was updated, but the file is the old one'
passed 'with "Only tell me", one click does all of it'
close_window
open_window "$image"
sleep 2
! find_in_bar 'Marslight was updated' &> /dev/null || fail 'The window tells the same news twice'
close_window
passed 'the news is told once'
