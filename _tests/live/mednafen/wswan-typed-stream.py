#!/usr/bin/env python3
"""Check returned V30MZ instruction bytes across code, word and segment boundaries."""
import argparse
import shutil
import json
import runpy
import subprocess
import tempfile
from pathlib import Path
from host_identity import (
    file_digest,
    host_environment,
    verify_bundle_host,
    verify_launch,
)

BASE = runpy.run_path(str(Path(__file__).with_name("wswan-cartridge-fetch.py")))
CPU = "wswan_stream_instruction"
CLASSES = ["frame_boundary", CPU, CPU + "_fence", "frame_completed"]


def generated(rom, mode):
    BASE["cartridge"](rom, "banks")
    image = bytearray(rom.read_bytes())
    if mode == "wrap":
        # CS=f000, IP=fffe. A1 obtains its offset with a native word read.
        # Its high byte is physical zero, while separate FETCH calls would
        # wrap IP to f000:0000 and read nonzero cartridge data.
        image[-16:-11] = bytes.fromhex("ea feff 00f0")
        image[-2:] = bytes.fromhex("a1 34")
        image[0x20000:0x20002] = bytes.fromhex("77 f4")
    else:
        code = bytes.fromhex(
            "31c0 8ed8 c70600043412 a10004 3d3412 7502 7402 9090 b90200 e2fe "
            "b90200 be0004 bf1004 f3a4 "
            "c7060005b878 c706020556f4 ea00050000"
        )
        image[0x20000 : 0x20000 + len(code)] = code
    rom.write_bytes(image)


def forged_operand(cli, bundle, work):
    dest = work / "forged"
    shutil.copytree(bundle, dest)
    manifest = dest / "manifest.json"
    m = json.loads(manifest.read_bytes())
    member = next(x for x in m["members"] if x["role"] == "events")
    segment = dest / member["path"]
    rows = [json.loads(line) for line in segment.read_bytes().splitlines()]
    payload = next(
        r["payload"]
        for r in rows
        if r["class"] == CPU and r["payload"]["pc"] == 0xF0004
    )
    data = bytearray.fromhex(payload["stream_le"])
    # Re-hash both the returned ModRM and its matching claimed source byte.
    data[17] ^= 1
    data[18] ^= 1
    payload["stream_le"] = data.hex()
    segment.write_text(
        "".join(json.dumps(r, separators=(",", ":")) + "\n" for r in rows)
    )
    m["counters"]["bytes"] = member["bytes"] = segment.stat().st_size
    member["sha256"] = file_digest(segment)
    manifest.write_text(json.dumps(m, separators=(",", ":")))
    failed = subprocess.run(
        [
            cli,
            "verify-instruction-trace",
            dest,
            "--manifest-sha256",
            file_digest(manifest),
        ],
        capture_output=True,
        text=True,
    )
    assert (
        failed.returncode and "fetch count or digest differs" in failed.stderr
    ), failed
    return failed.stderr.strip()


