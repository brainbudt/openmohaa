"""Benchmark full OpenMoHAA client startup and map load in headless silent mode.

Runs the full ``openmohaa`` client completely invisibly and silently (no window,
no Dock icon, no audio) using the native wgpu renderer in headless mode, parses
every ``MOHAA_TIMING {...}`` JSON event from stdout, and reports per-phase
median/p95/min/max timings plus wall-clock time to ``first_3d_frame`` and
process exit.

Supports cold runs (fresh temporary ``fs_homestatepath`` per run), warm runs
(shared temporary ``fs_homestatepath`` where run 0 warms all binary disk caches
and runs 1..N measure warm cached loads), or both side-by-side (the default).
"""

import argparse
from collections import Counter
import json
import math
import os
from pathlib import Path
import queue
import re
import shutil
import statistics
import struct
import subprocess
import sys
import tempfile
import threading
import time
import zipfile

try:
    from PIL import Image, ImageChops, ImageStat
except ImportError:
    Image = ImageChops = ImageStat = None

try:
    import Quartz
except ImportError:
    Quartz = None

ROOT = Path(__file__).resolve().parents[2]
EXE_EXT = ".exe" if os.name == "nt" else ""

DEFAULT_MAPS = (
    "training",
    "dm/mohdm1",
    "m3l1a",
    "m6l1a",
    "t1l1",
    "dm/mp_holland_dm",
)

# map_name -> (com_target_game, g_gametype, load_command)
KNOWN_MAPS = {
    "training": (0, 0, "spmap"),
    "dm/mohdm1": (0, 1, "map"),
    "m3l1a": (0, 0, "spmap"),
    "m6l1a": (0, 0, "spmap"),
    "t1l1": (1, 0, "spmap"),
    "dm/mp_holland_dm": (2, 1, "map"),
    "e1l4": (2, 0, "spmap"),
}

DEFAULT_ACTIVE_ACTION = "finishloadingscreen; wait 3; screenshot silent; wait 1; quit;"

HEADLESS_ENV = {
    "MOHAA_HEADLESS": "1",
    "MOHAA_TIMING": "1",
    "SDL_MAC_BACKGROUND_APP": "1",
    "SDL_WINDOW_NO_ACTIVATION_WHEN_SHOWN": "1",
    "SDL_AUDIODRIVER": "dummy",
    "ALSOFT_DRIVERS": "null",
}

ANSI_RE = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
TIMING_PREFIX_RE = re.compile(r"MOHAA_TIMING\s+(?=\{)")
ERRORS_RE = re.compile(
    r"(?i)\berror\b|corrupted|failed execution|does not exist|could not find|declined|warning"
)
FATAL_RE = re.compile(
    r"Sys_Error|Z_Free:|Backtrace:|Server crashed|Client crashed|Can't find map|"
    r"Couldn't load default\.cfg|Rust PK3 reader declined|wgpu PNG:|^ERROR:|"
    r"panicked at|fatal runtime error|AddressSanitizer|UndefinedBehaviorSanitizer",
    re.M,
)

PHASE_NAME_KEYS = ("phase", "name", "event", "stage", "label", "op")
DURATION_MS_KEYS = ("duration_ms", "dur_ms", "dt_ms", "delta_ms", "ms")
CUMULATIVE_MS_KEYS = (
    "t_ms",
    "since_start_ms",
    "elapsed_ms",
    "wall_ms",
    "total_ms",
    "time_ms",
    "at_ms",
    "timestamp_ms",
)
DURATION_UNIT_KEYS = (
    ("duration_us", 1e-3),
    ("dur_us", 1e-3),
    ("us", 1e-3),
    ("duration_ns", 1e-6),
    ("dur_ns", 1e-6),
    ("ns", 1e-6),
    ("duration_s", 1e3),
    ("dur_s", 1e3),
    ("sec", 1e3),
    ("seconds", 1e3),
)
CUMULATIVE_UNIT_KEYS = (
    ("t_us", 1e-3),
    ("elapsed_us", 1e-3),
    ("since_start_us", 1e-3),
    ("t_ns", 1e-6),
    ("elapsed_ns", 1e-6),
    ("since_start_ns", 1e-6),
    ("t_s", 1e3),
    ("elapsed_s", 1e3),
    ("since_start_s", 1e3),
)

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


def find_client(build_dir):
    build_dir = Path(build_dir)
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


def _detect_game_id_from_gamedata(map_name, gamedata):
    target_bsp = f"maps/{map_name.lower()}.bsp"
    gamedata = Path(gamedata)
    for subdir, game_id in (("main", 0), ("mainta", 1), ("maintt", 2)):
        game_dir = gamedata / subdir
        if not game_dir.is_dir():
            continue
        if (game_dir / target_bsp).is_file():
            return game_id
        for pk3 in sorted(game_dir.glob("*.pk3")):
            try:
                with zipfile.ZipFile(pk3) as zf:
                    if any(name.lower() == target_bsp for name in zf.namelist()):
                        return game_id
            except (OSError, zipfile.BadZipFile):
                continue
    low = map_name.lower()
    if re.match(r"^t\d+l\d+", low):
        return 1
    if re.match(r"^e\d+l\d+", low):
        return 2
    return 0


