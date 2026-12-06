"""Compare two clients using the same installed demo and per-frame timedemo logs.

Pool the measured frames after warm-up. Report the median, nearest-rank p95
and max-minus-min spread in milliseconds. Each engine log retains the last
4096 frame durations and caps individual durations at 255 ms.
"""

import argparse
import json
import math
import os
from pathlib import Path
import re
import shutil
import statistics
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[2]
HEADER = re.compile(r"# (\d+) frames [\d.]+ seconds ([\d.]+) fps .+ ms")
EXE_EXT = ".exe" if os.name == "nt" else ""
HEADLESS_ENV = {
    "MOHAA_HEADLESS": "1",
    "SDL_MAC_BACKGROUND_APP": "1",
    "SDL_AUDIODRIVER": "dummy",
    "ALSOFT_DRIVERS": "null",
}


def default_build_dir():
    env_dir = os.environ.get("MOHAA_BUILD_DIR")
    if env_dir:
        return Path(env_dir)
    for name in ("build", "build-rust"):
        candidate = ROOT / name
        if (candidate / "CMakeCache.txt").is_file():
            return candidate
    for name in ("build", "build-rust"):
        candidate = ROOT / name
        if candidate.is_dir():
            return candidate
    return ROOT / "build"


def client(build):
    build_dir = Path(build)
    if not build_dir.is_absolute():
        build_dir = ROOT / build_dir
    exe_name = "openmohaa" + EXE_EXT
    for subdir in ("Release", "RelWithDebInfo", "Debug", ""):
        base = (build_dir / subdir) if subdir else build_dir
        if sys.platform == "darwin":
            bundle_exe = base / "openmohaa.app/Contents/MacOS/openmohaa"
            if bundle_exe.is_file():
                return bundle_exe
        candidate = base / exe_name
        if candidate.is_file():
            return candidate
    release = build_dir / "Release"
    if sys.platform == "darwin" and (release / "openmohaa.app").is_dir():
        return release / "openmohaa.app/Contents/MacOS/openmohaa"
    return release / exe_name


def read_frames(log):
    lines = log.read_text().splitlines()
    header = HEADER.fullmatch(lines[0]) if lines else None
    if not header:
        raise ValueError(f"{log}: missing timedemo header")
    frames, fps = int(header[1]), float(header[2])
    durations = [int(line) for line in lines[1:]]
    # The engine excludes the first frame and retains at most 4096 byte-sized samples.
    if (frames < 2 or len(durations) != min(frames - 1, 4096)
            or any(d < 0 or d > 255 for d in durations)):
        raise ValueError(f"{log}: invalid durations for {frames} frames")
    return frames, fps, durations


def metrics(samples):
    ordered = sorted(samples)
    return {"samples": len(ordered), "p50_ms": statistics.median(ordered),
            "p95_ms": ordered[math.ceil(0.95 * len(ordered)) - 1],
            "spread_ms": ordered[-1] - ordered[0]}


def run(binary, label, serial, args, output):
    stem = f"{label}-{serial}"
    console = output / f"{stem}.console.log"
    with tempfile.TemporaryDirectory(prefix="mohaa-timedemo-") as home:
        cmd = [str(binary), "+set", "fs_homepath", home, "+set", "fs_basepath", str(args.gamedata.resolve()),
               "+set", "com_target_game", str(args.game), "+set", "net_enabled", "0",
               "+set", "r_swapInterval", "0", "+set", "com_maxfps", "0"]
        if args.headless:
            cmd.extend(["+set", "r_headless", "1"])
        for key, value in args.set:
            cmd.extend(["+set", key, value])
        cmd.extend(["+set", "timedemo", "1", "+set", "cl_timedemoLog", "frame-times.log",
                    "+set", "nextdemo", "quit", "+demo", args.demo])
        env = os.environ.copy()
        if args.headless:
            env.update(HEADLESS_ENV)
        else:
            env.pop("MOHAA_HEADLESS", None)
        with console.open("wb") as stream:
            try:
                result = subprocess.run(cmd, cwd=binary.parent, env=env, stdin=subprocess.DEVNULL, stdout=stream,
                                        stderr=subprocess.STDOUT, timeout=args.timeout)
            except subprocess.TimeoutExpired:
                raise SystemExit(f"{stem} timed out. See {console}") from None
        logs = list(Path(home).rglob("frame-times.log"))
        if result.returncode or len(logs) != 1 or b"Demo file was truncated." in console.read_bytes():
            raise SystemExit(f"{stem}: incomplete timedemo (exit {result.returncode}). See {console}")
        log = output / f"{stem}.frames.log"
        shutil.copyfile(logs[0], log)
    frames, fps, durations = read_frames(log)
    return {"variant": label, "run": serial, "frames": frames, "fps": fps, **metrics(durations)}, durations


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("demo", help="demo name inside the game's demos/ directory")
    cli.add_argument("--build-dir", type=Path, default=default_build_dir(),
                     help="candidate CMake build directory (or set MOHAA_BUILD_DIR)")
    cli.add_argument("--baseline", type=Path, default=None, help="baseline client executable")
    cli.add_argument("--rust", type=Path, default=None, help="candidate client executable")
    cli.add_argument("--gamedata", type=Path, default=ROOT.parent / "gamedata")
    cli.add_argument("--output", type=Path, default=None, help="parent directory for run logs")
    cli.add_argument("--pairs", type=int, default=5, help="measured pairs after one warm-up pair")
    cli.add_argument("--timeout", type=int, default=120, help="seconds per client invocation")
    cli.add_argument("--game", type=int, choices=[0, 1, 2], default=0)
    cli.add_argument("--set", nargs=2, action="append", default=[], metavar=("CVAR", "VALUE"))
    mode_group = cli.add_mutually_exclusive_group()
    mode_group.add_argument(
        "--headless",
        dest="headless",
        action="store_true",
        default=True,
        help="run client in invisible silent headless mode (default)",
    )
    mode_group.add_argument(
        "--visible",
        dest="headless",
        action="store_false",
        help="run client with a visible window instead of headless mode",
    )
    args = cli.parse_args()
    if args.baseline is None:
        args.baseline = client(ROOT / "build-baseline")
    if args.rust is None:
        args.rust = client(args.build_dir)
    if args.output is None:
        args.output = args.build_dir / "timedemo"
    if min(args.timeout, args.pairs) < 1:
        cli.error("--pairs and --timeout must be positive")
    variants = [("baseline", args.baseline.resolve()), ("rust", args.rust.resolve())]
    args.output.mkdir(parents=True, exist_ok=True)
    output = Path(tempfile.mkdtemp(prefix="run-", dir=args.output.resolve()))
    print(f"Timedemo logs: {output}", flush=True)
    records = []
    samples = {label: [] for label, _ in variants}
    expected = None
    for n in range(args.pairs + 1):
        for label, binary in (variants if n % 2 == 0 else reversed(variants)):
            record, durations = run(binary, label, n or "warmup", args, output)
            if expected is None:
                expected = record["frames"]
            if record["frames"] != expected:
                raise SystemExit(f"Frame count changed from {expected} to {record['frames']} in {label} run {n}")
            records.append(record)
            if n:
                samples[label].extend(durations)
    summary = {label: metrics(times) for label, times in samples.items()}
    report = {"demo": args.demo, "game": args.game, "headless": args.headless, "settings": args.set, "pairs": args.pairs,
              "clients": {label: str(binary) for label, binary in variants},
              "runs": records, "pooled_frame_times": summary}
    (output / "results.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
