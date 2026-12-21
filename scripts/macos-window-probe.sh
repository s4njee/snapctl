#!/usr/bin/env bash
# Run from the checkout on the logged-in Mac. Keep the clip and diagnostics local.
set -euo pipefail
umask 077

output=${1:?Pass a new output .mov path}
shift
if [[ $(uname -s) != Darwin || $(uname -m) != arm64 ]]; then
    printf '%s\n' 'Run this probe on an Apple Silicon Mac.' >&2
    exit 1
fi
if [[ $(stat -f %Su /dev/console) != "$(id -un)" ]]; then
    printf '%s\n' 'Run as the user logged into the Mac desktop.' >&2
    exit 1
fi
command -v ffprobe >/dev/null
profile=${SNAPCTL_PROBE_PROFILE:-dev}
build_dir=$profile
[[ $profile != dev ]] || build_dir=debug
if [[ ${SNAPCTL_PROBE_BUILT:-0} != 1 ]]; then
    cargo build --locked --profile "$profile" -p snapctl-capture --example probe
fi
caffeinate -di "${CARGO_TARGET_DIR:-target}/$build_dir/examples/probe" "$output" --fixture "$@"
ffprobe -v error -count_frames \
    -show_entries stream=codec_name,width,height,nb_read_frames,duration "$output"
