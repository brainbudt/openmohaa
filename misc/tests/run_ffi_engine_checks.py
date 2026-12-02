"""Compare Huffman wire data and PK3 reads in two built Unix Makefiles server trees."""

import argparse
from pathlib import Path
import shlex
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[2]
CASES = [(0, r"/MaPs\M3L1A.BSP"), (2, "maps/e1l4.bsp")]
PREFIXES = ("Huffman parity:", "PACK DATA ", "PACK CHECKSUMS ", "PACK PURE ", "PACK REF ", "PK3 whole ")


def instrument_main(destination):
    source = (ROOT / "code/sys/sys_main.c").read_text()
    for anchor, replacement in [
        ("int main( int argc, char **argv )", "extern void run_ffi_engine_checks(void);\n\nint main( int argc, char **argv )"),
        ("Com_Init( commandLine );", 'Com_Init( commandLine );\n\tCmd_AddCommand("ffi_checks", run_ffi_engine_checks);'),
    ]:
        if source.count(anchor) != 1:
            raise SystemExit(f"Cannot instrument sys_main.c at {anchor}")
        source = source.replace(anchor, replacement)
    destination.write_text(source)


def link_checks(build, work, main_source, rust):
    target = build / "CMakeFiles/omohaaded.dir"
    flags = dict(line.split(" = ", 1) for line in (target / "flags.make").read_text().splitlines() if " = " in line)
    cache = dict(line.split("=", 1) for line in (build / "CMakeCache.txt").read_text().splitlines()
                 if "=" in line and not line.startswith(("//", "#")))
    with_rust = "-DUSE_RUST_CORE=1" in shlex.split(flags["CXX_DEFINES"])
    if with_rust != rust:
        raise SystemExit(f"Expected USE_RUST_CORE={'ON' if rust else 'OFF'} in {build}")

    objects = []
    for lang, source in [("C", main_source), ("CXX", Path(__file__).with_name("ffi_engine_checks.cpp").resolve())]:
        obj = work / (source.stem + ".o")
        args = [cache.get(f"CMAKE_{lang}_COMPILER:FILEPATH") or cache[f"CMAKE_{lang}_COMPILER:STRING"]]
        for setting in ("DEFINES", "INCLUDES", "FLAGS"):
            args.extend(shlex.split(flags[f"{lang}_{setting}"]))
        subprocess.run([*args, "-I", ROOT, "-I", ROOT / "code/sys", "-c", source, "-o", obj], cwd=build, check=True)
        objects.append(str(obj))

    link = shlex.split((target / "link.txt").read_text())
    index = next(i for i, arg in enumerate(link) if arg.endswith("/sys_main.c.o"))
    link[index:index + 1] = objects
    dest = link.index("-o") + 1
    runtime = (build / link[dest]).parent
    exe = work / "omohaaded-checks"
    link[dest] = str(exe)
    subprocess.run(link, cwd=build, check=True)
    return exe, runtime


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--baseline", type=Path, default=ROOT / "build-baseline")
    cli.add_argument("--rust", type=Path, default=ROOT / "build-rust")
    cli.add_argument("--gamedata", type=Path, default=ROOT.parent / "gamedata")
    cli.add_argument("--output", type=Path, default=ROOT / "build-rust/ffi-engine-checks")
    cli.add_argument("--timeout", type=int, default=20)
    args = cli.parse_args()
    args.output.mkdir(exist_ok=True, parents=True)
    signatures = {}
    with tempfile.TemporaryDirectory(prefix="mohaa-ffi-") as tmp:
        work = Path(tmp)
        main_source = work / "sys_main_with_ffi_checks.c"
        instrument_main(main_source)
        for label, build in [("baseline", args.baseline), ("rust", args.rust)]:
            exe, runtime = link_checks(build.resolve(), work, main_source, label == "rust")
            for game, path in CASES:
                log = args.output / f"{label}-{game}.log"
                with tempfile.TemporaryDirectory(prefix="mohaa-home-") as home, log.open("wb") as stream:
                    result = subprocess.run([exe, "+set", "fs_basepath", args.gamedata.resolve(),
                                             "+set", "fs_homepath", home, "+set", "net_enabled", "0",
                                             "+set", "com_target_game", str(game), "+ffi_checks", path, "+quit"],
                                            stdout=stream, stderr=subprocess.STDOUT, cwd=runtime, timeout=args.timeout)
                lines = [line for line in log.read_text(errors="replace").splitlines() if line.startswith(PREFIXES)]
                if result.returncode or len(lines) != len(PREFIXES) or not all(
                    line.startswith(prefix) for line, prefix in zip(lines, PREFIXES)
                ):
                    raise SystemExit(f"{label}, game {game}: incomplete checks (exit {result.returncode}). See {log}")
                if label == "baseline":
                    signatures[game] = lines
                elif signatures[game] != lines:
                    raise SystemExit(f"Engine signatures differ for game {game}. See {log} and {args.output / f'baseline-{game}.log'}")
                print(f"{label}, game {game}: {log}")


if __name__ == "__main__":
    main()
