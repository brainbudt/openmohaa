"""Capture OpenMoHAA scenes and verify or compare renderers against OpenGL 1.

Requires Pillow on macOS or Linux. Runs in invisible silent headless mode by
default on macOS/Linux (pass --visible, --window-capture, or --fullscreen for
windowed/display captures). Each client uses its own temporary home and command
FIFO. Images are lossless PNGs unless the engine capture itself is JPEG.
Differences include animation and simulation timing.

Use --renderers wgpu for standalone wgpu capture/verification, --renderers opengl1
for engine reference images, or --renderers opengl1 wgpu (default) to compare
both side-by-side. Use --window-capture on macOS to compare both clients when a
renderer lacks framebuffer readback.
"""

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time

from PIL import Image, ImageChops, ImageStat

try:
    import Quartz
except ImportError:
    Quartz = None

ROOT = Path(__file__).resolve().parents[2]
EXE_EXT = ".exe" if os.name == "nt" else ""
SCENES = ("main", "training", "dm/mohdm1")
RENDERERS = ("opengl1", "wgpu")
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


def window_frame(pid, home, width, height):
    """Capture only the test client's window and remove its title bar."""
    query = """
import CoreGraphics
import Foundation
let args = CommandLine.arguments.suffix(3).compactMap { Int($0) }
let (pid, width, height) = (args[0], args[1], args[2])
let windows = CGWindowListCopyWindowInfo([.optionAll, .excludeDesktopElements],
                                         kCGNullWindowID) as! [[String: Any]]
for w in windows where w[kCGWindowOwnerPID as String] as? Int == pid {
    guard let bounds = w[kCGWindowBounds as String] as? [String: Double],
          bounds["Width"] == Double(width), let h = bounds["Height"],
          h >= Double(height), h <= Double(height + 64) else { continue }
    print(w[kCGWindowNumber as String]!)
}
"""
    ids = subprocess.check_output(["swift", "-e", query, str(pid), str(width), str(height)], text=True, timeout=15).split()
    if len(ids) != 1 or not ids[0].isdigit():
        raise RuntimeError(f"expected one game window of the requested size for PID {pid}")
    path = home / "window.png"
    subprocess.run(["screencapture", "-x", "-o", "-l", ids[0], path], check=True, timeout=10)
    with Image.open(path) as img:
        scale, extra = divmod(img.width, width)
        if extra or scale not in (1, 2) or not 0 <= img.height - height * scale <= 64 * scale:
            raise RuntimeError(f"unexpected window dimensions {img.size} for {width}x{height}")
        return img.crop((0, img.height - height * scale, img.width, img.height)).convert("RGB")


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


