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
import threading
import time

try:
    import Quartz
except ImportError:
    Quartz = None

ROOT = Path(__file__).resolve().parents[2]
HEADER = re.compile(r"# (\d+) frames [\d.]+ seconds ([\d.]+) fps .+ ms")
EXE_EXT = ".exe" if os.name == "nt" else ""
HEADLESS_ENV = {
    "MOHAA_HEADLESS": "1",
    "SDL_MAC_BACKGROUND_APP": "1",
    "SDL_WINDOW_NO_ACTIVATION_WHEN_SHOWN": "1",
    "SDL_AUDIODRIVER": "dummy",
    "ALSOFT_DRIVERS": "null",
}

SWIFT_WINDOW_QUERY = """
import CoreGraphics
import Foundation
let pid = Int(CommandLine.arguments[1]) ?? -1
let windows = (CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements],
                                          kCGNullWindowID) as? [[String: Any]]) ?? []
for w in windows where w[kCGWindowOwnerPID as String] as? Int == pid {
    let alpha = (w[kCGWindowAlpha as String] as? Double) ?? 1.0
    let bounds = (w[kCGWindowBounds as String] as? [String: Double]) ?? [:]
    let width = bounds["Width"] ?? 0.0
    let height = bounds["Height"] ?? 0.0
    if alpha <= 0.0 || width <= 0.0 || height <= 0.0 {
        continue
    }
    let wid = (w[kCGWindowNumber as String] as? Int) ?? -1
    let layer = (w[kCGWindowLayer as String] as? Int) ?? 0
    let name = (w[kCGWindowName as String] as? String) ?? ""
    print("\\(wid)\\t\\(layer)\\t\\(Int(width))x\\(Int(height))\\t\\(alpha)\\t\\(name)")
}
"""


def default_build_dir():
    env_dir = os.environ.get("MOHAA_BUILD_DIR")
    if env_dir:
        return Path(env_dir)
    for name in ("build-fast", "build", "build-rust"):
        candidate = ROOT / name
        if (candidate / "CMakeCache.txt").is_file():
            return candidate
    for name in ("build-fast", "build", "build-rust"):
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


def _query_visible_windows_quartz(pid):
    opts = Quartz.kCGWindowListOptionOnScreenOnly | Quartz.kCGWindowListExcludeDesktopElements
    windows = Quartz.CGWindowListCopyWindowInfo(opts, Quartz.kCGNullWindowID) or []
    found = []
    for win in windows:
        owner_pid = win.get(Quartz.kCGWindowOwnerPID)
        if owner_pid is None or int(owner_pid) != pid:
            continue
        alpha = float(win.get(Quartz.kCGWindowAlpha, 1.0))
        bounds = win.get(Quartz.kCGWindowBounds) or {}
        width = float(bounds.get("Width", 0.0))
        height = float(bounds.get("Height", 0.0))
        if alpha <= 0.0 or width <= 0.0 or height <= 0.0:
            continue
        found.append({
            "window_id": int(win.get(Quartz.kCGWindowNumber, -1)),
            "layer": int(win.get(Quartz.kCGWindowLayer, 0)),
            "width": width,
            "height": height,
            "alpha": alpha,
            "name": str(win.get(Quartz.kCGWindowName) or ""),
        })
    return found


def _query_visible_windows_swift(pid):
    out = subprocess.check_output(
        ["swift", "-e", SWIFT_WINDOW_QUERY, str(pid)],
        text=True,
        stderr=subprocess.DEVNULL,
        timeout=15,
    )
    found = []
    for line in out.splitlines():
        if not line.strip():
            continue
        parts = line.split("\t")
        dims = parts[2].split("x") if len(parts) > 2 and "x" in parts[2] else ["0", "0"]
        found.append({
            "window_id": int(parts[0]) if parts and parts[0].lstrip("-").isdigit() else -1,
            "layer": int(parts[1]) if len(parts) > 1 and parts[1].lstrip("-").isdigit() else 0,
            "width": float(dims[0]),
            "height": float(dims[1]),
            "alpha": float(parts[3]) if len(parts) > 3 else 1.0,
            "name": parts[4] if len(parts) > 4 else "",
        })
    return found


