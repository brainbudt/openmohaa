"""Compare paired dedicated-server map startup times from two Release builds."""

import argparse
from collections import Counter
import json
import os
from pathlib import Path
import queue
import re
import statistics
import subprocess
import tempfile
import threading
import time

ROOT = Path(__file__).resolve().parents[2]
EXE_EXT = ".exe" if os.name == "nt" else ""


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


def find_server(build_dir):
    build_dir = Path(build_dir)
    exe_name = "omohaaded" + EXE_EXT
    for subdir in ("Release", "RelWithDebInfo", "Debug", ""):
        candidate = (build_dir / subdir / exe_name) if subdir else (build_dir / exe_name)
        if candidate.is_file():
            return candidate
    return build_dir / "Release" / exe_name
cases = {
    "dm/mohdm1": (0, 1, "map"),
    "m3l1a": (0, 0, "spmap"),
    "e1l4": (2, 0, "spmap"),
    "dm/mp_holland_dm": (2, 1, "map"),
}
ready = b"------ Server Initialization Complete ------"
parity = re.compile(r"^(?:Server: |CM_LoadMap\(|Loaded \d+ localization entries|\d+ (?:simple )?entities (?:spawned|inhibited)|\d+ teams with \d+ entities|\d+ files in pk3 files)")
errors = re.compile(r"(?i)\berror\b|corrupted|failed execution|does not exist|could not find|declined|warning")
fatal = re.compile(r"Z_Free:|Backtrace:|Sys_Error:|Server crashed|PK3 status|Rust PK3 reader declined|Can't find map|^ERROR:", re.M)

def run(label, binary, map_name, serial, options):
    game_id, game_type, command = cases[map_name]
    with tempfile.TemporaryDirectory(prefix="mohaa-bench-") as home:
        args = [str(binary),
                "+set", "fs_basepath", str(options.gamedata.resolve()),
                "+set", "fs_homeconfigpath", home, "+set", "fs_homedatapath", home, "+set", "fs_homestatepath", home,
                "+set", "developer", "1", "+set", "com_ansiColor", "0", "+set", "net_enabled", "0",
                "+set", "sv_gamespy", "0", "+set", "com_target_game", str(game_id),
                "+set", "g_gametype", str(game_type), "+" + command, map_name, "+quit"]
        start = time.perf_counter_ns()
        process = subprocess.Popen(args, cwd=binary.parent, stdin=subprocess.DEVNULL,
                                   stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        output = bytearray()
        init = None
        timed_out = False
        chunks = queue.Queue()

        def reader():
            try:
                while True:
                    block = process.stdout.read1(65536) if hasattr(process.stdout, "read1") else process.stdout.read(65536)
                    ts = time.perf_counter_ns()
                    if not block:
                        break
                    chunks.put((ts, block))
            finally:
                chunks.put(None)

        thread = threading.Thread(target=reader, daemon=True)
        thread.start()
        while True:
            remaining = options.timeout - (time.perf_counter_ns() - start) / 1e9
            if remaining <= 0:
                timed_out = True
                process.kill()
                break
            try:
                item = chunks.get(timeout=remaining)
            except queue.Empty:
                timed_out = True
                process.kill()
                break
            if item is None:
                break
            ts, block = item
            old_end = len(output)
            output.extend(block)
            if init is None and output.find(ready, max(0, old_end - len(ready))) >= 0:
                init = (ts - start) / 1e6
        result = process.wait()
        thread.join(timeout=5)
        while not chunks.empty():
            item = chunks.get_nowait()
            if item is not None:
                output.extend(item[1])
        total = (time.perf_counter_ns() - start) / 1e6
        process.stdout.close()
    log = options.output / f"{map_name.replace('/', '_')}-{label}-{serial}.log"
    log.write_bytes(output)
    content = output.decode(errors="replace")
    lines = content.splitlines()
    return {"map": map_name, "variant": label, "run": serial, "init_ms": init, "wall_ms": total, "exit": result,
            "timeout": timed_out, "startup": [line for line in lines if parity.search(line)],
            "warnings": dict(Counter(line for line in lines if errors.search(line))),
            "fatal": fatal.findall(content), "clean_exit": "Server Shutdown (Server quit)" in content,
            "binary": args[0], "log": str(log)}

def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("maps", nargs="+", choices=tuple(cases))
    cli.add_argument("--pairs", type=int, default=9)
    cli.add_argument("--timeout", type=int, default=15)
    cli.add_argument("--build-dir", type=Path, default=default_build_dir(),
                     help="candidate CMake build directory (or set MOHAA_BUILD_DIR)")
    cli.add_argument("--baseline", type=Path, default=None, help="baseline server executable")
    cli.add_argument("--rust", type=Path, default=None, help="candidate server executable")
    cli.add_argument("--gamedata", type=Path, default=ROOT.parent / "gamedata")
    cli.add_argument("--output", type=Path, default=None)
    options = cli.parse_args()
    if options.baseline is None:
        options.baseline = find_server(ROOT / "build-baseline")
    if options.rust is None:
        options.rust = find_server(options.build_dir)
    if options.output is None:
        options.output = options.build_dir / os.environ.get("MOHAA_BENCH_OUTPUT", "benchmark")
    if min(options.pairs, options.timeout) < 1:
        cli.error("--pairs and --timeout must be positive")
    options.output.mkdir(exist_ok=True, parents=True)
    targets = {"before": options.baseline.resolve(), "after": options.rust.resolve()}
    records = []
    metrics = []
    for map_name in options.maps:
        def get(label, serial):
            result = run(label, targets[label], map_name, serial, options)
            records.append(result)
            print(f"{map_name:20} {label:6} {serial!s:6} init={result['init_ms']} wall={result['wall_ms']:.1f} exit={result['exit']} timeout={result['timeout']}", flush=True)
            return result

        sample = [get(label, "warmup") for label in targets]
        def completed(run):
            return run["init_ms"] is not None and run["exit"] == 0 and run["clean_exit"] and not run["timeout"]
        if not all(map(completed, sample)):
            continue
        pairs = []
        for n in range(options.pairs):
            order = list(targets) if n % 2 == 0 else list(reversed(targets))
            pair = [get(label, n + 1) for label in order]
            if all(map(completed, pair)):
                pairs.append(pair)
        for label in targets:
            valid = [run for pair in pairs for run in pair if run["variant"] == label]
            if valid:
                metrics.append({"map": map_name, "variant": label, "n": len(valid),
                                **{key: statistics.median(run[key] for run in valid) for key in ("init_ms", "wall_ms")},
                                "startup": valid[0]["startup"]})
    (options.output / "results.json").write_text(json.dumps({"runs": records, "medians": metrics}, indent=2) + "\n")
    print(json.dumps(metrics, indent=2), flush=True)
    if len(metrics) != len(targets) * len(options.maps) or any(row["n"] != options.pairs for row in metrics):
        raise SystemExit(f"Incomplete benchmark. See {options.output / 'results.json'}")

if __name__ == "__main__":
    main()
