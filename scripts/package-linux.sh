#!/usr/bin/env bash
# Build an Arch/CachyOS package without installing it.
set -euo pipefail

cd "$(dirname "$0")/.."
[[ $(uname -s) == Linux && $(uname -m) == x86_64 ]] || {
    echo 'This package targets x86_64 Arch Linux and CachyOS.' >&2
    exit 1
}
command -v makepkg >/dev/null
destination=${1:-target/dist}
mkdir -p "$destination"
destination=$(cd "$destination" && pwd)
work=$(mktemp -d -t snapctl-arch.XXXXXXXX)
trap 'python3 -c "import shutil,sys; shutil.rmtree(sys.argv[1])" "$work"' EXIT

cargo build --locked --release -p snapctl-desktop
install -m 755 "${CARGO_TARGET_DIR:-target}/release/snapctl-desktop" "$work/snapctl-recorder"
install -m 644 packaging/arch/io.github.s4njee.snapctl.desktop "$work/"
install -m 644 packaging/arch/PKGBUILD "$work/"
python3 scripts/release-inventory.py "$work"
(
    cd "$work"
    version=$(python3 -c 'import json; print(json.load(open("release-inventory.json"))["version"].replace("-", "."))')
    SNAPCTL_ARCH_VERSION="$version" SNAPCTL_ARCH_STAGE="$work" PKGDEST="$destination" makepkg --nodeps
)
