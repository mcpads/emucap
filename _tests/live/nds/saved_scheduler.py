#!/usr/bin/env python3
"""Check managed DS save identity, serialization and verified restore in new launches."""
import argparse
from contextlib import contextmanager
import hashlib
import os
from pathlib import Path
import struct
import tempfile
import zlib

from processor_clock import ROOT, Witness, cartridge, free_port
from observation_speed import core_binary


@contextmanager
def session(args, root, cart, *, import_root=None):
    root.mkdir()
    env = dict(os.environ, EMUCAP_PORT=str(free_port()), EMUCAP_EMU_HOME=str(root / "home"),
               EMUCAP_REPO_ROOT=str(args.repo), EMUCAP_NDS_BRIDGE_BIN=str(core_binary(args.bin, "emucap-desmume-nds-bridge")))
    if args.native:
        env["EMUCAP_DESMUME_BIN"] = str(args.native)
    if import_root is not None:
        env.setdefault("EMUCAP_MEMORY_IMPORT_ROOT", str(import_root))
    w = Witness(root, env, core_binary(args.bin, "emucap-mcp"))
    launch = None
    try:
        w.process.initialize()
        w.call("bootstrap")
        launch = w.call("launch", dict(system="nds", content_path=str(cart), start_frozen=True, display=False, sound=False))
        status = w.call("status")
        assert status["state"] == "frozen"
        assert status["runtime_instance"]["launch_id"] == launch["launch_id"]
        yield w
    finally:
        try:
            if launch:
                stopped = w.call("stop", dict(launch_id=launch["launch_id"]))
                assert stopped["stopped"] and stopped["processes"]["completed"]
        finally:
            w.process.close()


def coordinate(w):
    return [w.call("get_state", dict(cpu=cpu)) for cpu in ("arm9", "arm7")]


def check_sample(states, boundary):
    for name, sample in zip(("arm9", "arm7"), states):
        cpu = boundary[name]
        obs = sample["processor_observation"]
        assert obs["scheduler_tick"] == boundary["scheduler_tick"] and obs["clock"]["value"] == boundary[name + "_tick"]
        assert sample["state"]["cpu.pc"] == cpu["pc"] and sample["state"]["cpu.cpsr"] == cpu["cpsr"]
        assert [sample["state"][f"cpu.r{i}"] for i in range(15)] == cpu["registers"][:15]


def digest(blob):
    return hashlib.sha256(blob).hexdigest()


def verify(args, root):
    cart = root / "source.nds"
    cartridge(cart)
    header_twin = root / "twin.nds"
    other = bytearray(cart.read_bytes())
    other[-1] ^= 1
    header_twin.write_bytes(other)
    path = root / "source" / "checkpoint.dst"
    with session(args, root / "source", cart) as w:
        w.call("step", dict(unit="frames", count=2))
        before = coordinate(w)
        data = w.call("save_state", dict(path=str(path)))
        saved = path.read_bytes()
        sha = digest(saved)
        assert data["sha256"] == sha and data["bytes"] == len(saved)
        boundary = data["saved_scheduler"]
        assert boundary["content_sha256"] == digest(cart.read_bytes())
        assert before == coordinate(w)
        check_sample(before, boundary)
    with session(args, root / "restored", cart) as w:
        fresh = coordinate(w)
        def reject(file, expected, reason):
            response, failed = w.call_result("load_state", dict(path=str(file), expected_sha256=expected))
            assert failed and reason in str(response), response
            assert coordinate(w) == fresh
        reject(path, "0" * 64, "SHA-256")
        # Decode the actual save and re-encode its two supported physical forms.
        payload = saved[32:]
        if struct.unpack_from("<I", saved, 28)[0] != 0xffffffff:
            payload = zlib.decompress(payload)
        def plain(body):
            return saved[:24] + struct.pack("<II", len(body) + 32, 0xffffffff) + body
        for name, blob, reason in [
            ("trailing", plain(payload + b"x"), "trailing"),
            ("truncated", saved[:-1], "length"),
            ("foreign-firmware", plain(payload.replace(boundary["firmware_manifest_sha256"].encode(), b"0"*64, 1)), "firmware"),
        ]:
            bad = root / (name + ".dst")
            bad.write_bytes(blob)
            reject(bad, digest(blob), reason)
        for label, blob in (("native", saved), ("plain", plain(payload))):
            file = root / (label + ".dst")
            file.write_bytes(blob)
            info = w.call("load_state", dict(path=str(file), expected_sha256=digest(blob)))
            assert info["saved_scheduler"] == boundary and info["sha256"] == digest(blob)
            assert info["clock_epoch"] != fresh[0]["processor_observation"]["clock_epoch"]
            check_sample(coordinate(w), boundary)
            w.call("step", dict(unit="frames", count=1))
    with session(args, root / "wrong-rom", header_twin) as w:
        fresh = coordinate(w)
        result, failed = w.call_result("load_state", dict(path=str(path), expected_sha256=sha))
        assert failed and "cartridge" in str(result), result
        assert coordinate(w) == fresh
    print("Both parked ARM cores and clocks matched file, compressed and plain restore; wrong digest, malformed data and mismatched firmware/cartridge rejected.")


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, required=True)
    p.add_argument("--repo", type=Path, default=ROOT)
    p.add_argument("--native", type=Path)
    args = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="emucap-nds-save-") as tmp:
        verify(args, Path(tmp))
