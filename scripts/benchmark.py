#!/usr/bin/env python3
"""Run the generated-window recording benchmark and independently decode its output."""

import argparse
import json
import os
from pathlib import Path
import platform
import re
import subprocess
import tempfile
import time


ROOT = Path(__file__).resolve().parent.parent
COUNTERS = {
    "frames", "drops", "queue_drops", "late_frames", "rate_drops", "duplicates",
    "staged_frames", "explicit_copies", "system_packets", "mic_packets",
}


def monitor(command, environment):
    start = time.monotonic()
    with tempfile.TemporaryFile() as stdout, tempfile.TemporaryFile() as stderr:
        process = subprocess.Popen(command, cwd=ROOT, env=environment, stdout=stdout, stderr=stderr)
        _, status, usage = os.wait4(process.pid, 0)
        process.returncode = os.waitstatus_to_exitcode(status)
        if process.returncode:
            stderr.seek(0)
            raise RuntimeError(stderr.read(8192).decode(errors="replace").strip() or "The recording probe failed")
        stdout.seek(0)
        lines = stdout.read().decode(errors="replace").splitlines()
    resources = dict(
        elapsed=time.monotonic() - start,
        cpu_user=usage.ru_utime,
        cpu_system=usage.ru_stime,
        peak_rss_bytes=usage.ru_maxrss * (1 if platform.system() == "Darwin" else 1024),
    )
    counters = {}
    codec = None
    adapter = None
    for line in lines:
        if "frames=" in line and ("drops=" in line or "explicit_copies=" in line):
            counters.update(
                {key: int(value) for key, value in re.findall(r"\b(\w+)=(\d+)", line) if key in COUNTERS}
            )
        match = re.search(r"^(?:recording_path=Hardware · VA-API · ([^(/]+) \(|adapter=([^/=]+) encoder=)", line)
        if match:
            adapter = (match[1] or match[2]).strip()
        match = re.search(r"\bencoder=([A-Za-z0-9_/.-]+)", line)
        if match:
            codec = match[1]
    return resources, counters, codec, adapter


def benchmark(folder, seconds, size, fps):
    linux = platform.system() == "Linux"
    environment = dict(os.environ, SNAPCTL_PROBE_PROFILE="release", SNAPCTL_PROBE_BUILT="1")
    if linux:
        environment.update(SNAPCTL_FIXTURE_SIZE=size, SNAPCTL_FIXTURE_FPS=str(fps))
    else:
        environment["PATH"] = "/opt/homebrew/bin:" + environment["PATH"]
    subprocess.run(
        ["cargo", "build", "--locked", "--release", "-p", "snapctl-capture", "--example", "probe"],
        check=True, cwd=ROOT, env=environment,
    )
    script = ROOT / "scripts" / ("linux-window-probe.sh" if linux else "macos-window-probe.sh")
    variants = [
        ("hardware", ["--encoder", "auto", "--fps", str(fps)]),
        ("software", ["--encoder", "software", "--fps", str(fps)]),
    ] if linux else [
        ("h264-hardware", ["--codec", "h264"]),
        ("hevc-hardware", ["--codec", "hevc", "--playback"]),
    ]
    runs = []
    with tempfile.TemporaryDirectory(prefix="snapctl-benchmark-", dir=folder) as cache:
        for label, arguments in variants:
            recording = Path(cache) / (label + (".mkv" if linux else ".mov"))
            resources, counters, encoder, adapter = monitor(
                [str(script), str(recording), "--seconds", str(seconds), *arguments], environment,
            )
            decoded = json.loads(subprocess.check_output(
                ["ffprobe", "-v", "error", "-count_frames", "-show_entries",
                 "stream=width,height,r_frame_rate,nb_read_frames,codec_type,codec_name:format=duration",
                 "-of", "json", str(recording)], env=environment, text=True,
            ))
            runs.append({
                "name": label, "encoder": encoder, "adapter": adapter,
                "resources": resources, "counters": counters,
                "decoded": decoded, "file_size_bytes": recording.stat().st_size,
            })
    return runs


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", type=Path, help="New JSON report path")
    parser.add_argument("--seconds", type=int, default=10)
    parser.add_argument("--size", default="1920x1080", help="Linux fixture dimensions")
    parser.add_argument("--fps", type=int, default=60, choices=(24, 30, 60), help="Linux fixture frame rate")
    parser.add_argument("--previous", type=Path, help="Compare matching run names to an earlier JSON report")
    args = parser.parse_args()
    if args.report.exists():
        parser.error("choose a new report destination")
    if not 1 <= args.seconds <= 3600 or re.fullmatch(r"[1-9]\d*x[1-9]\d*", args.size) is None:
        parser.error("use 1–3600 seconds and WxH fixture dimensions")
    args.report.parent.mkdir(parents=True, exist_ok=True)
    report = {
        "schema": 1,
        "platform": platform.system(),
        "architecture": platform.machine(),
        "seconds": args.seconds,
        "method": "Generated window; CPU and RSS cover the probe process tree.",
        "runs": benchmark(args.report.parent.resolve(), args.seconds, args.size, args.fps),
    }
    if args.previous:
        compare = json.loads(args.previous.read_text())
        old_runs = {run["name"]: run for run in compare["runs"]}
        if (compare["platform"], compare["architecture"], compare["seconds"]) != (
            report["platform"], report["architecture"], report["seconds"],
        ):
            parser.error("compare runs with the same platform, architecture, and duration")
        def signature(run):
            video = next(item for item in run["decoded"]["streams"] if item["codec_type"] == "video")
            return tuple(video.get(key) for key in ("width", "height", "r_frame_rate", "codec_name"))

        for run in report["runs"]:
            old = old_runs.get(run["name"])
            if old and signature(old) == signature(run):
                run["delta"] = {
                    key: run["resources"][key] - old["resources"][key]
                    for key in run["resources"].keys() & old["resources"].keys()
                }
    with args.report.open("x") as file:
        json.dump(report, file, indent=2)
        file.write("\n")
    print(args.report)


if __name__ == "__main__":
    main()
