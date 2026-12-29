#!/usr/bin/env bash
# Windows, clipboard, keyboard, pointer capture and screen saver against a real X server.
# The tests type, move the pointer and click, so they only run on a private Xvfb. The main
# window among them reads a profile, so it gets an empty one.
set -euo pipefail
cd "$(dirname "$0")/.."
export MARSLIGHT_PRIVATE_X11=1
MARSLIGHT_CONFIG_DIR=$(mktemp -d)
export MARSLIGHT_CONFIG_DIR
trap 'rm -rf "$MARSLIGHT_CONFIG_DIR"' EXIT
# A stream opens the sound output before there is anything to play. No test may
# reach a real one.
export PULSE_SERVER="unix:$MARSLIGHT_CONFIG_DIR/none" ALSA_CONFIG_PATH=/dev/null
# It also asks the desktop to keep the display on. The test of that starts a
# session bus of its own, which needs dbus-daemon.
export DBUS_SESSION_BUS_ADDRESS="unix:path=$MARSLIGHT_CONFIG_DIR/none"
export DBUS_SYSTEM_BUS_ADDRESS="$DBUS_SESSION_BUS_ADDRESS"
# GPUI prefers Wayland where a desktop offers both.
unset WAYLAND_DISPLAY
# Without -noreset the server restarts whenever a test closes the last
# connection, and drops the next test while it does. One test at a time, because
# the window of another one could cover the place of a click.
xvfb-run --auto-servernum --server-args='-screen 0 1280x800x24 -noreset' \
    cargo test --locked --lib --bin marslight --test x11_click_order --test x11_clipboard \
    --test x11_close --test x11_first_frame --test x11_keyboard --test x11_pointer_window \
    x11_ -- --ignored --test-threads=1
