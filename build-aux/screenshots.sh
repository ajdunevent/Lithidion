#!/bin/sh
# Renders docs/screenshots from sample data, in a headless Weston so the window has its shadow.
# Needs weston, dbus-run-session, and the build dependencies; the notification app icons are
# taken from the theme, so missing ones show as the generic icon.
set -eu
cd "$(dirname "$0")/.."
out="$PWD/docs/screenshots"
mkdir -p "$out"
runtime=$(mktemp -d)
chmod 700 "$runtime"
export XDG_RUNTIME_DIR="$runtime"
weston --backend=headless --socket=lithidion-shots --width=1200 --height=1000 --idle-time=0 >"$runtime/weston.log" 2>&1 &
weston=$!
trap 'kill $weston 2>/dev/null; rm -rf "$runtime"' EXIT
for _ in $(seq 50); do [ -S "$runtime/lithidion-shots" ] && break; sleep 0.1; done
WAYLAND_DISPLAY=lithidion-shots GDK_BACKEND=wayland LITHIDION_SCREENSHOTS="$out" \
    dbus-run-session -- cargo test -p lithidion -- --ignored --exact ui::readme_shots::screenshots
