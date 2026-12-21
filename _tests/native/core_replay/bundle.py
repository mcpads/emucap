"""Package the Linux x86-64 Cargo test executables for an isolated offline guest."""

import argparse
import hashlib
import io
import json
import re
import tarfile
import tomllib
from pathlib import Path

TARGET = "x86_64-unknown-linux-gnu"
HELPERS = {"emucap", "emucap-mcp", "emucap-track-mcp", "emucap-mame-pc98-bridge"}
FIXTURES = (
    "Cargo.toml",
    "adapters/_common/runtime-env.sh",
    "adapters/mame-pc98/launch.sh",
    "adapters/mednafen/launch.sh",
    "adapters/mesen2/launch.sh",
    "adapters/mesen2/upstream.lock",
    "adapters/dolphin/upstream.lock",
)


def check_machine(path):
    with path.open("rb") as stream:
        header = stream.read(20)
    if not (header.startswith(b"\x7fELF\x02\x01") and header[18:20] == b"\x3e\x00"):
        raise ValueError(f"expected an x86-64 ELF executable for {path.name}")


def collect(job, revision):
    release = job / "target" / TARGET / "release"
    src = job / "src"
    manifest = tomllib.loads((src / "Cargo.toml").read_text())
    expected = {("lib", manifest["lib"]["name"])}
    expected.update(("bin", entry["name"]) for entry in manifest["bin"])
    expected.update(("test", p.stem) for p in (src / "tests").glob("*.rs"))
    tests, helpers = {}, {}
    built = finished = False
    with (job / f"{TARGET}.jsonl").open() as report:
        for record in map(json.loads, report):
            if record["reason"] == "build-finished":
                finished = record["success"]
            if (
                record["reason"] == "build-script-executed"
                and "#emucap@" in record["package_id"]
            ):
                stamp = Path(record["out_dir"]) / "emucap_build_hash"
                built = stamp.is_relative_to(release) and stamp.read_text() == revision
            if not record.get("executable"):
                continue
            exe = Path(record["executable"])
            (kind,) = record["target"]["kind"]
            name = record["target"]["name"]
            if (
                ".." in exe.parts
                or not exe.is_relative_to(release)
                or not exe.resolve().is_relative_to(release.resolve())
                or exe.is_symlink()
            ):
                raise ValueError("executable outside the requested release tree")
            if record["profile"]["test"]:
                if (kind, name) in tests:
                    raise ValueError(f"duplicate executable for {kind} {name}")
                tests[kind, name] = exe
            elif kind == "bin" and name in HELPERS:
                if exe != release / name:
                    raise ValueError(f"unexpected helper path for {name}")
                helpers[name] = exe
    if not (built and finished):
        raise ValueError("missing revision, stale build or failed Cargo run")
    if tests.keys() != expected or helpers.keys() != HELPERS:
        raise ValueError(
            f"mismatched tests {expected ^ tests.keys()}, missing helpers {HELPERS - helpers.keys()}"
        )
    files = {name: src / name for name in FIXTURES}
    for path in files.values():
        if not path.resolve().is_relative_to(src.resolve()) or path.is_symlink():
            raise ValueError(f"unexpected fixture path {path}")
    files["run.sh"] = Path(__file__).with_name("run.sh")
    for exe in [*tests.values(), *helpers.values()]:
        check_machine(exe)
        files[exe.relative_to(job).as_posix()] = exe
    names = [tests[key].relative_to(job).as_posix() for key in sorted(tests)]
    if len(names) != len(set(names)) or any(
        not re.fullmatch(r"[\w./-]+", name) for name in names
    ):
        raise ValueError("duplicate or invalid test executable path")
    files["tests.list"] = ("\n".join(names) + "\n").encode()
    files["release"] = (str(release) + "\n").encode()
    files["revision"] = (revision + "\n").encode()
    return files


def bundle(job, revision):
    # env!("CARGO_BIN_EXE_...") embeds this absolute path in integration tests.
    if (
        job.is_symlink()
        or job.parent != Path("/tmp")
        or not re.fullmatch(r"emucap-x64\.[a-zA-Z0-9_-]+", job.name)
    ):
        raise ValueError("build in /tmp/emucap-x64.<unique-id>")
    if not re.fullmatch("[a-f0-9]{40}", revision):
        raise ValueError("expected a full source revision")
    files = collect(job, revision)
    archive = job / "linux.tar.gz"
    checks = []
    with tarfile.open(archive, "x:gz", compresslevel=3) as tar:
        for name, source in [*sorted(files.items()), ("SHA256SUMS", None)]:
            if source is None:
                data = "".join(checks).encode()
            else:
                data = source if isinstance(source, bytes) else source.read_bytes()
                checks.append(f"{hashlib.sha256(data).hexdigest()}  {name}\n")
            info = tarfile.TarInfo(f"{job.name}/{name}")
            info.size = len(data)
            info.mode = 0o700 if name.startswith("target/") else 0o600
            tar.addfile(info, io.BytesIO(data))
    with archive.open("rb") as stream:
        print(hashlib.file_digest(stream, "sha256").hexdigest(), archive)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("job", type=Path)
    parser.add_argument("revision")
    args = parser.parse_args()
    bundle(args.job, args.revision)
