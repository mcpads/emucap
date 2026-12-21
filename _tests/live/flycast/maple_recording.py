#!/usr/bin/env python3
"""Verify Dreamcast standard pad Maple writes, guest IRQ consumption, marked restore and replay."""
import argparse
import json
from pathlib import Path
import struct
import subprocess

from saved_window import capture, cli, index, launch, packet, forged_marker
from maple_response import vblank_guest, ENTRY, COPY, RESPONSE, write_elf

EVENT = "dreamcast_maple_publication"
FENCE = "dreamcast_maple_fence"
FORMAT = "dreamcast_maple_pad0_replay_v1"


def record(debug, folder, frames, save=None, words=None, refuse=False):
    cpu_fence = "dreamcast_sh4_save_fence" if save else "dreamcast_sh4_instruction_fence"
    params = dict(origin="external_save_alignment" if save else "next_frame_boundary", frames=frames,
                  output_root=str(folder), limits={"max_host_ms":120000},
                  event_classes=["frame_boundary","dreamcast_sh4_instruction",cpu_fence,EVENT,FENCE,"frame_completed"])
    if save:
        params["save_start"] = save
    if words is not None:
        params["poll_replay"] = dict(format=FORMAT,entries=[dict(selector=0,controller_word=v) for v in words])
    return debug("record_window", params, refuse)


def verify(args,ref):
    assert ref["integrity"] == "complete" and ref["dropped"] == 0, ref
    bundle=Path(ref["bundle_path"])
    proof=cli(args,"verify-controller-polls",bundle,"--manifest-sha256",ref["manifest_sha256"])
    rows=[]
    for chunk in sorted((bundle/"events").glob("*.ndjson")):
        for line in chunk.open():
            if EVENT in line:
                row=json.loads(line)
                if row["class"]==EVENT:
                    rows.append(row)
    assert len(rows)==proof["polls"]
    return proof, rows


def ram(w,offset):
    return bytes.fromhex(w.call("read_memory",dict(memory_type="ram",address=(ENTRY & 0xffffff)+offset,length=16))["hex"])


