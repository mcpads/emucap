"""Verify the native build chosen by a managed Mednafen witness."""

import hashlib
import json
import os
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]


def host_environment(override, *, import_root=None, export_root=None, **values):
    env = dict(os.environ, **values)
    if import_root is not None:
        env.setdefault("EMUCAP_MEMORY_IMPORT_ROOT", str(import_root.absolute()))
    if export_root is not None:
        env.setdefault("EMUCAP_EXPORT_ROOT", str(export_root.absolute()))
    env.pop("MEDNAFEN_BIN", None)
    if override is not None:
        env["MEDNAFEN_BIN"] = str(override.resolve(strict=True))
    return env


def file_digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def verify_launch(launch, override):
    source = Path(launch["binary"]).resolve(strict=True)
    if override is not None:
        assert source == override.resolve(strict=True), (source, override)
    else:
        staged = Path(launch["emucap_home"]) / source.name
        assert not staged.samefile(source) and file_digest(staged) == file_digest(
            source
        )
    sidecar = json.loads(Path(str(source) + ".emucap-build.json").read_text())
    lock = dict(
        line.split("=", 1)
        for line in (ROOT / "adapters/mednafen/upstream.lock").read_text().splitlines()
        if line.startswith("MEDNAFEN_")
    )
    expected = dict(
        upstream=lock["MEDNAFEN_URL"],
        upstream_revision=f"{lock['MEDNAFEN_VERSION']}@sha256:{lock['MEDNAFEN_SHA256']}",
        patchset_sha256=lock["MEDNAFEN_PATCHSET_SHA256"],
        binary_sha256=file_digest(source),
    )
    if "md_repeatable_conditions_sha256" in sidecar:
        expected["md_repeatable_conditions_sha256"] = file_digest(ROOT / "adapters/mednafen/md-repeatable-profile.json")
    assert sidecar == launch["host_build"] == expected, (
        source,
        sidecar,
        launch["host_build"],
        expected,
    )
    return source


def verify_bundle_host(bundle, launch):
    manifest = json.loads((bundle / "manifest.json").read_text())
    runtime = manifest["runtime"]
    host = launch["host_build"]
    assert runtime["launch_id"] == launch["launch_id"]
    assert runtime["emulator_id"] == host["upstream"]
    assert runtime["emulator_build"] == host["binary_sha256"]
    assert runtime["emulator_upstream_revision"] == host["upstream_revision"]
    assert runtime["emulator_patchset_sha256"] == host["patchset_sha256"]
