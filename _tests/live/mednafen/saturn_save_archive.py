"""Independent public captures of a qualified Saturn master frame save."""

from pathlib import Path
import hashlib
import json
import subprocess

from saturn_save_negative import rejected_request, rehashed


def cli(a, *args):
    return json.loads(subprocess.check_output([a.bin / "emucap", *map(str, args)]))


def runtime_identity(ref):
    manifest = (Path(ref["bundle_path"]) / "manifest.json").read_bytes()
    assert hashlib.sha256(manifest).hexdigest() == ref["manifest_sha256"]
    runtime = json.loads(manifest)["runtime"]
    return {k: runtime[k] for k in (
        "server_build", "adapter_build", "emulator_build", "emulator_patchset_sha256"
    )}


def campaign(a, temp, path, original, launch):
    save = cli(a, "inspect-saturn-save", path)
    assert save["alignment"] == original
    profiles = {"split": [1] * a.archive_frames, "whole": [a.archive_frames]}
    results = {}
    negatives = {}
    for name, partition in profiles.items():
        folder = temp / ("archive-" + name)
        with launch(a, folder) as (w, host):
            status = w.call("status")
            caps = status["recording_capability"]
            assert caps["origins"] == ["next_frame_boundary", "external_save_alignment"]
            refs = []
            mans = []
            checks = []
            for n, count in enumerate(partition):
                origin = "next_frame_boundary" if n else "external_save_alignment"
                fence = (
                    "saturn_master_instruction_fence"
                    if n
                    else "saturn_master_save_fence"
                )
                opts = dict(
                    origin=origin,
                    frames=count,
                    output_root=str(folder),
                    limits={"max_host_ms": 30000},
                    event_classes=[
                        "frame_boundary",
                        "saturn_master_instruction",
                        fence,
                        "frame_completed",
                    ],
                )
                if not n:
                    opts["save_start"] = save
                    if name == "split":
                        negatives["wrong_first_register"] = rejected_request(
                            w, opts, True
                        )
                        negatives["wrong_save_sha256"] = rejected_request(
                            w, opts, False
                        )
                res = w.call(
                    "debug",
                    dict(
                        operation="record_window",
                        arguments=opts,
                        known_capability_revision=w.call("status")[
                            "capability_revision"
                        ],
                    ),
                )
                assert res["integrity"] == "complete" and res["dropped"] == 0, res
                root = Path(res["bundle_path"])
                proof = cli(
                    a,
                    "verify-instruction-trace",
                    root,
                    "--manifest-sha256",
                    res["manifest_sha256"],
                )
                assert proof["instruction_records"] > 0
                refs.append({k: res[k] for k in ("bundle_path", "manifest_sha256")})
                man = json.loads((root / "manifest.json").read_text())
                mans.append(man)
                assert (
                    man["runtime"]["content"]["sha256"]
                    == original["media_graph_sha256"]
                )
                checks.append(
                    {
                        "manifest_sha256": res["manifest_sha256"],
                        "instruction_records": proof["instruction_records"],
                    }
                )
            scope = dict(
                origin="external_save_alignment",
                f_start=mans[0]["scope"]["f_start"],
                f_end=mans[-1]["scope"]["f_end"],
            )
            idx = folder / "campaign.jsonl"
            idx.write_text("".join(json.dumps(e) + "\n" for e in [scope, *refs]))
            results[name] = dict(
                index=str(idx), checks=checks, runtime=mans[0]["runtime"]
            )
    for label in ("first-register", "opening-graph", "closing-graph"):
        bundle = Path(
            json.loads(Path(results["split"]["index"]).read_text().splitlines()[1])[
                "bundle_path"
            ]
        )
        negatives[label] = rehashed(a, bundle, temp, label)
    comparison = cli(
        a,
        "compare-instruction-campaigns",
        results["split"].pop("index"),
        results["whole"].pop("index"),
    )
    return dict(
        results=results,
        negatives=negatives,
        dispatch_sha256=comparison["dispatch_sha256"],
        instruction_records=comparison["first"]["instruction_records"],
    )
