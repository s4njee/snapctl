#!/usr/bin/env bash
# Build an arm64 release bundle. The local mode uses ad-hoc signing.
set -euo pipefail

cd "$(dirname "$0")/.."
[[ $(uname -s) == Darwin && $(uname -m) == arm64 ]] || {
    echo 'Build this package on Apple Silicon.' >&2
    exit 1
}
mode=${1:-release}
if [[ $mode != release && $mode != --local ]]; then
    echo 'Use package-macos.sh release [destination] or package-macos.sh --local [destination].' >&2
    exit 1
fi
if [[ $mode == release ]]; then
    : "${SNAPCTL_SIGN_IDENTITY:?Set the Developer ID Application signing identity}"
    : "${SNAPCTL_NOTARY_PROFILE:?Set the notarytool Keychain profile}"
fi
destination=${2:-target/dist}
mkdir -p "$destination"
destination=$(cd "$destination" && pwd)
app="$destination/Snapctl.app"
archive="$destination/Snapctl-arm64.zip"
[[ ! -e $app && ! -e $archive ]] || {
    echo 'Choose a destination without an existing Snapctl app or archive.' >&2
    exit 1
}

SNAPCTL_BUILD_PROFILE=release SNAPCTL_SIGN_IDENTITY=- scripts/macos-dev-app.sh "$app"
python3 scripts/release-inventory.py "$app/Contents/Resources"
python3 - "$app" <<'PYTHON'
import json
from pathlib import Path
import plistlib
import sys

contents = Path(sys.argv[1]) / "Contents"
info_path = contents / "Info.plist"
info = plistlib.loads(info_path.read_bytes())
version = json.loads((contents / "Resources/release-inventory.json").read_text())["version"]
info["CFBundleShortVersionString"] = version
info_path.write_bytes(plistlib.dumps(info))
PYTHON
sign=(-)
if [[ $mode == release ]]; then
    sign=("$SNAPCTL_SIGN_IDENTITY" --options runtime --timestamp --entitlements crates/desktop/native/Release.entitlements)
fi
codesign --force --sign "${sign[@]}" --identifier io.github.s4njee.snapctl.capture "$app/Contents/MacOS/snapctl-sck"
codesign --force --sign "${sign[@]}" "$app"
codesign --verify --deep --strict "$app"
if [[ $mode == release ]]; then
    notary_dir=$(mktemp -d -t snapctl-notary.XXXXXXXX)
    submission="$notary_dir/Snapctl.zip"
    trap 'test ! -e "$submission" || unlink "$submission"; rmdir "$notary_dir"' EXIT
    ditto -c -k --keepParent "$app" "$submission"
    xcrun notarytool submit "$submission" --keychain-profile "$SNAPCTL_NOTARY_PROFILE" --wait
    xcrun stapler staple "$app"
    xcrun stapler validate "$app"
    spctl --assess --type execute "$app"
fi
ditto -c -k --keepParent "$app" "$archive"
printf '%s\n' "$archive"
