"""Inspect a native opcode window through the public recorder and independent reader."""
import hashlib
import json
from pathlib import Path
import subprocess


def dispatch_window(call, cli, bundles, status, origin, system, sample_count, *, relative_to_start=False,
                    opcode=None, fence=None, frames=1):
    opcode = opcode or system + "_cpu_instruction"
    fence = fence or system + "_instruction_fence"
    result = call("debug", dict(operation="record_window",
        known_capability_revision=status["capability_revision"], arguments=dict(
            frames=frames, origin=origin, event_classes=["frame_boundary", opcode, fence, "frame_completed"],
            limits={"max_host_ms": 30000}, output_root=str(bundles))))
    bundle = Path(result["bundle_path"])
    receipt = json.loads(subprocess.check_output([cli, "verify-instruction-trace", bundle,
        "--manifest-sha256", result["manifest_sha256"]]))
    assert receipt["producer_coverage"]["status"] == "native_ordinals", receipt
    digest = hashlib.sha256()
    first, fences = [], []
    count = 0
    with (bundle / "events/segment-000.ndjson").open() as stream:
        for line in stream:
            event = json.loads(line)
            if event["class"] == fence:
                fences.append(event)
            elif event["class"] == opcode:
                count += 1
                sample = dict(event["payload"])
                del sample["epoch"]
                tick = event["clock"]["tick"]
                if relative_to_start:
                    sample["ordinal"] -= fences[0]["payload"]["ordinal"]
                    tick -= fences[0]["clock"]["tick"]
                digest.update(json.dumps([tick, sample],
                    sort_keys=True, separators=(",", ":")).encode() + b"\n")
                if len(first) < sample_count:
                    first.append(event)
    assert count == receipt["instruction_records"]
    assert [f["payload"]["closing"] for f in fences] == [False, True]
    return receipt, fences, digest.hexdigest(), first
