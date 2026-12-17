"""Keep local paths and host ownership out of release archives and Rust binaries."""
import os
from pathlib import Path
import subprocess


def public_member(info):
    info.uid = info.gid = 0
    info.uname = info.gname = ""
    for field in ("uid", "gid", "uname", "gname"):
        info.pax_headers.pop(field, None)
    return info


def roots(source):
    home = Path.home()
    result = {}
    for label, path in [
        ("home", home),
        ("cargo", Path(os.environ.get("CARGO_HOME", home / ".cargo"))),
        ("rustup", Path(os.environ.get("RUSTUP_HOME", home / ".rustup"))),
        ("sysroot", Path(subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip())),
        ("workspace", Path(os.environ.get("GITHUB_WORKSPACE", source))),
        ("source", source),
    ]:
        for root in (path.absolute(), path.resolve()):
            if root == root.parent:
                raise ValueError(f"refusing to remap a filesystem root for {label}")
            for spelling in (str(root), root.as_posix()):
                if any(c in spelling for c in "\r\n\x1f"):
                    raise ValueError(f"invalid {label} path")
                result[spelling] = label
    return result


def rustflags(paths):
    # rustc applies the last matching prefix. Prefer the most specific mapping.
    flags = [f"--remap-path-prefix={key}=build/{paths[key]}" for key in sorted(paths, key=len)]
    if os.name == "nt":
        flags.append("-Clink-arg=/PDBALTPATH:%_PDB%")
    return "\x1f".join(flags)


def verify_binary(path, paths):
    data = path.read_bytes()
    for root, label in paths.items():
        for encoding in ("utf-8", "utf-16-le"):
            if root.encode(encoding) in data:
                raise ValueError(f"{path.name} contains a producer {label} path")
    return data


if __name__ == "__main__":
    flags = rustflags(roots(Path.cwd()))
    if "GITHUB_ENV" in os.environ:
        with open(os.environ["GITHUB_ENV"], "a", encoding="utf-8") as out:
            out.write(f"CARGO_ENCODED_RUSTFLAGS={flags}\n")
    else:
        print(flags)