def capture(args, output, scene, renderer):
    stem = f"{scene.replace('/', '-')}-{renderer}"
    log = output / f"{stem}.log"
    with tempfile.TemporaryDirectory(prefix="mohaa-render-") as tmp:
        home = Path(tmp)
        game = home / "main"
        game.mkdir()
        fifo = game / "control"
        dump = home / "capture.png"
        settings = dict(fs_homepath=home, fs_basepath=args.gamedata.resolve(),
                        com_target_game=0, cl_renderer=renderer, r_fullscreen=int(args.fullscreen), r_mode=-1,
                        r_customwidth=args.width, r_customheight=args.height, cl_playintro=0,
                        com_pipefile=fifo.name, com_ansiColor=0, com_maxfps=60,
                        in_mouse=0, s_volume=0, net_enabled=0, sv_gamespy=0,
                        g_gametype=int(scene.startswith("dm/")), name="RendererTest")
        if scene.startswith("dm/"):
            settings.update(cheats=1, thereisnomonkey=1)
        if args.headless:
            settings.update(
                r_headless=1,
                s_volume=0,
                s_musicvolume=0,
                s_ambientvolume=0,
                in_mouse=0,
                in_nograb=1,
                r_fullscreen=0,
                cl_playintro=0,
            )
        binary = args.binary.resolve()
        cmd = [str(binary)]
        for name, value in settings.items():
            cmd.extend(("+set", name, str(value)))
        if scene != "main":
            cmd.extend(("+devmap" if scene.startswith("dm/") else "+spmap", scene))
        env = os.environ.copy()
        env.pop("MOHAA_WGPU_DUMP_PNG", None)
        if args.headless:
            env.update(HEADLESS_ENV)
        else:
            env.pop("MOHAA_HEADLESS", None)
        if renderer == "wgpu" and not args.window_capture:
            env["MOHAA_WGPU_DUMP_PNG"] = str(dump)
        deadline = time.monotonic() + args.timeout
        window_check = None
        with log.open("wb") as stream:
            start_ns = time.perf_counter_ns()
            proc = subprocess.Popen(cmd, cwd=binary.parent, env=env, stdin=subprocess.DEVNULL,
                                    stdout=stream, stderr=subprocess.STDOUT)
            monitor = NoWindowMonitor(proc, start_ns) if args.check_no_windows else None
            if monitor is not None:
                monitor.start()

            def wait_for(description, check):
                while time.monotonic() < deadline:
                    value = check()
                    if value:
                        return value
                    if proc.poll() is not None:
                        raise RuntimeError(f"client exited {proc.returncode} waiting for {description}")
                    time.sleep(0.1)
                raise RuntimeError(f"timed out waiting for {description}")

            def console():
                return log.read_text(errors="replace")

            try:
                marker = "Common Initialization Complete" if scene == "main" else "CL_InitCGame:"
                wait_for(marker, lambda: fifo.is_fifo() and marker in console())
                fd = os.open(fifo, os.O_WRONLY | os.O_NONBLOCK)
                with os.fdopen(fd, "w", buffering=1) as control:
                    if scene == "main":
                        # Connecting closes the startup console. Cancel locally before any retry.
                        control.write("connect localhost; wait 2; disconnect; wait 30; forcemenu main\n")
                    else:
                        if f"Server: {scene}\n" not in console():
                            raise RuntimeError(f"client did not load {scene}")
                        control.write("wait 30; finishloadingscreen\n")
                        if scene.startswith("dm/"):
                            # Pin the camera to a known spawn for both clients.
                            control.write("wait 300; finishloadingscreen; tele 1232 1568 392; face 0 90 0\n")
                    if scene == "training" and args.training_dialog:
                        wait_for("guard tower instruction", lambda: "Use your mouse to look at each of the four guard towers." in console())
                        control.write("wait 2; cl_renderer\n")
                    else:
                        control.write("wait 120; cl_renderer\n")
                    if scene == "main":
                        control.write("setreturnmenu; ui_returnmenu\n")
                    else:
                        control.write("viewpos\n")
                    control.write("echo RENDER_CAPTURE_READY\n")
                    wait_for("settled scene", lambda: "RENDER_CAPTURE_READY" in console())
                    trace = console()
                    if f'"cl_renderer" is:"{renderer}"' not in trace:
                        raise RuntimeError("renderer selection was not confirmed")
                    if scene == "main" and '"ui_returnmenu" is:"main"' not in trace:
                        raise RuntimeError("main menu was not active")
                    poses = re.findall(r"^\((-?\d+) (-?\d+) (-?\d+)\) : (-?\d+)$", trace, re.M)
                    pose = list(map(int, poses[-1])) if poses else None
                    if scene != "main" and not pose:
                        raise RuntimeError("client did not report a map camera")
                    if scene.startswith("dm/") and (pose[:2] != [1232, 1568] or pose[3] != 90):
                        raise RuntimeError(f"DM camera command did not take effect: {pose}")
                    if args.window_capture:
                        img = window_frame(proc.pid, home, args.width, args.height)
                        source = "macOS window"
                    else:
                        # An autosave can itself request screenshot or a PNG dump before this point.
                        shots = game / "screenshots"
                        prior = set(shots.glob("*"))
                        before = dump.stat().st_mtime_ns if dump.exists() else None
                        command = "screenshotJPEG" if args.jpeg else "screenshot"
                        control.write(f"{command} silent\n")

                        def read_frame():
                            files = sorted(set(shots.glob("*")) - prior)
                            if dump.exists() and dump.stat().st_mtime_ns != before:
                                files.append(dump)
                            for file in files:
                                if file.suffix.lower() in (".tga", ".jpg", ".jpeg", ".png"):
                                    try:
                                        with Image.open(file) as img:
                                            return img.convert("RGB"), file.suffix.lower()
                                    except OSError:
                                        continue  # The renderer may still be writing the image.

                        img, source = wait_for(f"{command} or a fresh MOHAA_WGPU_DUMP_PNG", read_frame)
                    control.write("quit\n")
                    if proc.wait(timeout=10):
                        raise RuntimeError(f"client exited {proc.returncode}")
            finally:
                if proc.poll() is None:
                    proc.kill()
                proc.wait()
                if monitor is not None:
                    window_check = monitor.finish()
        if window_check is not None and not window_check["ok"]:
            raise RuntimeError(f"window check failed: {window_check['error']}")
    img.save(output / f"{stem}.png")
    row = {"capture": source, "headless": bool(args.headless), "size": img.size, "camera_xyz_yaw": pose}
    if window_check is not None:
        row["window_check"] = window_check
    return img, row