def resolve_map_spec(map_name, gamedata, game_override=None, gametype_override=None, command_override=None):
    if map_name in KNOWN_MAPS:
        game_id, game_type, command = KNOWN_MAPS[map_name]
    else:
        low = map_name.lower()
        if low.startswith("dm/"):
            game_type, command = 1, "map"
        elif low.startswith("obj/"):
            game_type, command = 4, "map"
        elif low.startswith("lib/"):
            game_type, command = 6, "map"
        else:
            game_type, command = 0, "spmap"
        game_id = _detect_game_id_from_gamedata(map_name, gamedata) if game_override is None else game_override

    if game_override is not None:
        game_id = game_override
    if gametype_override is not None:
        game_type = gametype_override
    if command_override is not None:
        command = command_override
    return game_id, game_type, command


def _is_number(value):
    return isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(value)


def _extract_ms(obj, ms_keys, unit_keys):
    for key in ms_keys:
        val = obj.get(key)
        if _is_number(val):
            return float(val)
    for key, scale in unit_keys:
        val = obj.get(key)
        if _is_number(val):
            return float(val) * scale
    return None


def extract_timing_json(line):
    """Extract a ``MOHAA_TIMING {...}`` JSON object from a single log line."""
    clean = ANSI_RE.sub("", line).strip()
    match = TIMING_PREFIX_RE.search(clean)
    if not match:
        return None, None
    decoder = json.JSONDecoder()
    try:
        obj, _ = decoder.raw_decode(clean, match.end())
    except json.JSONDecodeError as exc:
        return None, f"{exc}: {clean}"
    if not isinstance(obj, dict):
        return None, f"expected JSON object: {clean}"
    return obj, None


def _event_phase_name(obj):
    for key in PHASE_NAME_KEYS:
        val = obj.get(key)
        if isinstance(val, str) and val.strip():
            return val.strip()
    return None


def _is_first_3d_frame_event(obj):
    phase = _event_phase_name(obj)
    if phase in ("first_3d_frame", "wgpu_first_3d_frame"):
        return True
    if "first_3d_frame" in obj or "first_3d_frame_ms" in obj:
        return True
    return False


def parse_timing_lines(content):
    """Parse all ``MOHAA_TIMING {...}`` JSON lines into phases and milestones."""
    events = []
    parse_errors = []
    phases = {}
    phase_order = []
    first_3d_frame_engine_ms = None

    def record_phase(name, value, accumulate):
        if name not in phases:
            phase_order.append(name)
            phases[name] = value
        elif accumulate:
            phases[name] += value
        elif name != "first_3d_frame":
            phases[name] = value

    for line in content.splitlines():
        if "MOHAA_TIMING" not in line:
            continue
        obj, err = extract_timing_json(line)
        if err is not None:
            parse_errors.append(err)
            continue
        if obj is None:
            continue
        events.append(obj)

        phase_name = _event_phase_name(obj)
        dur_ms = _extract_ms(obj, DURATION_MS_KEYS, DURATION_UNIT_KEYS)
        cum_ms = _extract_ms(obj, CUMULATIVE_MS_KEYS, CUMULATIVE_UNIT_KEYS)
        if _is_number(obj.get("start_ms")) and _is_number(obj.get("end_ms")):
            if dur_ms is None:
                dur_ms = float(obj["end_ms"]) - float(obj["start_ms"])
            if cum_ms is None:
                cum_ms = float(obj["end_ms"])

        if phase_name is not None:
            if phase_name == "first_3d_frame":
                ts_ms = cum_ms if cum_ms is not None else dur_ms
                if ts_ms is not None:
                    if first_3d_frame_engine_ms is None:
                        first_3d_frame_engine_ms = ts_ms
                    record_phase(phase_name, ts_ms, accumulate=False)
            elif dur_ms is not None:
                record_phase(phase_name, dur_ms, accumulate=True)
            elif cum_ms is not None:
                record_phase(phase_name, cum_ms, accumulate=False)

        nested_phases = obj.get("phases")
        if isinstance(nested_phases, dict):
            for key, val in nested_phases.items():
                if _is_number(val):
                    clean_key = key[:-3] if key.endswith("_ms") else key
                    record_phase(clean_key, float(val), accumulate=False)
                    if clean_key == "first_3d_frame" and first_3d_frame_engine_ms is None:
                        first_3d_frame_engine_ms = float(val)

        if phase_name is None and not isinstance(nested_phases, dict):
            for key, val in obj.items():
                if _is_number(val):
                    clean_key = key[:-3] if key.endswith("_ms") else key
                    record_phase(clean_key, float(val), accumulate=False)
                    if clean_key == "first_3d_frame" and first_3d_frame_engine_ms is None:
                        first_3d_frame_engine_ms = float(val)

    return {
        "events": events,
        "phases": {k: round(phases[k], 3) for k in phase_order},
        "phase_order": phase_order,
        "first_3d_frame_engine_ms": (
            round(first_3d_frame_engine_ms, 3) if first_3d_frame_engine_ms is not None else None
        ),
        "parse_errors": parse_errors,
    }


