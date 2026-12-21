#!/usr/bin/env python3
"""Record a two-field command/reply exchange from independent native state restores."""
import argparse
import hashlib
import json
from pathlib import Path
import tempfile

from neogeo_controller_recording import prepare_guest
from neogeo_transfer_forgery import check as forgeries
from neogeo_joint_recording import CLASSES, LATCH
from neogeo_saved_dispatch import BIOS, ROOT, cli, index, launch

TRANSFER = "neogeo_sound_transfer"


def capture(args, folder, saved, windows):
    with launch(args, folder) as (w, _):
        assert w.call("load_state", dict(path=str(saved)))["status"] == "completed"
        assert w.call("step", dict(unit="frames", count=1))["status"] == "completed"
        status = w.call("status")
        classes = [TRANSFER if c == LATCH else c for c in CLASSES]
        assert set(classes) <= {c["id"] for c in status["recording_capability"]["event_classes"]}
        output = folder / "bundles"
        output.mkdir()
        refs = []
        for count in windows:
            ref = w.call("debug", dict(operation="record_window",
                         known_capability_revision=status["capability_revision"],
                         arguments=dict(frames=count, origin="next_frame_boundary", event_classes=classes,
                                        output_root=str(output), limits=dict(max_host_ms=60000))))
            proof = cli(args, "verify-instruction-trace", ref["bundle_path"],
                        "--manifest-sha256", ref["manifest_sha256"])
            assert proof["instruction_records"] > 0
            refs.append(ref)
        index_path, campaign = index(args, folder, refs)
        summary = campaign["neo_sound_transfers"]
        if args.mode == "guest":
            assert min(summary["linked_guest_reads"]) > 0 and summary["unread_submissions_replaced"][0] > 0, summary
            cmd, reply = summary["first_delivery"]
            assert cmd["sender_last_dispatch"]["pc"] in (0x100800, 0x100810, 0x100818)
            assert cmd["receiver_last_dispatch"]["pc"] == 0xf805
            assert reply["sender_last_dispatch"]["pc"] == 0xf80a
            assert reply["receiver_last_dispatch"]["pc"] == 0x100820
            ram = w.call("read_memory", dict(memory_type="ram",address=0x102000 if args.system=="neogeo_cd" else 0x2000,length=1))
            assert int(ram["hex"], 16) in (0xa5, 0x5a), ram
        else:
            assert summary["linked_guest_reads"][0] > 0, summary
            ram = None
        rejected = forgeries(args.bin/"emucap", Path(refs[0]["bundle_path"])) if args.mode=="guest" and len(windows)==2 else {}
        return index_path, dict(semantic_rejections=rejected, transfers=summary, guest_ram=ram, runtime=campaign["runtime"],
                                manifests=[r["manifest_sha256"] for r in refs])


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--system", choices=BIOS, required=True)
    for key in ("bios", "content", "output"):
        p.add_argument("--"+key, type=Path, required=True)
    p.add_argument("--bin", type=Path, default=ROOT/"target/release")
    p.add_argument("--binary", type=Path)
    p.add_argument("--hash-dir", type=Path)
    group = p.add_mutually_exclusive_group()
    group.add_argument("--stock-frame", type=int, help="Save untouched stock guest at this native screen frame")
    group.add_argument("--save", type=Path, help="Ordinary unmodified guest state for stock software")
    args = p.parse_args()
    for key, value in vars(args).items():
        if isinstance(value, Path):
            setattr(args, key, value.resolve())
    args.mode = "stock" if args.save or args.stock_frame is not None else "guest"
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="neo-transfer-") as scratch:
        root = Path(scratch).resolve()
        script = "neogeo_sound_stock_save.lua" if args.stock_frame is not None else "neogeo_sound_command_guest.lua"
        saved = args.save or prepare_guest(args, root, script, args.stock_frame)
        split, a = capture(args, root/"split", saved, [1, 1])
        whole, b = capture(args, root/"whole", saved, [2])
        comparison = cli(args, "compare-instruction-campaigns", split, whole)
        assert a["transfers"] == b["transfers"]
        args.output.write_text(json.dumps(dict(system=args.system, mode=args.mode,
            save_sha256=hashlib.sha256(saved.read_bytes()).hexdigest(),
            split=a, whole=b, comparison=comparison), indent=2)+"\n")


if __name__ == "__main__":
    main()
