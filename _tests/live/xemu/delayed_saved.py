#!/usr/bin/env python3
"""Qualify a saved Xbox VBlank whose first later opcode follows CPU-empty fields."""
import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import subprocess
import tempfile

from instruction_count import ROOT, Witness, fixture, free_port
from saved_vblank import managed_window, step


@contextmanager
def generation(a, root, fw, disc, image=None):
    root.mkdir()
    env = dict(os.environ, EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_PORT=str(free_port()),
               EMUCAP_EMU_HOME=str(root / "home"), EMUCAP_XEMU_FIRMWARE=str(fw),
               EMUCAP_XEMU_BRIDGE_BIN=str(a.bin / "emucap-xemu-bridge"))
    w = Witness(root, env, a.bin / "emucap-mcp")
    launch = None
    try:
        w.process.initialize()
        launch = w.call("launch", dict(system="xbox", content_path=str(disc), display=False,
                                       start_frozen=True, execution_profile="instruction_recording",
                                       **({"xbox_snapshot_hdd": str(image)} if image else {})))
        assert launch["launched"]
        yield w
    finally:
        try:
            if launch and launch.get("launch_id"):
                w.call("stop", {"launch_id": launch["launch_id"]})
        finally:
            w.process.close()


def verify(a, root):
    fw, disc = fixture(root, a.hdd_template)
    (fw / "xemu_eeprom.bin").write_bytes(bytes(256))
    code = root / "irq.bin"
    subprocess.run(["nasm", "-f", "bin", Path(__file__).with_name("delayed_irq.asm"), "-o", code], check=True)
    cli = a.bin / "emucap"
    state = root / "source.json"
    refs = []
    with generation(a, root / "origin", fw, disc) as w:
        step(w, "instructions", 4)
        w.call("write_memory", {"memory_type": "main", "address": 0x700, "hex": code.read_bytes().hex()})
        step(w, "frames")
        saved = w.call("save_state", {"path": str(state)})["vblank"]
        expected = managed_window(w, root, cli, refs, frames=5)
        assert expected[1] > expected[0], expected
    disk = Path(json.loads(state.read_bytes())["storage"]["hdd_path"])
    bundle, sha = refs[0]
    seal = json.loads(subprocess.check_output([cli, "seal-xbox-image-state", state, disk,
                                               "--source-window", bundle, "--manifest-sha256", sha]))
    first = seal["original_dispatch"]
    assert first["frame"] > saved["frame"], (first["frame"], saved["frame"])
    path = root / "marked.json"
    path.write_text(json.dumps(seal))
    decl = json.loads(subprocess.check_output([cli, "inspect-xbox-save", path]))
    with generation(a, root / "restored", fw, disc, disk) as w:
        actual = managed_window(w, root, cli, decl=decl, frames=5)
        assert actual == expected
        assert w.call("read_memory", {"memory_type": "main", "address": 0x5100, "length": 2})["hex"] == "0100"
    return dict(saved_frame=saved["frame"], first_frame=first["frame"], first_pc=int.from_bytes(
        bytes.fromhex(first["cells_le"])[:4], "little"), records=expected[1]-expected[0], blocks=expected[2])


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--bin", type=Path, default=ROOT / "target/release")
    p.add_argument("--hdd-template", type=Path, required=True)
    p.add_argument("--output", type=Path, required=True)
    a = p.parse_args()
    with tempfile.TemporaryDirectory(prefix="xbox-delayed-irq-") as tmp:
        result = verify(a, Path(tmp).resolve())
    a.output.write_text(json.dumps(result, indent=2) + "\n")
