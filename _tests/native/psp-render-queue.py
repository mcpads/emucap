#!/usr/bin/env python3
"""Exercise a built PPSSPP draw context without booting a guest.

Use a Unix Makefiles HEADLESS build. Replace only the entry object in
a temporary link. The original sources, asset tree and binary stay intact.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shlex
import subprocess


def compile_fixture(source, build, output, fixture):
    target = build / "CMakeFiles/PPSSPPHeadless.dir"
    link = shlex.split((target / "link.txt").read_text())
    values = {}
    for line in (target / "flags.make").read_text().splitlines():
        if " = " in line:
            key, value = line.split(" = ", 1)
            values[key] = shlex.split(value)
    flags = [v for k in ("CXX_DEFINES", "CXX_INCLUDES", "CXX_FLAGS") for v in values[k]]
    entry = (source / "headless/Headless.cpp").read_text()
    anchor = "retval = RunTests(graphicsContext, coreParameter, testOptions, testFilenames);"
    if entry.count(anchor) != 1:
        raise RuntimeError("headless entry changed")
    name = "RunFramebufferTest"
    entry = entry.replace("int main(int argc,", f'#include "{fixture.as_posix()}"\nint main(int argc,')
    entry = entry.replace(anchor, f"retval = {name}(graphicsContext->GetDrawContext());")
    unit, obj, exe = [output / p for p in ("entry.cpp", "entry.o", "probe")]
    unit.write_text(entry)
    args = [link[0], *flags, "-I" + str(source / "headless"), "-c", str(unit), "-o", str(obj)]
    subprocess.run(args, cwd=build, check=True)
    old = [i for i, value in enumerate(link) if value.endswith("/headless/Headless.cpp.o")]
    if len(old) != 1 or link.count("-o") != 1:
        raise RuntimeError("unexpected link command")
    # This probe runs outside the source checkout. Keep the same pinned
    # macOS framework relative to its temporary executable.
    sdl = "-Wl,-rpath,@executable_path/../SDL/macOS"
    if sdl in link:
        (output / "macOS").symlink_to(source / "SDL/macOS", target_is_directory=True)
        link[link.index(sdl)] = "-Wl,-rpath,@executable_path/macOS"
    link[old[0]] = str(obj)
    link[link.index("-o") + 1] = str(exe)
    subprocess.run(link, cwd=build, check=True)
    return exe


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("source", "build", "output"):
        parser.add_argument("--" + arg, type=Path, required=True)
    parser.add_argument("--backend", choices=("gles", "vulkan", "d3d11"), required=True)
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, mode=0o700, exist_ok=False)
    source, build = args.source.resolve(), args.build.resolve()
    fixture = Path(__file__).resolve().with_suffix(".cpp")
    exe = compile_fixture(source, build, out, fixture)
    (out / "assets").symlink_to(build / "assets", target_is_directory=True)
    molten = Path("PPSSPPSDL.app/Contents/Frameworks/libMoltenVK.dylib")
    if args.backend == "vulkan" and (build / molten).is_file():
        (out / molten).parent.mkdir(parents=True)
        (out / molten).symlink_to(build / molten)
    home = out / "home"
    home.mkdir(mode=0o700)
    # A positional filename satisfies the argument parser. The patched
    # test entry never loads it or calls the guest execution loop.
    placeholder = out / "unused.elf"
    placeholder.touch()
    env = dict(os.environ, HOME=str(home), XDG_CONFIG_HOME=str(home),
               EMUCAP_PPSSPP_MEMSTICK=str(home / "memstick"), SDL_AUDIODRIVER="dummy")
    proc = subprocess.run([exe, "--graphics=" + args.backend, placeholder],
                          capture_output=True, cwd=out, env=env, timeout=75)
    log = proc.stdout + b"\n" + proc.stderr
    (out / "queue.log").write_bytes(log)
    lines = [s for s in log.decode(errors="replace").splitlines() if s.startswith("attachment-")]
    print("\n".join(lines), flush=True)
    if proc.returncode or "attachment-tests passed" not in lines:
        raise RuntimeError(f"queue probe exited {proc.returncode}, inspect {out / 'queue.log'}")
    if (out / "rejected.ppst").exists():
        raise RuntimeError("unsupported capture published a state file")
    result = {"backend": args.backend, "cases": lines,
              "sha256": {p.name: hashlib.sha256(p.read_bytes()).hexdigest()
                         for p in (fixture, exe, out / "entry.cpp", out / "queue.log")}}
    (out / "result.json").write_text(json.dumps(result, indent=2) + "\n")


if __name__ == "__main__":
    main()