def summarize_samples(values):
    ordered = sorted(float(v) for v in values if v is not None)
    if not ordered:
        return None
    p95_idx = min(len(ordered) - 1, max(0, math.ceil(0.95 * len(ordered)) - 1))
    return {
        "n": len(ordered),
        "median_ms": round(statistics.median(ordered), 3),
        "p95_ms": round(ordered[p95_idx], 3),
        "min_ms": round(ordered[0], 3),
        "max_ms": round(ordered[-1], 3),
    }


def _read_png_dimensions(png_path):
    with png_path.open("rb") as fh:
        header = fh.read(24)
    if len(header) < 24 or header[:8] != b"\x89PNG\r\n\x1a\n" or header[12:16] != b"IHDR":
        return None
    return struct.unpack(">II", header[16:24])


def verify_frame_png(png_path, expected_width, expected_height, min_mean=5.0, min_std=5.0):
    png_path = Path(png_path)
    if not png_path.is_file() or png_path.stat().st_size == 0:
        return {"ok": False, "path": str(png_path), "error": "missing or empty MOHAA_WGPU_DUMP_PNG"}

    if Image is None:
        size = _read_png_dimensions(png_path)
        if size is None:
            return {"ok": False, "path": str(png_path), "error": "invalid PNG header"}
        if size != (expected_width, expected_height):
            return {
                "ok": False,
                "path": str(png_path),
                "size": list(size),
                "error": f"unexpected frame size {size}, expected {(expected_width, expected_height)}",
            }
        return {
            "ok": True,
            "path": str(png_path),
            "size": list(size),
            "pillow_available": False,
            "note": "Pillow not installed; verified PNG header and dimensions only",
        }

    try:
        with Image.open(png_path) as raw:
            img = raw.convert("RGB")
    except OSError as exc:
        return {"ok": False, "path": str(png_path), "error": f"failed to open PNG: {exc}"}

    size = img.size
    gray = img.convert("L")
    gray_stat = ImageStat.Stat(gray)
    mean_brightness = float(gray_stat.mean[0])
    std_brightness = float(gray_stat.stddev[0])

    r, g, b = img.split()
    pixels = img.width * img.height
    black_pct = 100.0 * ImageChops.lighter(ImageChops.lighter(r, g), b).histogram()[0] / pixels
    white_pct = 100.0 * ImageChops.darker(ImageChops.darker(r, g), b).histogram()[255] / pixels

    result = {
        "ok": True,
        "path": str(png_path),
        "size": list(size),
        "pillow_available": True,
        "mean_brightness": round(mean_brightness, 3),
        "std_brightness": round(std_brightness, 3),
        "black_pct": round(black_pct, 3),
        "white_pct": round(white_pct, 3),
    }

    if size != (expected_width, expected_height):
        result["ok"] = False
        result["error"] = f"unexpected frame size {size}, expected {(expected_width, expected_height)}"
    elif mean_brightness <= min_mean or std_brightness <= min_std:
        result["ok"] = False
        result["error"] = (
            f"black or flat frame (mean={mean_brightness:.2f} <= {min_mean} "
            f"or std={std_brightness:.2f} <= {min_std})"
        )
    return result


def compare_cold_warm_pngs(cold_path, warm_path, output_dir, map_slug, max_visual_diff=5.0):
    cold_path = Path(cold_path)
    warm_path = Path(warm_path)
    if not cold_path.is_file() or not warm_path.is_file():
        return {
            "ok": False,
            "cold_png": str(cold_path),
            "warm_png": str(warm_path),
            "error": "missing cold or warm PNG dump for comparison",
        }
    if Image is None:
        identical_bytes = cold_path.read_bytes() == warm_path.read_bytes()
        return {
            "ok": identical_bytes,
            "pillow_available": False,
            "cold_png": str(cold_path),
            "warm_png": str(warm_path),
            "identical_bytes": identical_bytes,
            "error": None if identical_bytes else "Pillow not installed and cold/warm PNG bytes differ",
        }

    with Image.open(cold_path) as c_raw, Image.open(warm_path) as w_raw:
        cold_img = c_raw.convert("RGB")
        warm_img = w_raw.convert("RGB")

    if cold_img.size != warm_img.size:
        return {
            "ok": False,
            "cold_png": str(cold_path),
            "warm_png": str(warm_path),
            "error": f"cold size {cold_img.size} != warm size {warm_img.size}",
        }

    diff_img = ImageChops.difference(cold_img, warm_img)
    diff_stat = ImageStat.Stat(diff_img)
    mean_abs_rgb = sum(diff_stat.mean) / 3.0
    max_abs_diff = max(ext[1] for ext in diff_stat.extrema)

    dr, dg, db = diff_img.split()
    max_channel = ImageChops.lighter(ImageChops.lighter(dr, dg), db)
    zero_pixels = max_channel.histogram()[0]
    total_pixels = cold_img.width * cold_img.height
    nonzero_diff_pct = 100.0 * (total_pixels - zero_pixels) / total_pixels

    pair_path = output_dir / f"{map_slug}-cold-vs-warm.png"
    pair = Image.new("RGB", (2 * cold_img.width, cold_img.height))
    pair.paste(cold_img, (0, 0))
    pair.paste(warm_img, (cold_img.width, 0))
    pair.save(pair_path)

    diff_path = None
    if max_abs_diff > 0:
        diff_path = output_dir / f"{map_slug}-cold-vs-warm-diff.png"
        diff_img.save(diff_path)

    ok = mean_abs_rgb <= max_visual_diff
    result = {
        "ok": ok,
        "pillow_available": True,
        "cold_png": str(cold_path),
        "warm_png": str(warm_path),
        "side_by_side_png": str(pair_path),
        "diff_png": str(diff_path) if diff_path else None,
        "identical": max_abs_diff == 0,
        "mean_abs_rgb_0_255": round(mean_abs_rgb, 4),
        "max_abs_diff": int(max_abs_diff),
        "nonzero_diff_pct": round(nonzero_diff_pct, 4),
        "max_allowed_diff": max_visual_diff,
    }
    if not ok:
        result["error"] = (
            f"cold vs warm visual diff {mean_abs_rgb:.3f} exceeds max allowed {max_visual_diff:.3f}"
        )
    return result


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


