#!/usr/bin/env python3
"""Measure SDL-to-NPC reaction latency in a windowed macOS single-player game.

Requires Pillow, Apple Clang and the matching CMake Unix Makefiles build tree.
Each shot starts a fresh client to isolate ammo, corpses and mission state.
The test tags the first weighted death pose and attached firing pistol with
distinct materials and verifies both in same-frame renderer captures. Capture
and presentation instrumentation are included in the observed latency. Probe
translation units are compiled from stdin and relinked in a TemporaryDirectory.
Metal presentedTime and probe timestamps use Core Animation's host clock.
OpenGL reports EndFrame return. Its scanout time is unknown.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from dataclasses import dataclass
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import signal
import statistics
import struct
import subprocess
import sys
import tempfile
import time
import zipfile
from typing import NamedTuple

from PIL import Image, ImageChops

ROOT = Path(__file__).resolve().parents[2]
EXE_EXT = ".exe" if os.name == "nt" else ""
SHLIB_EXT = ".dylib" if sys.platform == "darwin" else (".dll" if os.name == "nt" else ".so")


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
PRELUDE = """
#ifdef __cplusplus
extern "C" {
#endif
extern int hp_frame, hp_shot, hp_target, hp_capture, hp_gun_frame, hp_killed;
void hp_mark(const char *, const char *, ...);
#ifdef __cplusplus
}
#endif
"""
# Match the version's actual hot paths. Fail at build time on source drift.
def instrument(path, source):
    def after(anchor, extra):
        nonlocal source
        if source.count(anchor) != 1:
            raise ValueError(f"{path}: expected one occurrence of {anchor!r}")
        source = source.replace(anchor, anchor + "\n" + extra)

    if path == "sdl/sdl_input.c":
        after("in_eventTime = (int)(e.common.timestamp + eventClockOffset);", """
        if (e.type == SDL_MOUSEBUTTONDOWN && (e.button.which >> 16) == 0x4849) {
            hp_shot = e.button.which & 65535;
            hp_mark("sdl", "%d", com_unfocused->integer);
        }""")
    elif path == "client/cl_input.cpp":
        after("CL_CmdButtons( &cmd );", 'if (cmd.buttons & BUTTON_ATTACKLEFT) hp_mark("cmd", "");')
    elif path == "client/cl_scrn.cpp":
        after("void SCR_SimpleUpdateScreen( void ) {", "++hp_frame;")
        anchor = "if( com_speeds->integer ) {\n\t\tre.EndFrame"
        if source.count(anchor) != 1:
            raise ValueError("unexpected EndFrame call site")
        source = source.replace(anchor, """
            if (hp_capture) {
                Cmd_ExecuteString(va("screenshot hit_%d_%d", hp_shot, hp_frame));
                hp_capture = 0;
            }
        """ + anchor)
        after("re.EndFrame( NULL, NULL );\n\t}", 'hp_mark("end", "");')
    elif path == "fgame/player_util.cpp":
        after("void Player::SpawnActor(Event *ev)\n{", """
        static EntityPtr target;
        if (!ev->GetString(1).icmp("latency_aim")) {
            if (target) {
                target->health = 1;
                hp_capture = 1;
                // Hold this actor's idle pose while sighting. The normal
                // killed handler resumes it before starting the death state.
                Event hold("pauseanims");
                hold.AddInteger(1);
                target->ProcessEvent(hold);
                Vector center;
                if (!target->GetTag("Bip01 Spine1", &center)) return;
                Vector eye = EyePosition();
                bool clear = false;
                Vector aim;
                for (int height : {0, -3, 3, -6, 6}) {
                    aim = center + Vector(0, 0, height);
                    Vector across(eye.y - aim.y, aim.x - eye.x, 0);
                    across.normalize();
                    clear = true;
                    for (int y : {-3, 0, 3}) for (int z : {-3, 0, 3}) {
                        Vector offset = aim + across * y + Vector(0, 0, z) - eye;
                        trace_t hit = G_Trace(eye, vec_zero, vec_zero, eye + offset * 2,
                                              this, MASK_SHOT_TRIG, false, "hit test setup", true);
                        if (hit.entityNum != target->entnum || hit.location < HITLOC_TORSO_UPPER ||
                            hit.location > HITLOC_TORSO_LOWER) clear = false;
                    }
                    if (clear) break;
                }
                if (!clear) {
                    gi.Printf("LATENCY_AIM_BLOCKED: no clear sightline to the torso\\n");
                    return;
                }
                SetViewAngles((aim - eye).toAngles());
                gi.Printf("LATENCY_AIM %d %f\\n", target->entnum, target->health);
            }
            return;
        }
        hp_shot = 0; hp_killed = 0;

        """)
        after("ent = (Entity *)cls->newInstance();\n    e   = new Event(EV_Model);",
              "target = ent; hp_target = ent->entnum;")
        spawn = source.index("void Player::SpawnActor")
        part = source[spawn:]
        anchor = "v = origin + (forward + up) * 40;"
        if part.count(anchor) != 1:
            raise ValueError("unexpected actor spawn origin")
        part = part.replace(anchor, "v = origin + forward * 100 + up * 24;")
        # Present the back of the torso to keep arms and the slung gun off the ray.
        source = source[:spawn] + part.replace("e->AddFloat(v[1]);", "e->AddFloat(v[1] + 180);", 1)
    elif path == "fgame/weapon.cpp":
        after("void Weapon::Shoot(Event *ev)\n{",
              'if (owner && owner->entnum == 0) hp_mark("shoot", "%s", model.c_str());')
        anchor = "                BulletAttack("
        if source.count(anchor) != 1:
            raise ValueError("BulletAttack call site has changed")
        source = source.replace(anchor, '                if (owner && owner->entnum == 0) hp_mark("bullet", "");\n' + anchor)
    elif path == "fgame/sentient.cpp":
        source = source.replace("        health -= damage;", "        float hp_previous_health = health;\n        health -= damage;")
        after("health -= damage;", """
        if (attacker && attacker->entnum == 0 && entnum == hp_target)
            hp_mark("damage", "%d %s %.6g %.6g %.6g %d", entnum, getClassname(),
                    hp_previous_health, health, damage, location);""")
    elif path == "fgame/actor.cpp":
        after("void Actor::EventKilled(Event *ev)\n{", """
        if (entnum == hp_target) {
            Event resume("pauseanims");
            resume.AddInteger(0);
            ProcessEvent(resume);
        }""")
        after("SetThinkState(THINKSTATE_KILLED, THINKLEVEL_KILLED);",
              'if (entnum == hp_target) { hp_killed = hp_shot; hp_mark("killed", "%d %.6g", entnum, health); }')
    elif path == "cgame/cg_viewmodelanim.c":
        after('pszAnimSuffix = "fire";', 'hp_mark("vm", "");')
    elif path == "cgame/cg_modelanim.c":
        anchor = "cgi.R_AddRefEntityToScene(&model, s1->parent);"
        if source.count(anchor) != 1:
            raise ValueError("unexpected model submission call site")
        source = source.replace(anchor, r"""
            // Replace only the test model's material. Native skinning, pose,
            // depth testing, later draws and HUD occlusion remain in effect.
            static int gunShot, targetShot;
            static qhandle_t gunInk, targetInk;
            if (hp_target >= 0 && !gunInk) {
                gunInk = cgi.R_RegisterShader("textures/hit_probe/gun");
                targetInk = cgi.R_RegisterShader("textures/hit_probe/target");
            }
            if (hp_shot && (s1->number == hp_target || (model.renderfx & RF_FIRST_PERSON))) {
                for (int j = 0; j < MAX_FRAMEINFOS; ++j) {
                    frameInfo_t f = model.frameInfo[j];
                    if (f.weight <= 0 || f.index < 0 || f.index >= model.tiki->a->num_anims) continue;
                    const char *name = cgi.Anim_NameForNum(model.tiki, f.index);
                    if (!name) continue;
                    if (s1->number == hp_target && hp_killed == hp_shot &&
                        targetShot != hp_shot && strstr(name, "death")) {
                        targetShot = hp_shot;
                        model.customShader = targetInk;
                        hp_capture = 1;
                        hp_mark("target_pose", "%d %s %.6g %.6g", s1->number, name, f.weight, f.time);
                    }
                    if ((model.renderfx & RF_FIRST_PERSON) && gunShot != hp_shot && strstr(name, "_fire")) {
                        gunShot = hp_shot;
                        hp_gun_frame = hp_frame;
                        hp_mark("gun_pose", "%d %s %.6g %.6g", s1->number, name, f.weight, f.time);
                    }
                }
            }
            if (hp_shot && hp_gun_frame == hp_frame && s1->parent == cg.snap->ps.clientNum &&
                strstr(model.tiki->name, "colt45")) {
                model.customShader = gunInk;
                hp_capture = 1;
                hp_mark("gun_mesh", "%d %s", s1->number, model.tiki->name);
            }
        """ + anchor)
    elif path == "cgame/cg_snapshot.c":
        for stage, snap, anchor in (("next", "snap", "cg.nextSnap = snap;"),
                                    ("promote", "cg.snap", "cg.snap  = cg.nextSnap;")):
            after(anchor, f"""
            hp_mark("{stage}_time", "%d", {snap}->serverTime);
            if (hp_shot) for (int i = 0; i < {snap}->numEntities; i++) {{
                entityState_t *s = &{snap}->entities[i];
                if (s->number != hp_target) continue;
                dtiki_t *tik = cgi.R_Model_GetHandle(cgs.model_draw[s->modelindex]);
                if (!tik) continue;
                for (int slot = 0; slot < MAX_FRAMEINFOS; ++slot) {{
                    frameInfo_t f = s->frameInfo[slot];
                    if (f.weight <= 0 || f.index < 0 || f.index >= tik->a->num_anims) continue;
                    const char *name = cgi.Anim_NameForNum(tik, f.index);
                    if (name && strstr(name, "death"))
                        hp_mark("{stage}", "%d %s %.5f %.5f", {snap}->serverTime, name, f.weight, f.time);
                }}
            }}""")
    return PRELUDE + source


UNITS = {
    "openmohaa": ("sdl/sdl_input.c", "client/cl_input.cpp", "client/cl_scrn.cpp"),
    "game": ("fgame/player_util.cpp", "fgame/weapon.cpp", "fgame/sentient.cpp", "fgame/actor.cpp"),
    "cgame": ("cgame/cg_viewmodelanim.c", "cgame/cg_modelanim.c", "cgame/cg_snapshot.c"),
}


def command(args, **kwargs):
    result = subprocess.run(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, **kwargs)
    if result.returncode:
        raise RuntimeError(f"{args[0]} exited {result.returncode}\n{result.stdout[-3500:]}")


def parse_cmake_cache(path):
    cache = {}
    for line in path.read_text().splitlines():
        if "=" in line and not line.startswith(("//", "#")):
            key, value = line.split("=", 1)
            cache[key] = value
    return cache


def build_probe(binary, tmp):
    if sys.platform != "darwin":
        raise RuntimeError("hit_latency_probe.c uses macOS QuartzCore/Metal hooks and currently requires macOS")
    build = next((p for p in binary.parents if (p / "CMakeCache.txt").is_file()), None)
    if not build or not binary.is_file():
        raise ValueError("provide a built client inside its CMake build directory")
    cache_text = (build / "CMakeCache.txt").read_text()
    if f"CMAKE_HOME_DIRECTORY:INTERNAL={ROOT}\n" not in cache_text:
        raise ValueError("the supplied client must come from this source checkout")
    cache = parse_cmake_cache(build / "CMakeCache.txt")
    cc = cache.get("CMAKE_C_COMPILER:FILEPATH") or cache.get("CMAKE_C_COMPILER:STRING") or "cc"
    cxx = cache.get("CMAKE_CXX_COMPILER:FILEPATH") or cache.get("CMAKE_CXX_COMPILER:STRING") or "c++"

    bindir = tmp / "bin"
    bindir.mkdir()
    for path in binary.parent.glob(f"*{SHLIB_EXT}"):
        shutil.copy2(path, bindir / path.name)
    sdl_headers = sorted((ROOT / "code/thirdparty").glob("SDL2-*/include"))
    if not sdl_headers:
        raise RuntimeError("could not locate vendored SDL2 headers under code/thirdparty")
    sdl_libs = sorted(bindir.glob(f"*SDL2*{SHLIB_EXT}*"))
    if not sdl_libs:
        raise RuntimeError(f"could not locate SDL2 shared library ({SHLIB_EXT}) alongside {binary}")
    lib = bindir / f"hit{SHLIB_EXT}"
    command([cc, "-dynamiclib", "-fblocks", "-install_name", str(lib), "-I", str(sdl_headers[0]),
             str(Path(__file__).with_name("hit_latency_probe.c")), str(sdl_libs[0]),
             "-framework", "QuartzCore", "-framework", "Foundation", "-o", str(lib)])

    def build_module(module):
        base = build / f"CMakeFiles/{module}.dir"
        if not (base / "flags.make").is_file() or not (base / "link.txt").is_file():
            raise RuntimeError(f"expected Unix Makefiles build metadata in {base}")
        flags = (base / "flags.make").read_text()
        link = shlex.split((base / "link.txt").read_text())
        if module == "openmohaa" and (build / link[link.index("-o") + 1]).resolve() != binary:
            raise ValueError("--binary must select the client linked by this CMake tree")
        for path in UNITS[module]:
            src = ROOT / "code" / path
            cpp = src.suffix == ".cpp"
            lang = "CXX" if cpp else "C"
            opts = []
            for group in ("DEFINES", "INCLUDES", "FLAGS"):
                opts += shlex.split(re.search(rf"^{lang}_{group} = (.*)$", flags, re.M)[1])
            obj = tmp / (src.name + ".o")
            command([cxx if cpp else cc, *opts, "-iquote", str(src.parent), "-x", "c++" if cpp else "c",
                     "-c", "-", "-o", str(obj)], cwd=build, input=instrument(path, src.read_text()))
            link[link.index(f"CMakeFiles/{module}.dir/code/{path}.o")] = str(obj)
        out_name = (module + EXE_EXT) if module == "openmohaa" else (module + SHLIB_EXT)
        link[link.index("-o") + 1] = str(bindir / out_name)
        command([*link, str(lib)], cwd=build)

    with ThreadPoolExecutor(max_workers=3) as pool:
        list(pool.map(build_module, UNITS))
    return bindir / ("openmohaa" + EXE_EXT)


@dataclass(frozen=True)
class Case:
    game: int
    renderer: str
    sv_fps: int
    snaps: int
    map: str


def ink_pixels(path):
    with Image.open(path) as image:
        rgb = image.convert("RGB")
        w, h = rgb.size
        if (w, h) not in ((640, 480), (1280, 960)):
            raise ValueError(f"unexpected framebuffer size {w}x{h}")
        # The target is centered. The pistol is attached to the local player.
        def count(region, absent, positive1, positive2):
            channels = rgb.crop(region).split()
            missing = channels[absent].point(lambda x: 255 if x == 0 else 0)
            present = ImageChops.darker(channels[positive1], channels[positive2])
            return sum(ImageChops.darker(missing, present).histogram()[6:])
        return {"target": count((w // 4, h // 6, 3 * w // 4, 5 * h // 6), 1, 0, 2),
                "gun": count((0, h // 2, w, h), 0, 1, 2)}


class TraceEvent(NamedTuple):
    stage: str
    frame: int
    time: float
    details: list[str]


def parse_shot(log, shot, target, metal, shots_dir, baseline):
    events = []
    for line in log.splitlines():
        fields = line.split()
        if len(fields) >= 5 and fields[:2] == ["HIT", str(shot)]:
            events.append(TraceEvent(fields[4], int(fields[2]), float(fields[3]), fields[5:]))
    def select(stage):
        return [e for e in events if e.stage == stage]
    def first(stage):
        matched = select(stage)
        if not matched:
            raise ValueError(f"missing {stage}")
        return matched[0]
    def endpoint(event, stage):
        matches = [e for e in select(stage) if e.frame == event.frame]
        if len(matches) != 1 or matches[0].time < event.time:
            raise ValueError(f"expected one {stage} for frame {event.frame}")
        return matches[0]

    push, sdl, cmd, shoot, bullet, damage, killed = map(first, ("push", "sdl", "cmd", "shoot", "bullet", "damage", "killed"))
    if push.details != ["1"] or sdl.details != ["0"]:
        raise ValueError("SDL injection failed or window lacks focus")
    if len(select("bullet")) != 1 or len(select("damage")) != 1:
        raise ValueError("expected exactly one player bullet and one target damage event")
    ent, classname, before, immediate, amount, location = damage.details
    after = float(killed.details[1])
    if not (int(ent) == target == int(killed.details[0]) and float(before) > after == 0
            and float(immediate) < float(before) and float(amount) > 0):
        raise ValueError("target identity or health check failed")

    model, gun, vm = map(first, ("target_pose", "gun_pose", "vm"))
    if int(model.details[0]) != target or first("gun_mesh").frame != gun.frame:
        raise ValueError("target or attached pistol mismatch")
    next_state = next((e for e in select("next") if e.details[1] == model.details[1]
                       and killed.time <= e.time <= model.time), None)
    if not next_state:
        raise ValueError("target pose does not match a post-damage snapshot")
    promoted = next((e for e in select("promote") if e.details[:2] == next_state.details[:2]), None)
    if not promoted:
        raise ValueError("missing promotion of the same snapshot")
    if not push.time <= sdl.time <= cmd.time <= shoot.time <= bullet.time <= damage.time <= killed.time <= model.time:
        raise ValueError("noncausal target trace")
    if not cmd.time <= vm.time <= gun.time or int(location) not in (3, 4, 5):
        raise ValueError(f"unmatched gun pose or non-torso hit (location {location})")
    counts = {}
    base = ink_pixels(baseline)
    for name, pose in (("target", model), ("gun", gun)):
        path = shots_dir / f"hit_{shot}_{pose.frame}.tga"
        counts[name] = ink_pixels(path)[name]
        if counts[name] < max(base[name] + 512, 3 * base[name]):
            raise ValueError(f"{name} pixels missing from frame {pose.frame}: {counts[name]} vs {base[name]}")
    stages = dict(t_click_sdl=sdl, t_usercmd=cmd, t_weapon_shoot=shoot, t_bullet=bullet,
                  t_target_damage=damage, t_target_reaction_server=killed,
                  t_client_viewmodel_fire=vm, t_client_hit_snap_next=next_state,
                  t_client_hit_snap_promoted=promoted, t_gun_endframe=endpoint(gun, "end"),
                  t_target_endframe=endpoint(model, "end"))
    if metal:
        stages.update(t_gun_presented=endpoint(gun, "present"), t_target_presented=endpoint(model, "present"))
    stages["t_client_hit_rendered"] = stages["t_target_presented" if metal else "t_target_endframe"]
    stages["t_client_gun_rendered"] = stages["t_gun_presented" if metal else "t_gun_endframe"]
    snap_times = [int(e.details[0]) for e in select("next_time")]
    snap_deltas = [b - a for a, b in zip(snap_times, snap_times[1:])]
    if not snap_deltas:
        raise ValueError("insufficient snapshots to verify cadence")
    return dict(shot=shot, snapshot_interval_ms=statistics.median(snap_deltas), target=target, classname=classname, weapon=shoot.details[0],
                health_before=float(before), health_after=after, damage=float(amount), hit_location=int(location),
                visible_pixels=counts, baseline_pixels=base, reaction=model.details[1], gun_animation=gun.details[1], snapshot_time=int(next_state.details[0]),
                gun_frame=gun.frame, target_frame=model.frame, injection_host_ms=push.time,
                ms=dict(t_injection=0.0, **{k: round(e.time - push.time, 4) for k, e in stages.items()}))


def run(binary, data, home, case, shot, maxfps):
    log = home / "console"
    input_pipe = home / "clicks"
    os.mkfifo(input_pipe)
    fifo = home / ("mainta" if case.game else "main") / "control"
    # Keep the campaign geometry and native actor AI. Replace the mission
    # script in the temporary home so intros cannot attach or disarm the player.
    fifo.parent.mkdir()
    with zipfile.ZipFile(fifo.parent / "zz_hit_fixture.pk3", "w") as fixture:
        for name, bgr in (("gun", (255, 255, 0)), ("target", (255, 0, 255))):
            header = struct.pack("<BBB5xHHHHBB", 0, 0, 2, 0, 0, 4, 4, 24, 0)
            fixture.writestr(f"textures/hit_probe/{name}.tga", header + bytes(bgr) * 16)
        fixture.writestr(f"maps/{case.map}.scr",
                         'main:\nlevel waittill spawn\nsetcvar hitfixture LATENCY_FIXTURE\nend\n')
    settings = dict(fs_basepath=data, fs_homepath=home, fs_homeconfigpath=home,
                    fs_homedatapath=home, fs_homestatepath=home,
                    com_pipefile="control", com_target_game=case.game, cl_renderer=case.renderer,
                    r_fullscreen=0, r_mode=-1, r_customwidth=640, r_customheight=480,
                    g_gametype=0, sv_fps=case.sv_fps, snaps=case.snaps, com_maxfps=maxfps, m_filter=0,
                    net_enabled=0, sv_gamespy=0, cheats=1, thereisnomonkey=1, cl_playintro=0,
                    com_ansiColor=0, s_volume=0, cg_drawviewmodel=2)
    args = [binary]
    for k, v in settings.items():
        args.extend(("+set", k, str(v)))
    args.extend(("+spdevmap", case.map))
    with ExitStack() as stack:
        output = stack.enter_context(log.open("wb"))
        env = dict(os.environ, HIT_INPUT=str(input_pipe), HOME=str(home), TMPDIR=str(home))
        proc = subprocess.Popen(args, cwd=binary.parent, env=env, stdin=subprocess.DEVNULL,
                                stdout=output, stderr=subprocess.STDOUT)
        def stop():
            if proc.poll() is None:
                proc.kill()
            proc.wait()
        stack.callback(stop)

        def console():
            return log.read_text(errors="replace")
        def wait(marker, timeout=12):
            deadline = time.monotonic() + timeout
            while time.monotonic() < deadline:
                trace = console()
                if marker in trace:
                    return trace
                if proc.poll() is not None:
                    break
                time.sleep(.04)
            raise RuntimeError(f"waiting for {marker!r}, client exit={proc.poll()}\n{console()[-1500:]}")

        wait("CL_InitCGame:", 90)
        control = stack.enter_context(os.fdopen(os.open(fifo, os.O_WRONLY | os.O_NONBLOCK), "w", buffering=1))
        clicks = stack.enter_context(os.fdopen(os.open(input_pipe, os.O_WRONLY | os.O_NONBLOCK), "w", buffering=1))
        def send(s):
            control.write(s + "\n")

        time.sleep(1)
        send("hitfixture")
        wait("LATENCY_FIXTURE")
        send("finishloadingscreen; notarget; god; giveweapon weapons/colt45.tik; bind MOUSE1 +attackprimary")
        time.sleep(0.65)
        send(f"useweaponclass pistol; set snaps {case.snaps}")
        time.sleep(1.3)
        check = ("com_target_game", "cl_renderer", "sv_fps", "snaps", "com_maxfps", "m_filter", "r_fullscreen")
        send("; ".join((*check, "echo LATENCY_CONFIG")))
        trace = wait("LATENCY_CONFIG", 30)
        for k in check:
            if f'"{k}" is:"{settings[k]}"' not in trace:
                raise RuntimeError(f"expected {k}={settings[k]}\n{trace[-1000:]}")
        if f"Server: {case.map}\n" not in trace:
            raise RuntimeError("wrong map")
        send("actor human/german_wehrmact_soldier.tik")
        time.sleep(.8)
        send("actor latency_aim")
        time.sleep(.25)
        send(f"echo LATENCY_READY_{shot}_")
        trace = wait(f"LATENCY_READY_{shot}_")
        aims = re.findall(r"^LATENCY_AIM (\d+) ([-.\d]+)", trace, re.M)
        if len(aims) != 1 or float(aims[-1][1]) <= 0:
            raise RuntimeError("failed to prepare a live actor\n" + trace[-1500:])
        # Change click phase relative to both the client and the server tick.
        time.sleep(.015 + (shot * .0073) % .047)
        shots_dir = fifo.parent / "screenshots"
        bases = list(shots_dir.glob("hit_0_*.tga"))
        if len(bases) != 1:
            raise RuntimeError("missing pre-click reference frame")
        baseline, = bases
        clicks.write(f"{shot}\n")
        time.sleep(.85)
        trace = console()
        try:
            row = parse_shot(trace, shot, int(aims[-1][0]), case.renderer == "wgpu", shots_dir, baseline)
        except ValueError as exc:
            lines = [s for s in trace.splitlines() if s.startswith(f"HIT {shot} ")]
            relevant = [s for s in lines if s.split()[4] not in ("model", "end", "present", "next", "promote", "next_time", "promote_time")]
            raise RuntimeError(f"shot {shot}: {exc}; events={relevant}") from exc
        send("quit")
        if proc.wait(timeout=10):
            raise RuntimeError("unclean client exit")
        return row


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--build-dir", type=Path, default=default_build_dir(),
                        help="CMake build directory used to locate the client binary (or set MOHAA_BUILD_DIR)")
    parser.add_argument("--binary", type=Path, default=None,
                        help="path to openmohaa executable (auto-detected from --build-dir if omitted)")
    parser.add_argument("--gamedata", type=Path, default=ROOT.parent / "gamedata")
    parser.add_argument("--game", type=int, choices=(0, 1), default=1)
    parser.add_argument("--map")
    parser.add_argument("--renderer", choices=("wgpu", "opengl1"), default="wgpu")
    parser.add_argument("--shots", type=int, default=6)
    parser.add_argument("--sv-fps", type=int, default=20)
    parser.add_argument("--snaps", type=int, default=20)
    parser.add_argument("--maxfps", type=int, default=125)
    parser.add_argument("--matrix", action="store_true", help="run the four reference configurations")
    parser.add_argument("--json", action="store_true", help="write JSON to stdout and table to stderr")
    parser.add_argument("--output", type=Path, help="save full per-shot JSON")
    args = parser.parse_args()
    if args.binary is None:
        args.binary = find_client(args.build_dir)
    if not 1 <= args.shots <= 65535 or min(args.sv_fps, args.snaps, args.maxfps) < 1:
        parser.error("invalid sample count or rate")
    if args.map and not re.fullmatch(r"[a-zA-Z0-9_/-]+", args.map):
        parser.error("invalid map name")
    cases = ([Case(1, "wgpu", 20, 20, "t1l2"), Case(1, "opengl1", 20, 20, "t1l2"),
              Case(1, "wgpu", 40, 40, "t1l2"), Case(0, "wgpu", 20, 20, "m1l2a")]
             if args.matrix else [Case(args.game, args.renderer, args.sv_fps, args.snaps,
                                       args.map or ("t1l2" if args.game else "m1l2a"))])
    results = []
    with tempfile.TemporaryDirectory(prefix="mohaa-hit-") as directory:
        tmp = Path(directory)
        binary = build_probe(args.binary.resolve(), tmp)
        for case in cases:
            result = dict(vars(case), maxfps=args.maxfps, shots_requested=args.shots, shots=[])
            results.append(result)
            for shot in range(1, args.shots + 1):
                try:
                    with tempfile.TemporaryDirectory(dir=tmp) as home:
                        row = run(binary, args.gamedata.resolve(), Path(home), case, shot, args.maxfps)
                    result["shots"].append(row)
                except (ValueError, RuntimeError, OSError, subprocess.SubprocessError) as exc:
                    result["error"] = f"sample {shot}: {exc}"
                    print(result["error"], file=sys.stderr)
                    break
            rows = result["shots"]
            result["endpoint"] = "Metal presentedTime" if case.renderer == "wgpu" else "OpenGL EndFrame"
            result["median_ms"] = {
                k: round(statistics.median(row["ms"][k] for row in rows), 4) for k in rows[0]["ms"]
            } if rows else {}
    report = json.dumps(results, indent=2)
    if args.output:
        args.output.write_text(report + "\n")
    if args.json:
        print(report)
    stream = sys.stderr if args.json else sys.stdout
    print("game  renderer  Hz/snap  hits  server damage  gun frame  target frame (median ms)  endpoint", file=stream)
    for r in results:
        rows = r["shots"]
        suffix = "presented" if r["renderer"] == "wgpu" else "endframe"
        keys = ("t_target_damage", "t_gun_" + suffix, "t_target_" + suffix)
        ms = "  ".join(f"{r['median_ms'][key]:9.2f}" for key in keys) if rows else "FAILED"
        print(f"{r['game']:4}  {r['renderer']:7}  {r['sv_fps']:2}/{r['snaps']:<3}   {len(rows):3}  {ms}  {r['endpoint']}", file=stream)
    return int(any("error" in r for r in results))


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    try:
        sys.exit(main())
    except (RuntimeError, ValueError, OSError, subprocess.SubprocessError) as error:
        sys.exit(str(error))
