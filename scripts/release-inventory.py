#!/usr/bin/env python3
"""Record the locked build graph and collect upstream notice texts."""

import json
import os
import re
from pathlib import Path
import shutil
import subprocess
import sys
import tomllib


def output(*command):
    return subprocess.check_output(command, text=True)


def optional(*command):
    try:
        return subprocess.check_output(command, text=True, stderr=subprocess.STDOUT).strip()
    except (FileNotFoundError, subprocess.CalledProcessError):
        return None


def main():
    output_dir = Path(sys.argv[1]).resolve()
    output_dir.mkdir(parents=True, exist_ok=True)
    root = Path(__file__).resolve().parent.parent
    rust = output("rustc", "-vV")
    host = next(line.removeprefix("host: ") for line in rust.splitlines() if line.startswith("host: "))
    metadata = json.loads(output(
        "cargo", "metadata", "--locked", "--format-version", "1",
        "--manifest-path", str(root / "Cargo.toml"), "--filter-platform", host,
    ))
    packages = {item["id"]: item for item in metadata["packages"]}
    nodes = {item["id"]: item["dependencies"] for item in metadata["resolve"]["nodes"]}
    pending = [key for key, item in packages.items() if item["name"] == "snapctl-desktop"]
    marked = set()
    while pending:
        key = pending.pop()
        if key not in marked:
            marked.add(key)
            pending.extend(nodes.get(key, []))

    crates = []
    notices = output_dir / "notices"
    notices.mkdir(exist_ok=True)
    for item in sorted((packages[key] for key in marked), key=lambda pkg: (pkg["name"], pkg["version"])):
        record = {key: item[key] for key in ("name", "version", "license", "source")}
        record["notice_files"] = []
        if item["source"] is not None:
            manifest = Path(item["manifest_path"])
            paths = [
                path for path in manifest.parent.iterdir()
                if path.is_file() and path.name.upper().startswith(("LICENSE", "COPYING", "NOTICE", "COPYRIGHT", "UNLICENSE"))
            ]
            if item["license_file"]:
                explicit = manifest.parent / item["license_file"]
                if explicit.is_file() and explicit not in paths:
                    paths.append(explicit)
            package = notices / (item["name"] + "-" + item["version"])
            if paths:
                package.mkdir(exist_ok=True)
            for path in sorted(paths):
                dest = package / path.name
                shutil.copyfile(path, dest)
                record["notice_files"].append(str(dest.relative_to(output_dir)))
        crates.append(record)

    fonts = root / "crates/desktop/assets/fonts"
    for notice in sorted(fonts.glob("*-LICENSE.txt")):
        shutil.copyfile(notice, notices / notice.name)
    workspace = tomllib.loads((root / "Cargo.toml").read_text())
    commit = optional("git", "-C", str(root), "rev-parse", "HEAD")
    supplied = os.environ.get("SNAPCTL_SOURCE_COMMIT")
    if supplied is not None and re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", supplied) is None:
        raise ValueError("SNAPCTL_SOURCE_COMMIT must be a Git object ID")
    inventory = {
        "version": workspace["workspace"]["package"]["version"],
        "source_commit": commit or supplied,
        "source_dirty": bool(optional("git", "-C", str(root), "status", "--porcelain")) if commit else None,
        "rust": rust.strip(),
        "target": host,
        "build": "cargo build --release --locked -p snapctl-desktop",
        "runtime_media": {
            "gstreamer": optional("gst-inspect-1.0", "--version"),
            "ffmpeg_build": optional("ffmpeg", "-buildconf"),
            "xcode": optional("xcodebuild", "-version"),
        },
        "crates": crates,
    }
    (output_dir / "release-inventory.json").write_text(json.dumps(inventory, indent=2) + "\n")


if __name__ == "__main__":
    main()
