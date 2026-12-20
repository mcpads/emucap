#!/usr/bin/env python3
"""Replay native build recipes through the patch step using a local origin."""

import hashlib
import os
import shutil
import subprocess
import tempfile
from pathlib import Path

ADAPTERS = Path(__file__).resolve().parents[2] / "adapters"
MESEN = ADAPTERS / "mesen2"


def check(command, recipe, work, origin, revision, key="MESEN"):
    patches = recipe / "patches"
    patches.mkdir()
    # Create the files out of order. Each patch needs the result of its predecessor.
    series = [
        ("0000-baseline.patch", "upstream", "baseline"),
        ("0001-first.patch", "baseline", "first"),
        ("0002-second.patch", "first", "second"),
    ]
    for name, before, after in reversed(series):
        (patches / name).write_bytes(
            f"--- a/probe\n+++ b/probe\n@@ -1 +1 @@\n-{before}\n+{after}\n".encode()
        )
    if key == "PPSSPP":
        with (patches / "0001-first.patch").open("ab") as stream:
            stream.write(
                b"--- /dev/null\n+++ b/GPU/Common/Added.h\n@@ -0,0 +1 @@\n+added\n"
            )
    digest = hashlib.sha256(
        b"".join((patches / name).read_bytes() for name, *_ in series)
    )
    (recipe / "upstream.lock").write_text(
        f"{key}_REPO={origin.as_uri()}\n{key}_TAG=test\n{key}_COMMIT={revision}\n"
        f"{key}_HOST_API=1\n{key}_PATCHSET_SHA256={digest.hexdigest()}\n"
    )
    env = dict(os.environ, GIT_ALLOW_PROTOCOL="file")
    env[f"EMUCAP_{key}_WORK"] = str(work)
    env[f"EMUCAP_{key}_SRC"] = str(origin)
    env.pop(f"EMUCAP_{key}_COMMIT", None)
    probe = work / key.lower() / "probe"

    def run(*flags):
        return subprocess.run(
            [*command, *flags], env=env, check=False, capture_output=True, timeout=45
        )

    report = run("--print-patchset" if command[0] == "bash" else "-PrintPatchset")
    assert (
        report.returncode == 0 and report.stdout.strip().decode() == digest.hexdigest()
    ), report
    assert not work.exists()
    result = run()
    assert result.returncode == 0, result.stdout + result.stderr
    assert probe.read_text() == "second\n"
    if key == "PPSSPP":
        extra = probe.parent / "GPU/Common/Added.h"
        assert extra.read_text() == "added\n"
        keep = probe.parent / "Core/keep"
        keep.parent.mkdir()
        keep.write_text("local\n")
        extra.write_text("stale\n")
        result = run()
        assert result.returncode == 0, result.stdout + result.stderr
        assert extra.read_text() == "added\n" and keep.read_text() == "local\n"
    # An unpinned but applicable file must fail before resetting a reused tree.
    (patches / "0003-extra.patch").write_bytes(
        b"--- a/probe\n+++ b/probe\n@@ -1 +1 @@\n-second\n+extra\n"
    )
    result = run()
    assert result.returncode != 0 and b"patch stack" in result.stderr, (
        result.stdout + result.stderr
    )
    assert (
        probe.read_text() == "second\n"
        and (origin / "probe").read_text() == "local edit\n"
    )


def check_ppsspp(root, origin, revision, shell):
    for suffix in (["sh", "ps1"] if shell else ["sh"]):
        recipe = root / f"ppsspp-{suffix}"
        recipe.mkdir()
        script = recipe / f"build.{suffix}"
        source = (ADAPTERS / "ppsspp" / script.name).read_text()
        if suffix == "sh":
            body, marker, _ = source.partition("# HEADLESS=ON adds")
            command = ["bash", str(script)]
        else:
            body, marker, rest = source.partition("  $cmake = Get-Command")
            _, cleanup, tail = rest.rpartition("} finally {")
            assert cleanup
            body += cleanup + tail
            command = [shell, "-NoProfile", "-NonInteractive", "-File", str(script)]
        assert marker
        script.write_text(body)
        check(command, recipe, root / f"pp-{suffix}", origin, revision, "PPSSPP")
        print(f"PPSSPP patch order, reuse and drift rejection passed ({suffix})")


