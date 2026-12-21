#!/usr/bin/env bash
# Build a local Launch Services bundle with a stable application identifier.
set -euo pipefail

if [[ $(uname -s) != Darwin ]]; then
    echo 'Run this script on macOS.' >&2
    exit 1
fi

cd "$(dirname "$0")/.."
profile=${SNAPCTL_BUILD_PROFILE:-dev}
build_dir=debug
if [[ $profile == release ]]; then
    build_dir=release
fi
app=${1:-${CARGO_TARGET_DIR:-target}/$build_dir/Snapctl.app}
if [[ $app != *.app ]]; then
    echo 'Pass the path for a development .app bundle.' >&2
    exit 1
fi
messages=$(mktemp)
trap 'rm -f "$messages"' EXIT
cargo build --locked --profile "$profile" -p snapctl-desktop --message-format=json-render-diagnostics > "$messages"
{
    IFS= read -r desktop
    IFS= read -r bridge
} < <(python3 - "$messages" <<'PY'
import json
from pathlib import Path
import sys

desktop = bridge = None
for line in Path(sys.argv[1]).read_text().splitlines():
    item = json.loads(line)
    if item["reason"] == "compiler-artifact" and item.get("executable"):
        if item["target"]["name"] == "snapctl-desktop":
            desktop = item["executable"]
    if item["reason"] == "build-script-executed" and "/crates/capture#" in item["package_id"]:
        bridge = Path(item["out_dir"]) / "snapctl-sck"
if not desktop or not bridge or not bridge.is_file():
    sys.exit("Snapctl desktop or ScreenCaptureKit helper not found in Cargo output")
print(desktop)
print(bridge)
PY
)

mkdir -p "$app/Contents/MacOS"
install -m 644 crates/desktop/native/Info.plist "$app/Contents/Info.plist"
install -m 755 "$desktop" "$app/Contents/MacOS/snapctl-desktop"
install -m 755 "$bridge" "$app/Contents/MacOS/snapctl-sck"
identity=${SNAPCTL_SIGN_IDENTITY:--}
codesign --force --sign "$identity" --identifier io.github.s4njee.snapctl.capture "$app/Contents/MacOS/snapctl-sck"
codesign --force --sign "$identity" "$app"
printf '%s\n' "$app"
