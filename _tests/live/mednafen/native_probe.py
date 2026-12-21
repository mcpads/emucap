"""Link a test-only observer against a configured and built native Mednafen tree."""

import shlex
import subprocess


def link_probe(source, output, observer):
    src = source.resolve() / "src"
    commands = subprocess.check_output(
        ["make", "-n", "-W", "debug.o", "mednafen"], cwd=src, text=True
    )
    (link,) = [
        shlex.split(s) for s in commands.splitlines() if " -o mednafen debug.o " in s
    ]
    index = link.index("mednafen")
    link[index : index + 1] = [
        str(output),
        "-I" + str(src / "drivers"),
        "-DHAVE_CONFIG_H",
        "-I../include",
        "-I../intl",
        str(observer),
    ]
    subprocess.run(link, cwd=src, check=True)