def run_once(binary, map_name, map_spec, mode_label, serial, options, state_dir=None,
             home_dir=None, r_wgpu_cache=None, dump_png=False):
    game_id, game_type, command = map_spec
    map_slug = map_name.replace("/", "_")
    log_path = options.output / f"{map_slug}-{mode_label}-{serial}.log"
    png_path = (options.output / f"{map_slug}-{mode_label}-{serial}.png") if dump_png else None
    if png_path is not None and png_path.exists():
        png_path.unlink()

    with tempfile.TemporaryDirectory(prefix="mohaa-client-bench-") as tmp_home:
        effective_home = Path(home_dir) if home_dir is not None else Path(tmp_home)
        effective_home.mkdir(parents=True, exist_ok=True)
        effective_state_dir = Path(state_dir) if state_dir is not None else (effective_home / "state")
        effective_state_dir.mkdir(parents=True, exist_ok=True)

        cmd = [
            str(binary),
            "+set", "fs_basepath", str(options.gamedata.resolve()),
            "+set", "fs_homepath", str(effective_home),
            "+set", "fs_homeconfigpath", str(effective_home),
            "+set", "fs_homedatapath", str(effective_home),
            "+set", "fs_homestatepath", str(effective_state_dir),
            "+set", "cl_renderer", options.renderer,
            "+set", "r_headless", "1",
            "+set", "r_fullscreen", "0",
            "+set", "cl_playintro", "0",
            "+set", "s_volume", "0",
            "+set", "s_musicvolume", "0",
            "+set", "s_ambientvolume", "0",
            "+set", "in_mouse", "0",
            "+set", "in_nograb", "1",
            "+set", "r_mode", "-1",
            "+set", "r_customwidth", str(options.width),
            "+set", "r_customheight", str(options.height),
            "+set", "net_enabled", "0",
            "+set", "sv_gamespy", "0",
            "+set", "com_ansiColor", "0",
            "+set", "com_target_game", str(game_id),
            "+set", "g_gametype", str(game_type),
        ]
        if r_wgpu_cache is not None:
            cmd.extend(["+set", "r_wgpu_cache", str(int(r_wgpu_cache))])
        for key, value in options.set:
            cmd.extend(["+set", key, value])
        cmd.extend(["+set", "activeAction", options.active_action])
        cmd.extend(["+" + command, map_name])

        env = os.environ.copy()
        env.pop("MOHAA_WGPU_DUMP_PNG", None)
        env.update(HEADLESS_ENV)
        if png_path is not None:
            env["MOHAA_WGPU_DUMP_PNG"] = str(png_path)

        start_ns = time.perf_counter_ns()
        process = subprocess.Popen(
            cmd,
            cwd=binary.parent,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
        )

        monitor = None
        if options.check_no_windows:
            monitor = NoWindowMonitor(process, start_ns)
            monitor.start()

        output = bytearray()
        pending_line = bytearray()
        first_3d_frame_wall_ms = None
        timed_out = False
        chunks = queue.Queue()

        def reader():
            try:
                while True:
                    block = (
                        process.stdout.read1(65536)
                        if hasattr(process.stdout, "read1")
                        else process.stdout.read(65536)
                    )
                    ts = time.perf_counter_ns()
                    if not block:
                        break
                    chunks.put((ts, block))
            finally:
                chunks.put(None)

        thread = threading.Thread(target=reader, daemon=True)
        thread.start()

        def inspect_stream_line(raw_line, ts_ns):
            nonlocal first_3d_frame_wall_ms
            if first_3d_frame_wall_ms is not None or b"MOHAA_TIMING" not in raw_line:
                return
            decoded = raw_line.decode(errors="replace")
            obj, _ = extract_timing_json(decoded)
            if obj is not None and _is_first_3d_frame_event(obj):
                first_3d_frame_wall_ms = (ts_ns - start_ns) / 1e6

        try:
            while True:
                remaining = options.timeout - (time.perf_counter_ns() - start_ns) / 1e9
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
                output.extend(block)
                pending_line.extend(block)
                while True:
                    nl = pending_line.find(b"\n")
                    if nl < 0:
                        break
                    line_bytes = bytes(pending_line[:nl])
                    del pending_line[: nl + 1]
                    inspect_stream_line(line_bytes, ts)
            if pending_line:
                inspect_stream_line(bytes(pending_line), time.perf_counter_ns())
        finally:
            if process.poll() is None and timed_out:
                process.kill()
            exit_code = process.wait()
            exit_wall_ms = (time.perf_counter_ns() - start_ns) / 1e6
            thread.join(timeout=5)
            while not chunks.empty():
                item = chunks.get_nowait()
                if item is not None:
                    output.extend(item[1])
            process.stdout.close()
            window_check = monitor.finish() if monitor is not None else None

    log_path.write_bytes(output)
    content = output.decode(errors="replace")
    lines = content.splitlines()
    timing = parse_timing_lines(content)

    first_3d_frame_engine_ms = timing["first_3d_frame_engine_ms"]
    first_3d_frame_wall_rounded = (
        round(first_3d_frame_wall_ms, 3) if first_3d_frame_wall_ms is not None else None
    )
    first_3d_frame_ms = (
        first_3d_frame_engine_ms
        if first_3d_frame_engine_ms is not None
        else first_3d_frame_wall_rounded
    )

    frame_check = None
    if png_path is not None:
        frame_check = verify_frame_png(
            png_path,
            options.width,
            options.height,
            min_mean=options.min_mean_brightness,
            min_std=options.min_std_brightness,
        )

    fatal_hits = FATAL_RE.findall(content)
    failure_reasons = []
    if timed_out:
        failure_reasons.append(f"timeout after {options.timeout}s")
    if exit_code != 0:
        failure_reasons.append(f"non-zero exit code {exit_code}")
    if fatal_hits:
        failure_reasons.append(f"fatal log markers: {sorted(set(fatal_hits))}")
    if frame_check is not None and not frame_check["ok"]:
        failure_reasons.append(f"frame check failed: {frame_check.get('error')}")
    if window_check is not None and not window_check["ok"]:
        failure_reasons.append(f"window check failed: {window_check.get('error')}")

    return {
        "map": map_name,
        "mode": mode_label,
        "run": serial,
        "ok": len(failure_reasons) == 0,
        "failure_reasons": failure_reasons,
        "exit": exit_code,
        "timeout": timed_out,
        "exit_wall_ms": round(exit_wall_ms, 3),
        "first_3d_frame_ms": first_3d_frame_ms,
        "first_3d_frame_engine_ms": first_3d_frame_engine_ms,
        "first_3d_frame_wall_ms": first_3d_frame_wall_rounded,
        "phases": timing["phases"],
        "phase_order": timing["phase_order"],
        "timing_events": timing["events"],
        "timing_parse_errors": timing["parse_errors"],
        "fatal": fatal_hits,
        "warnings": dict(Counter(line for line in lines if ERRORS_RE.search(line))),
        "frame_check": frame_check,
        "window_check": window_check,
        "r_wgpu_cache": r_wgpu_cache,
        "binary": str(binary),
        "log": str(log_path),
    }