def run(a, rom, work, mode):
    (work / "bundles").mkdir()
    w = BASE["Witness"](
        work,
        host_environment(
            a.binary,
            EMUCAP_PORT=str(BASE["free_port"]()),
            EMUCAP_EMU_HOME=str(work / "home"),
            EMUCAP_REPO_ROOT=str(a.repo),
        ),
        a.bin / "emucap-mcp",
    )
    launch = None
    try:
        w.process.initialize()
        launch = w.call(
            "launch",
            dict(
                system="wswan",
                content_path=str(rom),
                start_frozen=True,
                sound=False,
                display=False,
            ),
        )
        verify_launch(launch, a.binary)

        def record(origin):
            ref = w.call(
                "debug",
                dict(
                    operation="record_window",
                    known_capability_revision=w.call("status")["capability_revision"],
                    arguments=dict(
                        origin=origin,
                        frames=1,
                        event_classes=CLASSES,
                        output_root=str(work / "bundles"),
                    ),
                ),
            )
            bundle = Path(ref["bundle_path"])
            assert ref["integrity"] == "complete"
            verify_bundle_host(bundle, launch)
            return ref, bundle

        ref, bundle = record("reset_release")
        later = None
        if mode == "retail":
            # Retail begins with REP MOVSW slices that occupy an entire field.
            # Keep the reset basis and scan consecutive fields for the first Jcc.
            for _ in range(12):
                later_ref, later_bundle = record("next_frame_boundary")
                later_rows = [
                    r
                    for line in (later_bundle / "events/segment-000.ndjson")
                    .read_text()
                    .splitlines()
                    if (r := json.loads(line))["class"] == CPU
                ]
                branch = next(
                    (
                        r["payload"]
                        for r in later_rows[:-1]
                        if 0x70 <= r["payload"]["opcode"] <= 0x7F
                    ),
                    None,
                )
                if branch is not None:
                    later = (later_ref, later_bundle, branch)
                    break
                shutil.rmtree(later_bundle)
            assert later is not None, "no native Jcc in twelve additional V30MZ fields"
    finally:
        try:
            if launch:
                w.call("stop", dict(launch_id=launch["launch_id"]))
        finally:
            w.process.close()
    assert ref["integrity"] == "complete"
    digest = ref["manifest_sha256"]
    assert digest == file_digest(bundle / "manifest.json")
    rows = [
        r
        for l in (bundle / "events/segment-000.ndjson").read_text().splitlines()
        if (r := json.loads(l))["class"] == CPU
    ]

    def lookup(row):
        return [
            a.bin / "emucap",
            "lookup-wswan-cartridge-fetch",
            bundle,
            "--manifest-sha256",
            digest,
            "--rom",
            rom,
            "--address",
            hex(row["pc"]),
            "--typed-ordinal",
            str(row["ordinal"]),
        ]

    def take(row):
        return json.loads(subprocess.check_output(lookup(row)))

    result = {
        "server_binary_sha256": file_digest(a.bin / "emucap-mcp"),
        "host": launch["host_build"],
        "media_sha256": file_digest(rom),
        "manifest_sha256": digest,
        "dispatches": len(rows),
    }
    first = rows[0]["payload"]
    result["reset"] = take(first)
    bad = subprocess.run(
        lookup(dict(first, pc=first["pc"] ^ 2)), capture_output=True, text=True
    )
    assert bad.returncode and "different bus PC" in bad.stderr, bad
    if mode == "wrap":
        r = take(rows[1]["payload"])
        obs = r["selected"]["stream_reads"]
        assert [b["address"] for b in obs] == [0xFFFFF, 0] and [
            b["lane"] for b in obs
        ] == [1, 2], obs
        assert (
            obs[1]["file_offset"] is None
            and rom.read_bytes()[0x20000] != obs[1]["returned"]
            and r["observed_successor"]["pc"] == 0xF0001
        ), r
        result["word_ip_wrap"] = r
    if mode == "generated":

        def find(pc):
            return [r["payload"] for r in rows if r["payload"]["pc"] == pc]

        store = take(find(0xF0004)[0])
        assert store["selected"]["typed"]["encoded_hex"] == "c70600043412", store
        load = take(find(0xF000A)[0])
        assert load["observed_successor"]["ax"] == 0x1234, load
        checks = []
        for pc, expected in [
            (0xF0010, False),
            (0xF0012, True),
            (0xF0019, True),
            (0xF0019, False),
        ]:
            matches = find(pc)
            r = take(matches[1 if len(matches) > 1 and not expected else 0])
            t = r["selected"]["typed"]
            assert (
                t["branch"]["taken"] == expected
                and r["observed_successor"]["pc"]
                == (t["direct_target"] if expected else t["fallthrough"])["physical"]
            ), r
            checks.append(r)
        ram = take(find(0x500)[0])
        assert (
            ram["selected"]["typed"]["encoded_hex"] == "b87856"
            and not ram["selected"]["all_instruction_bytes_match_cartridge"]
            and ram["observed_successor"]["ax"] == 0x5678
        ), ram
        rep = take(next(r["payload"] for r in rows if r["payload"]["opcode"] == 0xF3))
        assert rep["selected"]["typed"]["encoded_hex"] == "f3a4", rep
        result.update(
            store=store,
            load=load,
            branches=checks,
            ram=ram,
            rep=rep,
            resealed_modrm_rejected=forged_operand(a.bin / "emucap", bundle, work),
        )
    if mode == "retail":
        rep = next(r["payload"] for r in rows if r["payload"]["rep_refetch"])
        result["refetched_rep"] = take(rep)
        later_ref, bundle, jcc = later
        digest = later_ref["manifest_sha256"]
        r = take(jcc)
        t = r["selected"]["typed"]
        assert (
            r["observed_successor"]["pc"]
            == (t["direct_target"] if t["branch"]["taken"] else t["fallthrough"])[
                "physical"
            ]
        ), r
        result["branch"] = r
    return result


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--repo", type=Path, default=BASE["ROOT"])
    p.add_argument("--bin", type=Path, required=True)
    p.add_argument("--binary", type=Path)
    p.add_argument("--output", required=True, type=Path)
    p.add_argument("--retail", type=Path)
    a = p.parse_args()
    a.repo = a.repo.resolve()
    a.bin = a.bin.resolve()
    a.output.mkdir(exist_ok=False, parents=True)
    for mode in ["generated", "wrap", "retail"] if a.retail else ["generated", "wrap"]:
        with tempfile.TemporaryDirectory(dir=a.output) as tmp:
            work = Path(tmp)
            rom = a.retail.resolve() if mode == "retail" else work / "native.ws"
            if mode != "retail":
                generated(rom, mode)
            result = run(a, rom, work, mode)
            (a.output / (mode + ".json")).write_text(
                json.dumps(result, indent=2) + "\n"
            )
