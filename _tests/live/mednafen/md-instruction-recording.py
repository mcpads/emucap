#!/usr/bin/env python3
"""Verify managed MD dispatch traces against a known cartridge and CPU counters."""
import argparse
import hashlib
import json
from host_identity import host_environment, verify_launch, verify_bundle_host
from pathlib import Path
import runpy
import socket
import subprocess

clock_witness = runpy.run_path(str(Path(__file__).with_name("md-processor-clock.py")))
fixture = clock_witness["fixture"]
McpProcess = clock_witness["McpProcess"]
ROOT = clock_witness["ROOT"]
CLASSES = [
    "frame_boundary",
    "md_instruction_fence",
    "md_cpu_instruction",
    "frame_completed",
]


def verify(bundle, cli, digest, irq):
    receipt = json.loads(
        subprocess.check_output(
            [cli, "verify-instruction-trace", bundle, "--manifest-sha256", digest]
        )
    )
    events = [
        json.loads(line)
        for line in (bundle / "events/segment-000.ndjson").read_text().splitlines()
    ]
    opcodes = [e for e in events if e["class"] == "md_cpu_instruction"]
    coverage = receipt["producer_coverage"]
    assert coverage["status"] == "native_ordinals" and coverage["first_ordinal"] == 0
    assert (
        len(opcodes)
        == receipt["instruction_records"]
        == coverage["end_ordinal_exclusive"]
    )
    assert [e["payload"]["ordinal"] for e in opcodes] == list(range(len(opcodes)))
    first = opcodes[0]["payload"]
    assert first["pc"] == 0x200 and first["ssp"] == first["a7"] == 0xFF8000
    assert first["sr"] & 0x2000
    if irq:
        # The STOP instruction dispatches once per loop; pending idle slices and
        # IRQ delivery never appear as phantom repeated opcodes.
        assert first["opcode"] == 0x33FC
        pcs = [e["payload"]["pc"] for e in opcodes]
        assert pcs.count(0x300) >= 1 and pcs.count(0x20A) < 10
        assert len(opcodes) < 32
    else:
        assert [(e["payload"]["pc"], e["payload"]["opcode"]) for e in opcodes[:6]] == [
            (0x200, 0x4E71),
            (0x202, 0x7001),
            (0x204, 0x5280),
            (0x206, 0x4E40),
            (0x300, 0x4E73),
            (0x208, 0x4E71),
        ]
        assert [
            opcodes[i + 1]["clock"]["tick"] - opcodes[i]["clock"]["tick"]
            for i in range(4)
        ] == [4, 4, 8, 34]
        # Registers describe entry to each opcode, including supervisor stack
        # changes made by TRAP and undone by RTE.
        assert [e["payload"]["d0"] for e in opcodes[1:4]] == [first["d0"], 1, 2]
        assert opcodes[4]["payload"]["a7"] == first["a7"] - 6
        assert opcodes[5]["payload"]["a7"] == first["a7"]
        assert len(receipt["chunks"]) > 1
    projection = hashlib.sha256()
    for event in opcodes:
        registers = dict(event["payload"])
        del registers["epoch"]  # Each process owns its native epoch value.
        projection.update(
            json.dumps(
                [event["clock"]["tick"], registers],
                sort_keys=True,
                separators=(",", ":"),
            ).encode()
            + b"\n"
        )
    return receipt, projection.hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, help="Pin a native binary (default: use managed discovery)")
    parser.add_argument("--mcp", type=Path, default=ROOT / "target/release/emucap-mcp")
    parser.add_argument("--cli", type=Path, default=ROOT / "target/release/emucap")
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    out = args.output.resolve()
    out.mkdir(parents=True, exist_ok=False)
    (out / "bundles").mkdir()
    movie = out / "empty.movie"
    movie.write_text("0:\n1:\n2:\n")
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        port = listener.getsockname()[1]
    env = host_environment(
        args.binary,
        EMUCAP_EMU_HOME=str(out / "home"),
        EMUCAP_PORT=str(port),
        EMUCAP_REPO_ROOT=str(ROOT),
    )
    mcp = McpProcess(args.mcp, env, out / "mcp.log")
    result = {
        "hashes": {
            str(p): hashlib.sha256(p.read_bytes()).hexdigest()
            for p in (args.mcp, args.cli)
        },
        "runs": [],
    }

    def call(name, params):
        response = mcp.tool(name, params)
        with (out / "requests.jsonl").open("a") as log:
            log.write(
                json.dumps(dict(tool=name, arguments=params, response=response)) + "\n"
            )
        return response

    def capture(max_events=None):
        params = dict(
            frames=3,
            origin="reset_release",
            input_path=str(movie),
            require_repeatable=True,
            event_classes=CLASSES,
            output_root=str(out / "bundles"),
            limits={"max_host_ms": 30000},
        )
        if max_events:
            params["limits"]["max_events"] = max_events
        return call(
            "debug",
            dict(
                operation="record_window",
                known_capability_revision=revision,
                arguments=params,
            ),
        )

    try:
        mcp.initialize()
        call("bootstrap", {})
        reference = None
        for i in range(3):
            irq = i == 2
            rom = out / ("irq.md" if irq else "clock.md")
            fixture(rom, interrupt=irq)
            launch = call(
                "launch",
                dict(
                    content_path=str(rom),
                    system="md",
                    name="md-instruction-test",
                    execution_profile="repeatable",
                    start_frozen=True,
                    display=False,
                    sound=False,
                ),
            )
            try:
                source = verify_launch(launch, args.binary)
                result["hashes"][str(source)] = launch["host_build"]["binary_sha256"]
                status = call("status", {})
                assert set(CLASSES) <= {
                    v["id"] for v in status["recording_capability"]["event_classes"]
                }
                revision = status["capability_revision"]
                if i == 1:
                    failed = capture(max_events=32)
                    failed_bundle = Path(failed["bundle_path"])
                    failed_manifest = json.loads(
                        (failed_bundle / "manifest.json").read_text()
                    )
                    assert (
                        failed_manifest["terminal"]["integrity"] != "complete"
                        and failed_manifest["cleanup"]["hooks"] == "released"
                    )
                    assert (
                        subprocess.run(
                            [
                                args.cli,
                                "verify-instruction-trace",
                                failed_bundle,
                                "--manifest-sha256",
                                failed["manifest_sha256"],
                            ],
                            capture_output=True,
                        ).returncode
                        != 0
                    )
                captured = capture()
                bundle = Path(captured["bundle_path"])
                verify_bundle_host(bundle, launch)
                receipt, projection = verify(
                    bundle, args.cli, captured["manifest_sha256"], irq
                )
                assert (
                    json.loads((bundle / "manifest.json").read_text())["cleanup"][
                        "hooks"
                    ]
                    == "released"
                )
                if i == 0:
                    reference = projection
                elif not irq:
                    assert projection == reference
                result["runs"].append(
                    dict(receipt=receipt, projection_sha256=projection)
                )
            finally:
                assert call("stop", {"launch_id": launch["launch_id"]})["stopped"]
    finally:
        mcp.close()
    (out / "result.json").write_text(json.dumps(result, indent=2) + "\n")


if __name__ == "__main__":
    main()