def summarize_mode_runs(runs):
    phase_order = []
    phase_buckets = {}
    for rec in runs:
        for phase in rec["phase_order"]:
            if phase not in phase_buckets:
                phase_order.append(phase)
                phase_buckets[phase] = []
            phase_buckets[phase].append(rec["phases"][phase])

    return {
        "n": len(runs),
        "first_3d_frame_ms": summarize_samples([r["first_3d_frame_ms"] for r in runs]),
        "first_3d_frame_engine_ms": summarize_samples([r["first_3d_frame_engine_ms"] for r in runs]),
        "first_3d_frame_wall_ms": summarize_samples([r["first_3d_frame_wall_ms"] for r in runs]),
        "exit_wall_ms": summarize_samples([r["exit_wall_ms"] for r in runs]),
        "phases": {phase: summarize_samples(phase_buckets[phase]) for phase in phase_order},
        "phase_order": phase_order,
    }


def build_cold_warm_comparison(cold_summary, warm_summary):
    def compare_stat(cold_stat, warm_stat):
        if not cold_stat or not warm_stat:
            return None
        c_med = cold_stat["median_ms"]
        w_med = warm_stat["median_ms"]
        delta = round(w_med - c_med, 3)
        speedup = round(c_med / w_med, 3) if w_med > 0 else None
        pct_change = round(100.0 * (w_med - c_med) / c_med, 2) if c_med > 0 else None
        return {
            "cold_median_ms": c_med,
            "warm_median_ms": w_med,
            "delta_ms": delta,
            "speedup": speedup,
            "pct_change": pct_change,
        }

    all_phases = list(dict.fromkeys(cold_summary["phase_order"] + warm_summary["phase_order"]))
    phase_diffs = {}
    for phase in all_phases:
        comp = compare_stat(cold_summary["phases"].get(phase), warm_summary["phases"].get(phase))
        if comp is not None:
            phase_diffs[phase] = comp

    return {
        "first_3d_frame_ms": compare_stat(
            cold_summary["first_3d_frame_ms"], warm_summary["first_3d_frame_ms"]
        ),
        "first_3d_frame_wall_ms": compare_stat(
            cold_summary["first_3d_frame_wall_ms"], warm_summary["first_3d_frame_wall_ms"]
        ),
        "exit_wall_ms": compare_stat(cold_summary["exit_wall_ms"], warm_summary["exit_wall_ms"]),
        "phases": phase_diffs,
    }