def check_dolphin(root, origin, revision, shell):
    recipe = root / "dolphin"
    patches = recipe / "patches"
    patches.mkdir(parents=True)
    for folder in ("_common", "dolphin"):
        for path in (ADAPTERS / folder).iterdir():
            if path.suffix in {".h", ".inl", ".cpp"} and path.is_file():
                shutil.copyfile(path, root / folder / path.name)
    # Both a newly created header and an upstream path unknown to the recipe
    # must be restored on the next build. The delta needs the baseline.
    (patches / "0001-next.patch").write_bytes(
        b"--- a/probe\n+++ b/probe\n@@ -1 +1 @@\n-baseline\n+second\n"
    )
    (patches / "0000-baseline.patch").write_bytes(
        b"--- a/probe\n+++ b/probe\n@@ -1 +1 @@\n-upstream\n+baseline\n"
        b"--- /dev/null\n+++ b/Source/Core/Core/EmuCapWiiACL.h\n@@ -0,0 +1 @@\n+owned\n"
    )
    lock = recipe / "upstream.lock"
    lock.write_text(
        f"DOLPHIN_REPO={origin.as_uri()}\nDOLPHIN_COMMIT={revision}\n"
        "DOLPHIN_HOST_API=12\nDOLPHIN_PATCHSET_SHA256=pending\n"
    )
    for name, marker in (
        ("build.sh", 'if [ "$(uname)" = "Darwin" ]'),
        ("build.ps1", "$vswhere = Join-Path"),
    ):
        prefix, found, _ = (ADAPTERS / "dolphin" / name).read_text().partition(marker)
        assert found
        (recipe / name).write_bytes(prefix.encode())
    bash = ["bash", str(recipe / "build.sh")]
    digest = subprocess.check_output([*bash, "--print-patchset"], text=True).strip()
    assert len(digest) == 64
    lock.write_text(lock.read_text().replace("pending", digest))
    work = root / "dolphin-work"
    commands = [(bash, work / "dolphin-src")]
    if shell:
        ps = [
            shell,
            "-NoProfile",
            "-NonInteractive",
            "-File",
            str(recipe / "build.ps1"),
        ]
        assert (
            subprocess.check_output([*ps, "-PrintPatchset"], text=True).strip()
            == digest
        )
        commands.append(([*ps, "-Src", str(root / "dolphin-ps")], root / "dolphin-ps"))
    env = dict(os.environ, EMUCAP_DOLPHIN_WORK=str(work), GIT_ALLOW_PROTOCOL="file")
    for command, source in commands:
        for attempt in range(2):
            result = subprocess.run(
                command, env=env, capture_output=True, check=False, timeout=90
            )
            assert result.returncode == 0, result.stdout + result.stderr
            assert (source / "probe").read_text() == "second\n"
            assert (source / "Source/Core/Core/EmuCapWiiACL.h").read_text() == "owned\n"
            keep = source / "unrelated"
            if attempt == 0:
                keep.write_text("local\n")
            assert keep.read_text() == "local\n"
            assert (origin / "probe").read_text() == "local edit\n"
        print(f"Dolphin patch order and checkout reuse passed ({command[0]})")


def main():
    if not __debug__:
        raise RuntimeError("This check requires Python assertions")
    with tempfile.TemporaryDirectory(prefix="patch series ") as td:
        root = Path(td)
        origin = root / "origin"
        subprocess.run(["git", "init", "-q", origin], check=True)
        git = ["git", "-C", str(origin)]
        (origin / "probe").write_bytes(b"upstream\n")
        (origin / "UI").mkdir()
        (origin / "UI/app.manifest").write_text(
            '<assembly xmlns="urn:schemas-microsoft-com:asm.v1"></assembly>\n'
        )
        (origin / "Source/Core/Core").mkdir(parents=True)
        (origin / "Source/Core/Core/tracked.h").write_text("tracked\n")
        (origin / ".gitmodules").write_text(
            '[submodule "Externals/Qt"]\n\tpath = Externals/Qt\n'
        )
        subprocess.run(git + ["add", "."], check=True)
        subprocess.run(
            git
            + [
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "fixture",
            ],
            check=True,
        )
        revision = subprocess.check_output(
            git + ["rev-parse", "HEAD"], text=True
        ).strip()
        (origin / "probe").write_bytes(b"local edit\n")
        common = root / "_common"
        common.mkdir()
        shutil.copyfile(ADAPTERS / "_common/build-lock.sh", common / "build-lock.sh")
        recipe = root / "bash"
        recipe.mkdir()
        script = recipe / "build.sh"
        prefix, marker, _ = (
            (MESEN / "build.sh")
            .read_text()
            .partition('. "$HERE/../_common/build-env.sh"')
        )
        assert marker
        script.write_bytes(prefix.encode())
        check(["bash", str(script)], recipe, root / "sh-work", origin, revision)
        print("Mesen Bash patch order and drift rejection passed")
        shell = shutil.which("pwsh") or shutil.which("powershell.exe")
        if shell:
            recipe = root / "pwsh"
            recipe.mkdir()
            shutil.copyfile(
                MESEN / "windows-app-manifest.ps1", recipe / "windows-app-manifest.ps1"
            )
            script = recipe / "build.ps1"
            prefix, marker, rest = (
                (MESEN / "build.ps1").read_text().partition("    $VsWhere = ")
            )
            _, cleanup, tail = rest.rpartition("} finally {")
            assert marker and cleanup
            script.write_bytes((prefix + cleanup + tail).encode())
            check(
                [shell, "-NoProfile", "-NonInteractive", "-File", str(script)],
                recipe,
                root / "ps-work",
                origin,
                revision,
            )
            manifest = root / "ps-work/mesen/UI/app.manifest"
            assert ">UTF-8</activeCodePage>" in manifest.read_text(encoding="utf-8-sig")
            assert "activeCodePage" not in (origin / "UI/app.manifest").read_text()
            print("Mesen PowerShell patch order, UTF-8 manifest and drift rejection passed")
        check_dolphin(root, origin, revision, shell)
        check_ppsspp(root, origin, revision, shell)


if __name__ == "__main__":
    main()
