#!/usr/bin/env python3
"""Check real TLCS decoder lanes, branch successors, RAM and flash status on both machines."""

import argparse
import importlib.util
import json
import subprocess
import sys
import tempfile
from pathlib import Path

from dispatch_window import dispatch_window
from saturn_shared_reseal import reseal
from host_identity import host_environment, verify_bundle_host, verify_launch

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "_tests/live"))
from observation_speed import Witness, free_port  # noqa: E402

spec = importlib.util.spec_from_file_location(
    "ngp_fixture", Path(__file__).with_name("ngp-cartridge-fetch.py")
)
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)
ROW = "ngp_tlcs_program_instruction"
FENCE = "ngp_tlcs_program_fence"


def mutate(rows, kind):
    if kind == "count":
        close = next(
            r["payload"]
            for r in rows
            if r["class"] == FENCE and r["payload"]["closing"]
        )
        close["program_byte_count"] += 1
    else:
        for r in rows:
            p = r["payload"]
            if r["class"] == ROW and p["pc"] == 0x220000:
                assert p["program_sources"] == "02" and p["program_bytes"] == "ff"
                p["program_sources"] = "01"
                return
        raise AssertionError("flash response absent")


def run(args, media, mode, out):
    out.mkdir()
    bundles = out / "bundles"
    bundles.mkdir()
    env = host_environment(
        args.binary,
        EMUCAP_REPO_ROOT=str(args.repo),
        EMUCAP_EMU_HOME=str(out / "home"),
        EMUCAP_PORT=str(free_port()),
    )
    witness = Witness(out, env, args.server)
    launch = None
    try:
        witness.process.initialize()
        witness.call("bootstrap")
        launch = witness.call(
            "launch",
            dict(
                system="ngp",
                content_path=str(media),
                start_frozen=True,
                sound=False,
                display=False,
            ),
        )
        verify_launch(launch, args.binary)
        status = witness.call("status")
        boot_mode = int(
            witness.call(
                "read_memory", {"memory_type": "ram", "address": 0x2F91, "length": 1}
            )["hex"],
            16,
        )
        if mode != "retail":
            assert boot_mode == media.read_bytes()[0x23]

        trace, fences, _, rows = dispatch_window(
            witness.call,
            args.cli,
            bundles,
            status,
            "reset_release",
            "ngp",
            80,
            opcode=ROW,
            fence=FENCE,
        )
        bundle = bundles / trace["capture_id"]
        verify_bundle_host(bundle, launch)
        end = fences[-1]["payload"]
        assert fences[0]["payload"]["ordinal"] == fences[0]["clock"]["tick"] == 0
        assert (
            end["program_rows"] == trace["instruction_records"]
            and end["program_byte_count"] >= end["program_rows"]
        )

        def command(ordinal, rom=media):
            return [
                args.cli,
                "lookup-ngp-dispatch",
                bundle,
                "--manifest-sha256",
                trace["manifest_sha256"],
                "--rom",
                rom,
                "--ordinal",
                str(ordinal),
            ]

        def at(pc, index=0):
            ordinal = [
                r["payload"]["ordinal"] for r in rows if r["payload"]["pc"] == pc
            ][index]
            return json.loads(subprocess.check_output(command(ordinal)))

        def check_flow(result):
            assert (
                result["dispatch"]["typed"]["static_control"]["direct_target"]
                == result["next_dispatch"]["pc"]
            )

        receipt = {
            "manifest_sha256": trace["manifest_sha256"],
            "boot_mode_byte": boot_mode,
            "rows": end["program_rows"],
            "bytes": end["program_byte_count"],
            "native_digest": end["native_program_sha256"],
            "host": launch["host_build"],
        }
        if mode == "cart":
            call = at(0x200100)
            check_flow(call)
            assert (
                call["dispatch"]["registers"]["xsp"] - 4
                == call["next_dispatch"]["registers"]["xsp"]
            )
            assert [x["offset"] for x in call["dispatch"]["services"]] == list(
                range(0x100, 0x104)
            )
            assert all(x["matches_original"] for x in call["dispatch"]["services"])
            changed = at(0x200300, 1)["dispatch"]["services"][0]
            high = at(0x800300)["dispatch"]["services"][0]
            ram = at(0x4100)["dispatch"]["services"][0]
            ordinary = at(0x220000)["dispatch"]["services"][0]
            assert (
                changed["original_byte"] == 0
                and changed["value"] == 0x10
                and not changed["matches_original"]
            )
            assert (
                high["offset"] == 0x200300
                and ram["source"] == "work_ram"
                and ordinary["source"] == "cartridge_backing"
            )
            immediates = []
            for opcode, data, value in (
                (0x30, "303412", 0x1234),
                (0x40, "4078563412", 0x12345678),
            ):
                row = next(r for r in rows if r["payload"]["opcode"] == opcode)
                result = at(row["payload"]["pc"])
                assert result["dispatch"]["typed"]["encoded_hex"] == data
                bank = result["dispatch"]["typed"]["register_bank"]
                mask = 0xFFFF if opcode == 0x30 else 0xFFFFFFFF
                assert (
                    result["next_dispatch"]["registers"][f"xwa{bank}"] & mask == value
                )
                immediates.append(result)
            branches = [
                at(r["payload"]["pc"]) for r in rows if r["payload"]["opcode"] == 0x67
            ]
            assert len(branches) == 2
            for result, taken in zip(branches, [False, True]):
                operand = result["dispatch"]["typed"]
                branch = operand["conditional_branch"]
                assert branch["condition"] == "Carry" and branch["formula"] == "C"
                assert branch["flags"]["C"] is taken and branch["taken"] is taken
                target = "direct_target" if taken else "fallthrough"
                assert (
                    operand["static_control"][target] == result["next_dispatch"]["pc"]
                )
            receipt.update(
                branches=branches,
                immediates=immediates,
                call=call,
                changed=changed,
                high=high,
                ram=ram,
                ordinary=ordinary,
            )
        elif mode == "status":
            jump = at(0x4106)
            check_flow(jump)
            served = at(0x220000)["dispatch"]["services"][0]
            assert all(x["source"] == "work_ram" for x in jump["dispatch"]["services"])
            assert served == dict(address=0x220000, value=0xFF, source="flash_status")
            receipt.update(jump=jump, served=served)
            receipt["resealed_refusals"] = reseal(
                args.cli,
                bundle,
                {
                    k: "native TLCS-900/H program read count or digest differs"
                    for k in ("count", "source")
                },
                mutate,
            )
        else:
            receipt["first"] = json.loads(subprocess.check_output(command(0)))
            if receipt["first"]["dispatch"]["typed"]["form"] == "Main(CallDirect24)":
                first = receipt["first"]
                check_flow(first)
                assert (
                    first["dispatch"]["registers"]["xsp"] - 4
                    == first["next_dispatch"]["registers"]["xsp"]
                )
        absent = subprocess.run(command(end["ordinal"]), capture_output=True, text=True)
        assert absent.returncode and "ordinal absent" in absent.stderr
        receipt["ordinal_absent_rejected"] = True
        return receipt
    finally:
        try:
            if launch is not None:
                witness.call("stop", {"launch_id": launch["launch_id"]})
        finally:
            witness.process.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", type=Path, default=ROOT)
    parser.add_argument("--server", type=Path, required=True)
    parser.add_argument("--cli", type=Path, required=True)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--retail", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    results = {}
    for model in ("mono", "color"):
        for mode in ("cart", "status"):
            with tempfile.TemporaryDirectory(prefix="ngp-program-") as d:
                root = Path(d)
                cart = root / ("guest.ngp" if model == "mono" else "guest.ngc")
                fixture.fixture(cart, status_probe=mode == "status")
                image = bytearray(cart.read_bytes())
                image[0x23] = 0 if model == "mono" else 0x10
                if mode == "cart":
                    loop = image.index(bytes.fromhex("68fe"), 0x100, 0x300)
                    test = bytes.fromhex(
                        "30 34 12 40 78 56 34 12 10 67 01 11 67 01 00 68 fe"
                    )
                    image[loop : loop + len(test)] = test
                if mode == "status":
                    image[0x20000] = 0xFF
                cart.write_bytes(image)
                results[f"{model}_{mode}"] = run(args, cart, mode, root / "run")
                args.output.write_text(json.dumps(results, indent=2) + "\n")
    if args.retail:
        with tempfile.TemporaryDirectory(prefix="ngp-program-") as d:
            results["retail"] = run(
                args, args.retail.resolve(), "retail", Path(d) / "run"
            )
            args.output.write_text(json.dumps(results, indent=2) + "\n")


if __name__ == "__main__":
    main()