def _fmt_ms(val):
    return f"{val:8.1f}" if val is not None else "     n/a"


def format_report_table(map_reports, modes):
    lines = []
    for map_name, entry in map_reports.items():
        lines.append(f"=== {map_name} ===")
        if "cold" in modes and "warm" in modes and "cold" in entry and "warm" in entry:
            cold = entry["cold"]
            warm = entry["warm"]
            comp = entry.get("comparison", {})
            header = (
                f"{'metric':28} {'cold_med':>8} {'cold_p95':>8} {'warm_med':>8} "
                f"{'warm_p95':>8} {'delta':>8} {'speedup':>8}"
            )
            lines.append(header)
            lines.append("-" * len(header))

            def add_both_row(label, c_stat, w_stat, diff):
                if c_stat is None and w_stat is None:
                    return
                c_med = _fmt_ms(c_stat["median_ms"]) if c_stat else _fmt_ms(None)
                c_p95 = _fmt_ms(c_stat["p95_ms"]) if c_stat else _fmt_ms(None)
                w_med = _fmt_ms(w_stat["median_ms"]) if w_stat else _fmt_ms(None)
                w_p95 = _fmt_ms(w_stat["p95_ms"]) if w_stat else _fmt_ms(None)
                delta = f"{diff['delta_ms']:+8.1f}" if diff else "     n/a"
                spd = f"{diff['speedup']:7.2f}x" if (diff and diff["speedup"] is not None) else "     n/a"
                lines.append(f"{label:28} {c_med} {c_p95} {w_med} {w_p95} {delta} {spd}")

            add_both_row(
                "first_3d_frame (total)",
                cold["first_3d_frame_ms"],
                warm["first_3d_frame_ms"],
                comp.get("first_3d_frame_ms"),
            )
            add_both_row(
                "first_3d_frame (wall)",
                cold["first_3d_frame_wall_ms"],
                warm["first_3d_frame_wall_ms"],
                comp.get("first_3d_frame_wall_ms"),
            )
            add_both_row(
                "process_exit (wall)",
                cold["exit_wall_ms"],
                warm["exit_wall_ms"],
                comp.get("exit_wall_ms"),
            )
            all_phases = list(dict.fromkeys(cold["phase_order"] + warm["phase_order"]))
            for phase in all_phases:
                if phase == "first_3d_frame":
                    continue
                add_both_row(
                    f"phase:{phase}",
                    cold["phases"].get(phase),
                    warm["phases"].get(phase),
                    comp.get("phases", {}).get(phase),
                )
        else:
            for mode in modes:
                if mode not in entry:
                    continue
                summary = entry[mode]
                lines.append(f"[{mode}] (n={summary['n']})")
                header = f"{'metric':28} {'median':>8} {'p95':>8} {'min':>8} {'max':>8}"
                lines.append(header)
                lines.append("-" * len(header))

                def add_single_row(label, stat):
                    if stat is None:
                        return
                    lines.append(
                        f"{label:28} {_fmt_ms(stat['median_ms'])} {_fmt_ms(stat['p95_ms'])} "
                        f"{_fmt_ms(stat['min_ms'])} {_fmt_ms(stat['max_ms'])}"
                    )

                add_single_row("first_3d_frame (total)", summary["first_3d_frame_ms"])
                add_single_row("first_3d_frame (wall)", summary["first_3d_frame_wall_ms"])
                add_single_row("process_exit (wall)", summary["exit_wall_ms"])
                for phase in summary["phase_order"]:
                    if phase == "first_3d_frame":
                        continue
                    add_single_row(f"phase:{phase}", summary["phases"].get(phase))

        if "visual_parity" in entry:
            vp = entry["visual_parity"]
            if vp.get("pillow_available"):
                lines.append(
                    f"visual cold(cache=0) vs warm(cache=1): ok={vp['ok']} "
                    f"mean_abs_rgb={vp.get('mean_abs_rgb_0_255')} max_abs_diff={vp.get('max_abs_diff')} "
                    f"identical={vp.get('identical')}"
                )
            else:
                lines.append(f"visual cold vs warm: ok={vp['ok']} ({vp.get('error') or 'byte-identical'})")
        lines.append("")
    return "\n".join(lines)


