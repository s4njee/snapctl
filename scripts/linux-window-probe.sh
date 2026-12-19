#!/usr/bin/env bash
# Record only the moving calibration window created here, via X11 or XWayland.
set -euo pipefail
: "${DISPLAY:?Run from an X11 or XWayland desktop}"
output=${1:?Pass a new output .mkv path}
shift
cargo build --locked -p snapctl-capture --example probe
title="Snapctl target $$"
SDL_VIDEODRIVER=x11 ffplay -v error -nostats -an -window_title "$title" -f lavfi 'testsrc2=size=640x360:rate=30' &
player=$!
trap 'kill "$player" 2>/dev/null || true; wait "$player" 2>/dev/null || true' EXIT
xid=$(timeout 10 xdotool search --sync --onlyvisible --limit 1 --name "^$title$")
test "$xid" -gt 0
test "$(xdotool getwindowpid "$xid")" = "$player"
target/debug/examples/probe "$output" --xid "$xid" "$@"
ffprobe -v error -count_frames -show_entries stream=codec_name,width,height,nb_read_frames:format=duration "$output"