class NoWindowMonitor:
    """Poll macOS CGWindowListCopyWindowInfo while a child PID runs."""

    def __init__(self, process, start_ns):
        self.process = process
        self.start_ns = start_ns
        self.stop_event = threading.Event()
        self.backend = "quartz" if Quartz is not None else "swift"
        self.poll_interval = 0.05 if Quartz is not None else 0.25
        self.samples = 0
        self.detections = []
        self.error = None
        self.thread = threading.Thread(target=self._run, daemon=True)

    def start(self):
        self.thread.start()

    def _run(self):
        pid = self.process.pid
        query = _query_visible_windows_quartz if Quartz is not None else _query_visible_windows_swift
        while not self.stop_event.is_set() and self.process.poll() is None:
            try:
                visible = query(pid)
                self.samples += 1
                if visible:
                    self.detections.append({
                        "t_ms": round((time.perf_counter_ns() - self.start_ns) / 1e6, 2),
                        "windows": visible,
                    })
            except Exception as exc:
                self.error = str(exc)
                break
            self.stop_event.wait(self.poll_interval)

    def finish(self):
        self.stop_event.set()
        self.thread.join(timeout=10)
        ok = self.error is None and len(self.detections) == 0
        result = {
            "ok": ok,
            "backend": self.backend,
            "samples": self.samples,
            "visible_window_detections": len(self.detections),
            "detections": self.detections[:5],
            "error": self.error,
        }
        if not ok and self.error is None:
            result["error"] = (
                f"child PID {self.process.pid} owned visible window(s) during headless run "
                f"({len(self.detections)} detection(s))"
            )
        return result


def run(binary, label, serial, args, output):
    stem = f"{label}-{serial}"
    console = output / f"{stem}.console.log"
    with tempfile.TemporaryDirectory(prefix="mohaa-timedemo-") as home:
        cmd = [str(binary), "+set", "fs_homepath", home, "+set", "fs_basepath", str(args.gamedata.resolve()),
               "+set", "com_target_game", str(args.game), "+set", "net_enabled", "0",
               "+set", "r_swapInterval", "0", "+set", "com_maxfps", "0"]
        if args.headless:
            cmd.extend([
                "+set", "r_headless", "1",
                "+set", "s_volume", "0",
                "+set", "s_musicvolume", "0",
                "+set", "s_ambientvolume", "0",
                "+set", "in_mouse", "0",
                "+set", "in_nograb", "1",
                "+set", "r_fullscreen", "0",
                "+set", "cl_playintro", "0",
            ])
        for key, value in args.set:
            cmd.extend(["+set", key, value])
        cmd.extend(["+set", "timedemo", "1", "+set", "cl_timedemoLog", "frame-times.log",
                    "+set", "nextdemo", "quit", "+demo", args.demo])
        env = os.environ.copy()
        if args.headless:
            env.update(HEADLESS_ENV)
        else:
            env.pop("MOHAA_HEADLESS", None)
        window_check = None
        timed_out = False
        with console.open("wb") as stream:
            start_ns = time.perf_counter_ns()
            proc = subprocess.Popen(
                cmd,
                cwd=binary.parent,
                env=env,
                stdin=subprocess.DEVNULL,
                stdout=stream,
                stderr=subprocess.STDOUT,
            )
            monitor = NoWindowMonitor(proc, start_ns) if args.check_no_windows else None
            if monitor is not None:
                monitor.start()
            try:
                returncode = proc.wait(timeout=args.timeout)
            except subprocess.TimeoutExpired:
                timed_out = True
                proc.kill()
                returncode = proc.wait()
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait()
                if monitor is not None:
                    window_check = monitor.finish()
        if timed_out:
            raise SystemExit(f"{stem} timed out. See {console}")
        if window_check is not None and not window_check["ok"]:
            raise SystemExit(f"{stem}: window check failed: {window_check['error']}. See {console}")
        logs = list(Path(home).rglob("frame-times.log"))
        if returncode or len(logs) != 1 or b"Demo file was truncated." in console.read_bytes():
            raise SystemExit(f"{stem}: incomplete timedemo (exit {returncode}). See {console}")
        log = output / f"{stem}.frames.log"
        shutil.copyfile(logs[0], log)
    frames, fps, durations = read_frames(log)
    record = {"variant": label, "run": serial, "frames": frames, "fps": fps, **metrics(durations)}
    if window_check is not None:
        record["window_check"] = window_check
    return record, durations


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
    cli.add_argument(
        "--check-no-windows",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="macOS: verify via CGWindowListCopyWindowInfo that child PID owns 0 visible windows (default: enabled in headless mode on macOS)",
    )
    args = cli.parse_args()
    if args.check_no_windows is True:
        if not args.headless:
            cli.error("--check-no-windows is incompatible with --visible")
        if sys.platform != "darwin":
            cli.error("--check-no-windows is only supported on macOS")
        if Quartz is None and shutil.which("swift") is None:
            cli.error("--check-no-windows requires PyObjC Quartz or swift")
    elif args.check_no_windows is None:
        args.check_no_windows = (
            sys.platform == "darwin"
            and bool(args.headless)
            and (Quartz is not None or shutil.which("swift") is not None)
        )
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
    report = {"demo": args.demo, "game": args.game, "headless": args.headless,
              "check_no_windows": args.check_no_windows, "settings": args.set, "pairs": args.pairs,
              "clients": {label: str(binary) for label, binary in variants},
              "runs": records, "pooled_frame_times": summary}
    (output / "results.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
