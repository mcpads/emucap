#!/usr/bin/env python3
"""Check or generate one native baseline from a committed, ordered patch series."""

import argparse
import hashlib
import os
import re
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
PINS = {
    "mesen2": ("MESEN_COMMIT", "mesen"),
    "ppsspp": ("PPSSPP_COMMIT", "ppsspp"),
    "dolphin": ("DOLPHIN_COMMIT", "dolphin-src"),
    "mednafen": ("MEDNAFEN_SHA256", None),
}


def git(repo, *args):
    return subprocess.check_output(["git", "-C", repo, *args])


def pin(lock, key):
    values = [s.split("=", 1)[1] for s in lock.splitlines() if s.startswith(key + "=")]
    if len(values) != 1 or not re.fullmatch("[a-f0-9]{40}|[a-f0-9]{64}", values[0]):
        raise ValueError(f"missing or invalid {key}")
    return values[0]


def historical_series(adapter, revision, key, expected, temp):
    commit = (
        git(ROOT, "rev-parse", "--verify", "--end-of-options", revision + "^{commit}")
        .strip()
        .decode()
    )
    prefix = f"{commit}:adapters/{adapter}"
    if (
        pin(git(ROOT, "cat-file", "blob", f"{prefix}/upstream.lock").decode(), key)
        != expected
    ):
        raise ValueError("cannot fold a series across different upstream pins")
    tree = f"{prefix}/patches"
    names = git(ROOT, "ls-tree", "-r", "--name-only", "-z", tree).split(b"\0")
    patches = []
    for name in sorted(n.decode("ascii") for n in names if n.endswith(b".patch")):
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]*\.patch", name):
            raise ValueError(f"unsupported patch name {name!r}")
        patch = temp / name
        patch.write_bytes(git(ROOT, "cat-file", "blob", f"{tree}/{name}"))
        patches.append(patch)
    if not patches:
        raise ValueError("empty patch series")
    return patches


def stage_mednafen(repo):
    # BSD patch leaves backups when an earlier change shifted the context.
    git(repo, "add", "-f", "--", ".", ":(exclude)*.orig")
    return git(repo, "write-tree").strip().decode()


def prepare(repo, source, upstream, archive):
    if archive:
        if hashlib.sha256(source.read_bytes()).hexdigest() != upstream:
            raise ValueError("Mednafen tarball digest mismatch")
        subprocess.run(
            ["tar", "xf", source, "-C", repo, "--strip-components=1"], check=True
        )
    git(repo, "init", "-q", "--object-format=sha1")
    # Record exact bytes and modes, regardless of the user's checkout settings.
    (repo / ".git/info/attributes").write_text(
        "* -text -filter -ident -working-tree-encoding\n"
    )
    if archive:
        return stage_mednafen(repo)
    objects = git(
        source, "rev-parse", "--path-format=absolute", "--git-path", "objects"
    )
    (repo / ".git/objects/info/alternates").write_bytes(objects)
    return upstream


def project(repo, base, patches, archive):
    if archive:
        # Use the same patch implementation as build.sh. Legacy context may
        # require offsets which git apply rejects.
        git(repo, "read-tree", "--reset", "-u", base)
        for patch in patches:
            with patch.open("rb") as stream:
                subprocess.run(
                    ["patch", "-s", "-f", "-p1"], cwd=repo, stdin=stream, check=True
                )
        return stage_mednafen(repo)
    git(repo, "read-tree", base)
    git(repo, "apply", "--cached", "--whitespace=nowarn", *patches)
    return git(repo, "write-tree").strip().decode()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("adapter", choices=PINS)
    parser.add_argument(
        "--from-ref", required=True, help="commit containing the series to fold"
    )
    parser.add_argument(
        "--source",
        type=Path,
        help="local upstream Git checkout or pinned Mednafen tarball",
    )
    parser.add_argument(
        "--output",
        type=Path,
        help="write a new patch instead of checking 0000-baseline.patch",
    )
    args = parser.parse_args()
    adapter = ROOT / "adapters" / args.adapter
    key, checkout = PINS[args.adapter]
    lock = (adapter / "upstream.lock").read_text()
    upstream = pin(lock, key)
    archive = checkout is None
    if archive:
        version = dict(line.split("=", 1) for line in lock.splitlines() if "=" in line)[
            "MEDNAFEN_VERSION"
        ]
        checkout = f"mednafen-{version}.tar.xz"
    source = (args.source or adapter / "work" / checkout).resolve(strict=True)
    with tempfile.TemporaryDirectory() as tmp:
        temp = Path(tmp)
        patches = historical_series(args.adapter, args.from_ref, key, upstream, temp)
        repo = temp / "source"
        repo.mkdir()
        base = prepare(repo, source, upstream, archive)
        expected = project(repo, base, patches, archive)
        candidate = adapter / "patches/0000-baseline.patch"
        if args.output:
            candidate = temp / "candidate.diff"
            candidate.write_bytes(
                git(
                    repo,
                    "diff",
                    "--cached",
                    "--binary",
                    "--full-index",
                    "--no-color",
                    "--no-renames",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--diff-algorithm=myers",
                    "--unified=3",
                    "--src-prefix=a/",
                    "--dst-prefix=b/",
                    base,
                    "--",
                )
            )
        actual = project(repo, base, [candidate], archive)
        if actual != expected:
            raise ValueError(
                f"source tree mismatch: series {expected}, baseline {actual}"
            )
        if args.output:
            with args.output.open("xb") as stream:
                stream.write(candidate.read_bytes())
        print(f"{args.adapter}: {len(patches)} patches -> 1, identical tree {actual}")


if __name__ == "__main__":
    # Keep all writes inside the scratch checkout even from a Git hook.
    for name in (
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_COMMON_DIR",
    ):
        os.environ.pop(name, None)
    os.environ.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
    main()
