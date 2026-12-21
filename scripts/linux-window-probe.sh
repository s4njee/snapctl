#!/usr/bin/env bash
# Record only the moving calibration window created here, via X11 or XWayland.
set -euo pipefail
: "${DISPLAY:?Run from an X11 or XWayland desktop}"
output=${1:?Pass a new output .mkv path}
shift
profile=${SNAPCTL_PROBE_PROFILE:-dev}
build_dir=$profile
[[ $profile != dev ]] || build_dir=debug
if [[ ${SNAPCTL_PROBE_BUILT:-0} != 1 ]]; then
    cargo build --locked --profile "$profile" -p snapctl-capture --example probe
fi
title="Snapctl target $$"
fixture_size=${SNAPCTL_FIXTURE_SIZE:-640x360}
fixture_fps=${SNAPCTL_FIXTURE_FPS:-30}
[[ $fixture_size =~ ^[0-9]+x[0-9]+$ && $fixture_fps =~ ^[0-9]+$ ]] || {
    echo 'Invalid fixture dimensions or frame rate.' >&2
    exit 1
}
SDL_VIDEODRIVER=x11 ffplay -v error -nostats -an -left 0 -top 0 -window_title "$title" -f lavfi "testsrc2=size=$fixture_size:rate=$fixture_fps" &
player=$!
trap 'kill "$player" 2>/dev/null || true; wait "$player" 2>/dev/null || true' EXIT
xid=$(timeout 10 xdotool search --sync --onlyvisible --limit 1 --name "^$title$")
test "$xid" -gt 0
test "$(xdotool getwindowpid "$xid")" = "$player"
target/debug/examples/probe "$output" --xid "$xid" "$@"
ffprobe -v error -count_frames -show_entries stream=codec_name,width,height,nb_read_frames:format=duration "$output"