def build_parser():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument(
        "maps",
        nargs="*",
        help=f"maps to benchmark (default: {', '.join(DEFAULT_MAPS)}; arbitrary maps supported)",
    )
    cli.add_argument(
        "--mode",
        choices=("cold", "warm", "both"),
        default=None,
        help="benchmark mode: cold, warm, or both side-by-side (default: both)",
    )
    cli.add_argument(
        "--cold",
        action="store_true",
        help="measure cold runs only (fresh temp fs_homestatepath per run, empty caches)",
    )
    cli.add_argument(
        "--warm",
        action="store_true",
        help="measure warm runs only (shared temp fs_homestatepath; run 0 warms caches, runs 1..N measured)",
    )
    cli.add_argument(
        "--runs",
        type=int,
        default=5,
        help="measured runs per map per mode (warm adds a run 0 cache warmup before runs 1..N)",
    )
    cli.add_argument("--timeout", type=int, default=60, help="seconds per client invocation")
    cli.add_argument(
        "--build-dir",
        type=Path,
        default=default_build_dir(),
        help="CMake build directory used to locate openmohaa (or set MOHAA_BUILD_DIR)",
    )
    cli.add_argument(
        "--binary",
        type=Path,
        default=None,
        help="path to openmohaa executable (auto-detected from --build-dir if omitted)",
    )
    cli.add_argument("--gamedata", type=Path, default=ROOT.parent / "gamedata")
    cli.add_argument("--output", type=Path, default=None, help="directory for logs, PNGs, and results.json")
    cli.add_argument("--renderer", default="wgpu", help="cl_renderer value (default: wgpu)")
    cli.add_argument("--width", type=int, default=1280, help="headless render width (default: 1280)")
    cli.add_argument("--height", type=int, default=720, help="headless render height (default: 720)")
    cli.add_argument(
        "--game",
        type=int,
        choices=(0, 1, 2),
        default=None,
        help="override com_target_game (0=AA, 1=SH, 2=BT)",
    )
    cli.add_argument("--gametype", type=int, default=None, help="override g_gametype")
    cli.add_argument("--command", default=None, help="override map load command (e.g. spmap, map, devmap)")
    cli.add_argument(
        "--active-action",
        default=DEFAULT_ACTIVE_ACTION,
        help="activeAction command string executed on first active frame",
    )
    cli.add_argument(
        "--dump-png",
        action="store_true",
        help="set MOHAA_WGPU_DUMP_PNG and verify valid non-black rendered frames via Pillow",
    )
    cli.add_argument(
        "--compare-cold-warm",
        action="store_true",
        help="compare cold (r_wgpu_cache 0) vs warm (r_wgpu_cache 1) PNG dumps to verify 0 visual regression",
    )
    cli.add_argument(
        "--max-visual-diff",
        type=float,
        default=5.0,
        help="max allowed mean abs RGB diff (0..255) for --compare-cold-warm (default: 5.0)",
    )
    cli.add_argument(
        "--min-mean-brightness",
        type=float,
        default=5.0,
        help="minimum grayscale mean brightness for non-black frame check (default: 5.0)",
    )
    cli.add_argument(
        "--min-std-brightness",
        type=float,
        default=5.0,
        help="minimum grayscale brightness stddev for non-black frame check (default: 5.0)",
    )
    cli.add_argument(
        "--check-no-windows",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="macOS: verify via CGWindowListCopyWindowInfo that child PID owns 0 visible windows (default: enabled on macOS)",
    )
    cli.add_argument("--set", nargs=2, action="append", default=[], metavar=("CVAR", "VALUE"))
    cli.add_argument("--json-only", action="store_true", help="print JSON report only without ASCII table")
    return cli


def resolve_mode(cli, options):
    if options.mode is not None and (options.cold or options.warm):
        cli.error("cannot combine --mode with --cold or --warm")
    if options.mode is not None:
        return options.mode
    if options.cold and options.warm:
        return "both"
    if options.cold:
        return "cold"
    if options.warm:
        return "warm"
    return "both"


