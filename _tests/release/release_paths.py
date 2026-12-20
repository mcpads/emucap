"""Keep producer paths and host ownership out of release archives and binaries."""
import argparse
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


def native_spellings(root):
    paths = {str(root), root.as_posix()}
    if root.drive.endswith(":"):
        # MSVC, CMake and MSYS may all name the same Windows source tree.
        drive = root.drive[0]
        paths.update(case + path[1:] for path in list(paths) for case in (drive.lower(), drive.upper()))
        paths.add("/" + drive.lower() + root.as_posix()[2:])
    return paths


def verify_native_tree(directory, source):
    # Inspect the uncompressed runtime on its producer, before signing. External
    # vendor binaries may originate on other hosts with the same CI username.
    workspace = os.environ.get("GITHUB_WORKSPACE")
    locations = [source, Path(workspace) if workspace else Path.home()]
    names = {name for location in locations for root in (location.absolute(), location.resolve())
             if root != root.parent for name in native_spellings(root)}
    patterns = [name.encode(encoding) for name in names for encoding in ("utf-8", "utf-16-le")]
    overlap = max(map(len, patterns), default=1) - 1
    for path in directory.rglob("*"):
        if path.is_symlink() or not path.is_file():
            continue
        with path.open("rb") as stream:
            tail = b""
            while chunk := stream.read(1024 * 1024):
                data = tail + chunk
                if any(pattern in data for pattern in patterns):
                    raise ValueError(f"{path.relative_to(directory)} contains a native producer path")
                tail = data[-overlap:] if overlap else b""


def verify_bin_dir(directory, paths):
    binaries = list(directory.iterdir())
    if not binaries:
        raise ValueError("empty binary directory")
    for binary in binaries:
        if binary.is_symlink() or not binary.is_file():
            raise ValueError("expected regular files in binary directory")
        verify_binary(binary, paths)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--verify-bin-dir", type=Path,
                        help="check staged core binaries instead of emitting compiler flags")
    args = parser.parse_args()
    paths = roots(Path.cwd())
    if args.verify_bin_dir is not None:
        verify_bin_dir(args.verify_bin_dir, paths)
        return
    flags = rustflags(paths)
    if "GITHUB_ENV" in os.environ:
        with open(os.environ["GITHUB_ENV"], "a", encoding="utf-8") as out:
            out.write(f"CARGO_ENCODED_RUSTFLAGS={flags}\n")
    else:
        print(flags)


if __name__ == "__main__":
    main()
