"""Check a sealed Xbox snapshot with a fresh managed launch on a copied disk."""
import hashlib
import json
import os
from pathlib import Path
import sys
import struct
import subprocess

from instruction_count import ROOT, Witness, free_port


def check_rehashed_windows(a, root, bundle):
    sys.path.insert(0, str(ROOT / "_tests/live/mednafen"))
    from saturn_save_negative import rehashed

    def change_register(e):
        if e["class"] != "xbox_x86_instruction_block":
            return False
        data = bytearray.fromhex(e["payload"]["block_hex"])
        # EIB1 header, then the full first state. Cell 19 holds EAX.
        data[24 + 19 * 4] ^= 1
        e["payload"]["block_hex"] = data.hex()
        return True

    def change_fence(e):
        if e["class"] != "xbox_x86_save_fence" or not e["payload"]["closing"]:
            return False
        sha = e["payload"]["save_sha256"]
        e["payload"]["save_sha256"] = ("0" if sha[0] != "0" else "1") + sha[1:]
        return True

    for label, mutate in [("first-eax", change_register), ("closing-save", change_fence)]:
        rehashed(a, bundle, root, label, mutate_event=mutate)


def verify_restore(a, work, state, path, disc, firmware, expected, capture, references, first):
    image = Path(state["storage"]["hdd_path"])
    cmd = [a.bin / "emucap", "seal-xbox-image-state", path, image]
    (source, digest), (restored, restored_digest) = references
    seal = json.loads(subprocess.check_output(cmd + ["--source-window", source, "--manifest-sha256", digest]))
    observed = seal["original_dispatch"]
    assert (observed["manifest_sha256"], observed["frame"]) == (digest, state["vblank"]["frame"])
    assert struct.pack("<QQ", observed["ordinal"], observed["tick"]) + bytes.fromhex(observed["cells_le"]) == first
    for bundle, sha in [(restored, restored_digest), (source, "0" * 64)]:
        failed = subprocess.run(cmd + ["--source-window", bundle, "--manifest-sha256", sha],
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        assert failed.returncode and not failed.stdout and (b"fence" in failed.stderr or b"digest" in failed.stderr)

    with image.open("rb") as stream:
        assert seal["snapshot_image_sha256"] == hashlib.file_digest(stream, "sha256").hexdigest()
    assert not any(str(work) in str(v) for v in seal.values())
    sealed = work / "image-state.json"
    sealed.write_text(json.dumps(seal))
    failed = subprocess.run([a.bin / "emucap", "seal-xbox-image-state", path, firmware / "xbox_hdd.qcow2"],
                            stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    assert failed.returncode and b"snapshot" in failed.stderr
    decl = json.loads(subprocess.check_output([a.bin / "emucap", "inspect-xbox-save", sealed]))
    result = {}
    comparisons = []
    for tag in ["wrong-image", "split", "whole"]:
        eligible = tag != "wrong-image"
        root = work / tag
        root.mkdir()
        env = dict(os.environ, EMUCAP_REPO_ROOT=str(ROOT), EMUCAP_PORT=str(free_port()),
                   EMUCAP_MEMORY_IMPORT_ROOT=str(work),
                   EMUCAP_EMU_HOME=str(root / "home"), EMUCAP_XEMU_FIRMWARE=str(firmware),
                   EMUCAP_XEMU_BRIDGE_BIN=str(a.bin / "emucap-xemu-bridge"), EMUCAP_XEMU_QUALIFICATION_SHIFT="3")
        w = Witness(root, env, a.bin / "emucap-mcp")
        launch = None
        try:
            w.process.initialize()
            launch = w.call("launch", dict(system="xbox", content_path=str(disc), start_frozen=True, display=False,
                                           execution_profile="instruction_recording",
                                           xbox_snapshot_hdd=str(image if eligible else firmware / "xbox_hdd.qcow2")))
            assert launch["launched"]
            before = w.call("get_state")
            response, rejected = w.call_result("load_state", {"path": str(sealed)})
            if not eligible:
                assert rejected and "differs from its seal" in str(response), response
                assert before == w.call("get_state")
                continue
            assert not rejected and response["scope"] == "verified_snapshot_image", response
            assert response["launch_id"] == launch["launch_id"] != state["launch_id"]
            assert response["vblank"]["next_ordinal"] == seal["vblank"]["next_ordinal"]
            assert capture(w, root, a.bin / "emucap") == expected
            refs = []
            for index, frames in enumerate((1, 1) if tag == "split" else (2,)):
                row = capture(w, root, a.bin / "emucap", refs, decl=decl if index == 0 else None, frames=frames)
                if index == 0:
                    assert row == expected
                else:
                    assert row == (expected[1], expected[1], [])
            header = dict(origin="external_save_alignment", f_start=seal["vblank"]["frame"],
                          f_end=seal["vblank"]["frame"] + 2)
            entries = [header, *(dict(bundle_path=b, manifest_sha256=sha) for b, sha in refs)]
            campaign = root / "campaign.jsonl"
            campaign.write_text("".join(json.dumps(e) + "\n" for e in entries))
            comparisons.append(campaign)
            if tag == "split":
                check_rehashed_windows(a, root, Path(refs[0][0]))
            result = dict(image_sha256=seal["snapshot_image_sha256"], fresh_vblank=response["vblank"],
                          verified_rows=expected[1] - expected[0], wrong_image_refused=True, source_window_sha256=digest,
                          restored_epoch_refused=True, wrong_manifest_refused=True)
        finally:
            try:
                if launch and launch.get("launch_id"):
                    w.call("stop", {"launch_id": launch["launch_id"]})
            finally:
                w.process.close()
    checked = json.loads(subprocess.check_output([a.bin / "emucap", "compare-instruction-campaigns", *comparisons]))
    assert checked["first"]["instruction_records"] == expected[1] - expected[0]
    result["guest_dispatch_sha256"] = checked["dispatch_sha256"]
    result["external_split_and_whole"] = True
    result["rehashed_register_and_fence_refused"] = True
    return result