def main():
    cli = build_parser()
    options = cli.parse_args()
    options.mode = resolve_mode(cli, options)
    maps = list(options.maps) if options.maps else list(DEFAULT_MAPS)

    if options.binary is None:
        options.binary = find_client(options.build_dir)
    if options.output is None:
        options.output = options.build_dir / os.environ.get(
            "MOHAA_BENCH_OUTPUT", "client-load-benchmark"
        )
    if min(options.runs, options.timeout, options.width, options.height) < 1:
        cli.error("--runs, --timeout, --width, and --height must be positive")
    if options.max_visual_diff < 0:
        cli.error("--max-visual-diff must be non-negative")
    if options.compare_cold_warm and options.mode != "both":
        cli.error("--compare-cold-warm requires --mode both (or default mode)")
    if options.check_no_windows is True:
        if sys.platform != "darwin":
            cli.error("--check-no-windows is only supported on macOS")
        if Quartz is None and shutil.which("swift") is None:
            cli.error("--check-no-windows requires PyObjC Quartz or swift")
    elif options.check_no_windows is None:
        options.check_no_windows = (
            sys.platform == "darwin"
            and (Quartz is not None or shutil.which("swift") is not None)
        )

    dump_png = options.dump_png or options.compare_cold_warm
    modes = ["cold", "warm"] if options.mode == "both" else [options.mode]

    binary = options.binary.resolve()
    options.output = options.output.resolve()
    options.output.mkdir(parents=True, exist_ok=True)

    all_runs = []
    map_reports = {}
    failures = []

    for map_name in maps:
        map_spec = resolve_map_spec(
            map_name,
            options.gamedata,
            game_override=options.game,
            gametype_override=options.gametype,
            command_override=options.command,
        )
        map_slug = map_name.replace("/", "_")
        entry = map_reports[map_name] = {
            "spec": {"game": map_spec[0], "gametype": map_spec[1], "command": map_spec[2]},
        }

        def log_run(rec):
            all_runs.append(rec)
            f3d = f"{rec['first_3d_frame_ms']:.1f}" if rec["first_3d_frame_ms"] is not None else "n/a"
            extra = []
            if rec["frame_check"] is not None:
                fc = rec["frame_check"]
                if fc.get("pillow_available"):
                    extra.append(f"frame={'ok' if fc['ok'] else 'FAIL'}(mean={fc['mean_brightness']:.1f},std={fc['std_brightness']:.1f})")
                else:
                    extra.append(f"frame={'ok' if fc['ok'] else 'FAIL'}")
            if rec["window_check"] is not None:
                wc = rec["window_check"]
                extra.append(f"windows={wc['visible_window_detections']}/{wc['samples']}({'ok' if wc['ok'] else 'FAIL'})")
            suffix = (" " + " ".join(extra)) if extra else ""
            print(
                f"{map_name:20} {rec['mode']:5} {str(rec['run']):6} "
                f"first3d={f3d:>8}ms exit={rec['exit_wall_ms']:8.1f}ms "
                f"rc={rec['exit']} ok={rec['ok']}{suffix}",
                flush=True,
            )
            if not rec["ok"]:
                failures.append(f"{map_name} {rec['mode']} run {rec['run']}: {'; '.join(rec['failure_reasons'])}")

        cold_measured = []
        warm_measured = []

        if "cold" in modes:
            cold_cache_flag = 0 if options.compare_cold_warm else None
            for n in range(1, options.runs + 1):
                rec = run_once(
                    binary,
                    map_name,
                    map_spec,
                    "cold",
                    n,
                    options,
                    state_dir=None,
                    r_wgpu_cache=cold_cache_flag,
                    dump_png=dump_png,
                )
                log_run(rec)
                if rec["ok"]:
                    cold_measured.append(rec)
            if cold_measured:
                entry["cold"] = summarize_mode_runs(cold_measured)

        if "warm" in modes:
            warm_cache_flag = 1 if options.compare_cold_warm else None
            with tempfile.TemporaryDirectory(prefix=f"mohaa-warm-state-{map_slug}-") as warm_root:
                warm_home = Path(warm_root) / "home"
                warm_state = Path(warm_root) / "state"
                warmup = run_once(
                    binary,
                    map_name,
                    map_spec,
                    "warm",
                    "warmup",
                    options,
                    state_dir=warm_state,
                    home_dir=warm_home,
                    r_wgpu_cache=warm_cache_flag,
                    dump_png=dump_png,
                )
                log_run(warmup)
                if warmup["ok"]:
                    for n in range(1, options.runs + 1):
                        rec = run_once(
                            binary,
                            map_name,
                            map_spec,
                            "warm",
                            n,
                            options,
                            state_dir=warm_state,
                            home_dir=warm_home,
                            r_wgpu_cache=warm_cache_flag,
                            dump_png=dump_png,
                        )
                        log_run(rec)
                        if rec["ok"]:
                            warm_measured.append(rec)
            if warm_measured:
                entry["warm"] = summarize_mode_runs(warm_measured)

        if "cold" in entry and "warm" in entry:
            entry["comparison"] = build_cold_warm_comparison(entry["cold"], entry["warm"])

        if options.compare_cold_warm:
            if cold_measured and warm_measured:
                cold_png = cold_measured[0]["frame_check"]["path"]
                warm_png = warm_measured[0]["frame_check"]["path"]
                vp = compare_cold_warm_pngs(
                    cold_png,
                    warm_png,
                    options.output,
                    map_slug,
                    max_visual_diff=options.max_visual_diff,
                )
                entry["visual_parity"] = vp
                if not vp["ok"]:
                    failures.append(f"{map_name} visual parity failed: {vp.get('error')}")
            else:
                entry["visual_parity"] = {
                    "ok": False,
                    "error": "missing successful cold or warm run for visual comparison",
                }
                failures.append(f"{map_name} visual parity skipped: missing cold or warm run")

    report = {
        "binary": str(binary),
        "gamedata": str(options.gamedata.resolve()),
        "mode": options.mode,
        "runs_per_mode": options.runs,
        "renderer": options.renderer,
        "resolution": [options.width, options.height],
        "headless_env": HEADLESS_ENV,
        "active_action": options.active_action,
        "dump_png": dump_png,
        "compare_cold_warm": options.compare_cold_warm,
        "check_no_windows": options.check_no_windows,
        "summary": map_reports,
        "runs": all_runs,
        "failures": failures,
    }
    results_path = options.output / "results.json"
    results_path.write_text(json.dumps(report, indent=2) + "\n")

    if options.json_only:
        print(json.dumps(report["summary"], indent=2), flush=True)
    else:
        print("\n" + format_report_table(map_reports, modes), flush=True)
        print(f"Results written to {results_path}", flush=True)

    if failures:
        raise SystemExit(
            f"Benchmark failed ({len(failures)} error(s)). See {results_path}:\n  - "
            + "\n  - ".join(failures)
        )


if __name__ == "__main__":
    main()