def pixel_metrics(img):
    # RGB min == 255 iff all three channels are white, max == 0 iff all are black.
    r, g, b = img.split()
    white = ImageChops.darker(ImageChops.darker(r, g), b).histogram()[255]
    black = ImageChops.lighter(ImageChops.lighter(r, g), b).histogram()[0]
    pixels = img.width * img.height
    gray_stat = ImageStat.Stat(img.convert("L"))
    return {
        "white_pct": 100 * white / pixels,
        "black_pct": 100 * black / pixels,
        "mean_brightness": round(float(gray_stat.mean[0]), 3),
        "std_brightness": round(float(gray_stat.stddev[0]), 3),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--build-dir", type=Path, default=default_build_dir(),
                        help="CMake build directory used to locate the client binary (or set MOHAA_BUILD_DIR)")
    parser.add_argument("--binary", type=Path, default=None,
                        help="path to openmohaa executable (auto-detected from --build-dir if omitted)")
    parser.add_argument("--gamedata", type=Path, default=ROOT.parent / "gamedata")
    parser.add_argument("--output", type=Path, default=None)
    parser.add_argument("--renderers", nargs="+", choices=RENDERERS, default=RENDERERS)
    parser.add_argument("--scenes", nargs="+", choices=SCENES, default=SCENES)
    parser.add_argument("--width", type=int, default=1280)
    parser.add_argument("--height", type=int, default=720)
    parser.add_argument("--fullscreen", action="store_true",
                        help="use the full display for ultrawide HUD checks (incompatible with --window-capture)")
    parser.add_argument("--training-dialog", action="store_true", help="capture training when the tower instruction appears")
    parser.add_argument("--timeout", type=int, default=60, help="seconds per client")
    parser.add_argument("--jpeg", action="store_true", help="use screenshotJPEG instead of lossless screenshot")
    parser.add_argument("--window-capture", action="store_true",
                        help="capture both renderers via macOS WindowServer (requires screen recording access and Swift)")
    mode_group = parser.add_mutually_exclusive_group()
    mode_group.add_argument(
        "--headless",
        dest="headless",
        action="store_true",
        default=None,
        help="run client in invisible silent headless mode (default on macOS/Linux unless --visible, --window-capture, or --fullscreen is passed)",
    )
    mode_group.add_argument(
        "--visible",
        dest="headless",
        action="store_false",
        help="run client with a visible window instead of headless mode",
    )
    parser.add_argument(
        "--check-no-windows",
        action=argparse.BooleanOptionalAction,
        default=None,
        help="macOS: verify via CGWindowListCopyWindowInfo that child PID owns 0 visible windows (default: enabled in headless mode on macOS)",
    )
    args = parser.parse_args()
    if args.binary is None:
        args.binary = find_client(args.build_dir)
    if args.output is None:
        args.output = args.build_dir / "renderer-comparisons"
    if os.name == "nt":
        parser.error("compare_renderers.py requires POSIX FIFOs (macOS or Linux)")
    if args.headless is True and (args.window_capture or args.fullscreen):
        parser.error("--headless is incompatible with --window-capture and --fullscreen")
    if args.headless is None:
        args.headless = (
            sys.platform in ("darwin", "linux")
            and not args.window_capture
            and not args.fullscreen
        )
    if args.check_no_windows is True:
        if not args.headless:
            parser.error("--check-no-windows requires --headless mode")
        if sys.platform != "darwin":
            parser.error("--check-no-windows is only supported on macOS")
        if Quartz is None and shutil.which("swift") is None:
            parser.error("--check-no-windows requires PyObjC Quartz or swift")
    elif args.check_no_windows is None:
        args.check_no_windows = (
            sys.platform == "darwin"
            and bool(args.headless)
            and (Quartz is not None or shutil.which("swift") is not None)
        )
    if args.window_capture and (sys.platform != "darwin" or args.jpeg or args.fullscreen):
        parser.error("--window-capture requires macOS windowed mode and is incompatible with --jpeg or --fullscreen")
    if min(args.width, args.height, args.timeout) < 1:
        parser.error("dimensions and timeout must be positive")
    args.output.mkdir(parents=True, exist_ok=True)
    output = Path(tempfile.mkdtemp(prefix="run-", dir=args.output.resolve()))
    print(output, flush=True)
    results = {}
    failed = False
    for scene in args.scenes:
        rows = results[scene] = {}
        baseline = None
        for renderer in sorted(dict.fromkeys(args.renderers), key=lambda r: r != "opengl1"):
            try:
                img, row = capture(args, output, scene, renderer)
                rows[renderer] = row
                row.update(pixel_metrics(img))
                if renderer == "opengl1":
                    baseline = img
                elif baseline is not None:
                    pos = row["camera_xyz_yaw"]
                    ref = rows["opengl1"]["camera_xyz_yaw"]
                    # Stationary eye height oscillates slightly with idle animation.
                    different_view = pos and (pos[:2] != ref[:2] or pos[3] != ref[3] or abs(pos[2] - ref[2]) > 3)
                    if img.size != baseline.size or different_view:
                        raise RuntimeError("reference and candidate dimensions or camera differ")
                    pair = Image.new("RGB", (2 * img.width, img.height))
                    pair.paste(baseline)
                    pair.paste(img, (img.width, 0))
                    pair.save(output / f"{scene.replace('/', '-')}-opengl1-vs-{renderer}.png")
                    diff = ImageStat.Stat(ImageChops.difference(baseline, img)).mean
                    row["mean_abs_rgb_0_255"] = sum(diff) / 3
                else:
                    if not args.fullscreen and img.size != (args.width, args.height):
                        raise RuntimeError(f"unexpected standalone {renderer} frame size {img.size} for {args.width}x{args.height}")
                    if row["mean_brightness"] <= 5.0 or row["std_brightness"] <= 5.0:
                        raise RuntimeError(
                            f"standalone {renderer} captured a black or flat frame "
                            f"(mean={row['mean_brightness']:.2f}, std={row['std_brightness']:.2f})"
                        )
            except (OSError, RuntimeError, subprocess.SubprocessError) as exc:
                rows.setdefault(renderer, {})["error"] = str(exc)
                failed = True
            print(scene, renderer, rows[renderer], flush=True)
            (output / "results.json").write_text(json.dumps(results, indent=2) + "\n")
    raise SystemExit(int(failed))


if __name__ == "__main__":
    main()