def main():
    p=argparse.ArgumentParser(description=__doc__)
    for name in ("repo","bin","output"):
        p.add_argument("--"+name,type=Path,required=True)
    p.add_argument("--native", type=Path, help="Override the default native executable for candidate qualification.")
    p.add_argument("--case", choices=["normal","swapped","inherited","unrelated"],default="normal")
    p.add_argument("--retail", type=Path, help="Observe one marked field of this private optical image.")
    p.add_argument("--frame", type=int, default=400)
    args=p.parse_args()
    args.output.mkdir(exist_ok=False)
    args.media=args.retail or args.output/"guest.elf"
    args.content=args.media
    args.frame=args.frame if args.retail else 30
    args.runtime_paths=set()
    swapped=args.case=="swapped"
    if not args.retail:
        write_elf(args.media,vblank_guest(swapped,forged=args.case=="unrelated",
                                          delayed=args.case=="inherited",wrong_function=args.case=="unrelated"))
    pending=args.output/"pending.mark"
    final=args.output/"final.mark"
    with launch(args,"source") as (w,debug,folder):
        w.call("save_state",dict(path=str(pending),mark_external_origin=True))
        _,source,raw=packet(pending)
        offset=source["maple_queue_offset"]
        count,=struct.unpack_from("<I",raw,offset)
        assert count==source["maple_queue_count"]
        if args.case == "inherited":
            # The next scheduler tick can commit a queued reply after the VBlank snapshot.
            # Only the saved-origin refusal is under test here.
            original, samples = {}, []
        else:
            baseline=record(debug,folder,1)
            original,samples=verify(args,baseline)
        wire=b"" if args.retail else ram(w,RESPONSE)
        if not args.retail: assert wire==ram(w,COPY)
        if not args.retail and args.case=="unrelated":
            assert not samples and wire[0]==8
        elif not args.retail and args.case!="inherited":
            assert len(samples)==1 and samples[0]["payload"]["native_le"]==wire.hex(),(samples,wire.hex())
    with launch(args,"calibrator") as (w,debug,_):
        debug("calibrate_saved_dispatch",dict(path=str(pending),output_path=str(final)))
    save=cli(args,"inspect-flycast-save",final)
    results={"source_pending":count,"original":original,"dma":wire.hex(),"case":args.case}
    if args.retail:
        assert count==0, "retail saved origin contains pending DMA replies"
        with launch(args,"restore") as (w,debug,folder):
            restored,rows=verify(args,record(debug,folder,1,save))
            def observations(events):
                return [(e["frame"],e["clock"]["tick"],{k:v for k,v in e["payload"].items()
                         if k not in ("epoch","ordinal","next_cpu_ordinal")}) for e in events]
            assert observations(samples)==observations(rows)
            assert original["instruction_trace"]["instruction_records"] == restored["instruction_trace"]["instruction_records"]
            results["restored"]=restored
    elif args.case=="inherited":
        assert count>0,source
        with launch(args,"negative") as (w,debug,folder):
            before=w.call("get_state")["state"]
            record(debug,folder,1,save,refuse=True)
            assert before==w.call("get_state")["state"]
            positive=capture(debug,folder,1,save)
            assert positive["integrity"]=="complete"
        # Point the marker at a genuine zero elsewhere in the identical raw state.
        # The producer checks the deserializer's actual cursor before arming.
        magic,marker,raw=packet(final)
        forged=folder/"false-empty.mark"
        at=raw.index(b"\x00"*4,32)
        forged_marker(forged,{**marker,"maple_queue_count":0},raw,"maple_queue_offset",at,magic)
        check = subprocess.run([args.bin / "emucap", "inspect-flycast-save", forged],
                               capture_output=True, text=True)
        assert check.returncode and "raw serializer layout" in check.stderr, check
        results["false_empty_refused"] = True
    else:
        assert count==0,source
        words=[] if args.case=="unrelated" else [0x06fa,0x06fc]
        campaigns=[]
        for label,parts in [("split",[1,1]),("whole",[2])]:
            with launch(args,label) as (w,debug,folder):
                refs=[]
                proofs=[]
                for n,frames in enumerate(parts):
                    first=sum(parts[:n])
                    assigned=words[first:first+frames]
                    ref=record(debug,folder,frames,save if n==0 else None,assigned)
                    proof,rows=verify(args,ref)
                    assert len(rows)==len(assigned) and proof["replayed"]==len(rows)
                    for row,word in zip(rows,assigned):
                        payload=row["payload"]
                        native=bytes.fromhex(payload["native_le"])
                        applied=bytes.fromhex(payload["applied_le"])
                        fmt=">4I" if swapped else "<4I"
                        native_values=struct.unpack(fmt,native)
                        applied_values=struct.unpack(fmt,applied)
                        assert applied_values[:2]==native_values[:2] and applied_values[3]==native_values[3]
                        assert applied_values[2]==(native_values[2]&~0x06fe)|word
                    if rows:
                        applied=bytes.fromhex(rows[-1]["payload"]["applied_le"])
                        assert applied==ram(w,RESPONSE)==ram(w,COPY)
                    refs.append(ref)
                    proofs.append(proof)
                campaigns.append(index(args,folder,refs,source["saved_frame"],sum(parts)))
                results[label]=proofs
        results["comparison"]=cli(args,"compare-instruction-campaigns",*campaigns)
        if args.case=="normal":
            with launch(args,"short-plan") as (w,debug,folder):
                ref=record(debug,folder,1,save,[])
                assert ref["integrity"]!="complete",ref
                results["short_plan"]=ref["integrity"]
    (args.output/"result.json").write_text(json.dumps(results,indent=2)+"\n")


if __name__=="__main__":
    main()
