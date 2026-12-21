"""Check the metadata that binds a recording host to its source and assets."""
import hashlib
import json
from pathlib import Path
import os
import subprocess
import tempfile

ADAPTERS = Path(__file__).resolve().parents[2] / "adapters"


def lock(adapter):
    return dict(line.split("=", 1) for line in (ADAPTERS / adapter / "upstream.lock")
                .read_text().splitlines() if line and not line.startswith("#"))


def digest(data):
    return hashlib.sha256(data).hexdigest()


def flycast(work):
    pins = lock("flycast")
    tool = ["perl", ADAPTERS / "flycast/recording-build.pl"]
    patchset = pins["FLYCAST_RECORDING_PATCHSET_SHA256"]
    build = ["bash", ADAPTERS / "flycast/build.sh"]
    home = work / "unused"
    env = dict(os.environ, EMUCAP_FLYCAST_BUILD_HOME=str(home))
    assert subprocess.check_output(build + ["--print-patchset"], cwd=work, env=env,
                                   text=True).strip() == patchset
    for args in [["--unknown"], ["--print-patchset", "extra"]]:
        result = subprocess.run(build + args, cwd=work, env=env, capture_output=True)
        assert result.returncode == 2 and b"Usage:" in result.stderr
    assert not home.exists()
    for args in [["digest"], ["stage", work]]:
        assert subprocess.check_output(tool + args, cwd=work, text=True).strip() == patchset
    for name in ["emucap_recording_sink.cpp", "emucap_recording_sink.h"]:
        assert (work / name).read_bytes() == (ADAPTERS / "_common" / name).read_bytes()
    assert not (work / "emucap_recording.cpp").exists()
    binary = work / "Flycast"
    binary.write_bytes(b"test executable\0\xff\r\n")
    subprocess.run(tool + ["sidecar", binary, pins["FLYCAST_COMMIT"], patchset], check=True)
    assert json.loads((work / "emucap-flycast-build.json").read_text()) == {
        "upstream": "flycast", "commit": pins["FLYCAST_COMMIT"],
        "binary_sha256": digest(binary.read_bytes()), "patchset_sha256": patchset,
    }


def ppsspp(work):
    pins = lock("ppsspp")
    binary = work / "PPSSPPHeadless"
    binary.write_bytes(b"executable")
    assets = work / "assets"
    assets.mkdir()
    sidecar = work / "emucap-ppsspp-build.json"
    command = ["cmake", f"-DBINARY={binary}", "-DUPSTREAM=" + pins["PPSSPP_REPO"],
               "-DCOMMIT=" + pins["PPSSPP_COMMIT"], "-DPATCHSET=" + pins["PPSSPP_PATCHSET_SHA256"],
               "-P", ADAPTERS / "ppsspp/build-identity.cmake"]

    def rejected():
        before = sidecar.read_bytes()
        run = subprocess.run(command, cwd=work, capture_output=True, timeout=10)
        assert run.returncode and sidecar.read_bytes() == before, run

    sidecar.write_bytes(b"prior identity")
    rejected()
    (assets / "flash0").mkdir()
    (assets / "flash0" / "한 글.bin").write_bytes(b"\x00\xff\r\n")
    (assets / ".hidden").write_bytes(b"hash me too")
    if os.name != "nt":
        (assets / 'quote"file').write_bytes(b'"')
    for blob in [b"first", b"updated"]:
        (assets / "Z").write_bytes(blob)
        files = {path.relative_to(assets).as_posix(): digest(path.read_bytes())
                 for path in assets.rglob("*") if path.is_file()}
        manifest = json.dumps(files, ensure_ascii=False, sort_keys=True, separators=(",", ":"))
        subprocess.run(command, cwd=work, check=True)
        assert json.loads(sidecar.read_text()) == {
            "upstream": pins["PPSSPP_REPO"], "commit": pins["PPSSPP_COMMIT"],
            "patchset_sha256": pins["PPSSPP_PATCHSET_SHA256"],
            "binary_sha256": digest(binary.read_bytes()), "assets_sha256": digest(manifest.encode()),
        }
    if os.name != "nt":
        entry = assets / "invalid"
        for target in [binary, assets / "flash0"]:
            entry.symlink_to(target)
            rejected()
            entry.unlink()
        os.mkfifo(entry)
        rejected()
        entry.unlink()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="recording identity ") as directory:
        root = Path(directory)
        flycast(root)
        ppsspp(root)
    print("Flycast and PPSSPP recording identities passed")
