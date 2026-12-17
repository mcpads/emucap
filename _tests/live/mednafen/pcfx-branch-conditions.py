#!/usr/bin/env python3
"""Compare all legal V810 branch conditions with the next native dispatch at each PSW combination."""
import argparse
import hashlib
import json
from pathlib import Path
import runpy
import struct
import subprocess
import tempfile

HERE = Path(__file__).resolve().parent
ipl = runpy.run_path(str(HERE / "pcfx-ipl-fetch.py"))
make_disc = runpy.run_path(str(HERE / "pcfx-timer-boot.py"))["make_disc"]
ENTRY = 0x10000
PREDICATES = (
    "OV", "CY", "Z", "CY || Z", "S", "true", "S != OV", "Z || (S != OV)",
    "!OV", "!CY", "!Z", "!CY && !Z", "!S", None, "S == OV", "!Z && (S == OV)",
)


def program():
    code = bytearray()
    cases = {}
    for flags in range(16):
        # ORI r0, r1, mask and LDSR r1, PSW. Keep interrupts masked.
        code.extend(struct.pack("<3H", 0xB020, 0x1000 | flags, 0x7000 | (1 << 5) | 5))
        for condition in range(16):
            pc = ENTRY + len(code)
            cases[pc] = flags, condition
            # Field D encodes NOP with displacement zero. Other conditions skip MOV r0,r0.
            displacement = 0 if condition == 13 else 4
            code.extend(struct.pack("<2H", 0x8000 | (condition << 9) | displacement, 0))
    code.extend(struct.pack("<H", 0x6800))  # HALT
    assert len(code) <= 2048
    return bytes(code), cases


def reject_changed_extension(cli, bundle):
    manifest_path = bundle / "manifest.json"
    manifest = json.loads(manifest_path.read_bytes())
    for member in (m for m in manifest["members"] if m["role"] == "events"):
        segment = bundle / member["path"]
        lines = segment.read_bytes().splitlines(keepends=True)
        for i, line in enumerate(lines):
            event = json.loads(line)
            p = event["payload"]
            if event["class"] != "pcfx_v810_program_instruction" or p["pc"] != ENTRY:
                continue
            assert p["program_bytes"] == 4
            p["extension"] ^= 1
            lines[i] = (json.dumps(event, separators=(",", ":")) + "\n").encode()
            changed = b"".join(lines)
            manifest["counters"]["bytes"] += len(changed) - member["bytes"]
            member.update(bytes=len(changed), sha256=hashlib.sha256(changed).hexdigest())
            segment.write_bytes(changed)
            blob = json.dumps(manifest, separators=(",", ":")).encode()
            manifest_path.write_bytes(blob)
            attempt = subprocess.run([cli, "verify-instruction-trace", bundle,
                "--manifest-sha256", hashlib.sha256(blob).hexdigest()], capture_output=True, text=True)
            assert attempt.returncode and "V810 native program count or digest differs" in attempt.stderr, attempt
            return
    raise AssertionError("missing four-byte generated IPL entry")


def run(a):
    code, cases = program()
    with tempfile.TemporaryDirectory() as name:
        tmp = Path(name)
        cue, _ = make_disc(tmp, a.loader_track, code)
        bundles = tmp / "bundles"
        bundles.mkdir()
        env = ipl["host_environment"](a.mednafen, EMUCAP_REPO_ROOT=str(a.repo),
            EMUCAP_PORT=str(ipl["free_port"]()), EMUCAP_EMU_HOME=str(tmp / "home"),
            EMUCAP_PCFX_BIOS=str(a.bios))
        w = ipl["Witness"](tmp, env, a.server)
        host = None
        try:
            w.process.initialize()
            host = w.launch_frozen("pcfx", cue, media_members=["audio.bin", "fixture.sbi", "track.bin"])
            ipl["verify_launch"](host, a.mednafen)
            ipl["warmup"](w, w.call("status"), 881)
            bundle, digest = ipl["record_ipl_field"](w, bundles, True)
            ipl["verify_bundle_host"](bundle, host)
            selected = []
            for page in sorted((bundle / "events").glob("*.ndjson")):
                with page.open() as f:
                    for e in map(json.loads, f):
                        if e["class"] == "pcfx_v810_program_instruction" and e["payload"]["pc"] in cases:
                            selected.append(e["payload"]["ordinal"])
            assert len(selected) == len(cases) == 256, len(selected)
            command = [a.cli, "lookup-pcfx-ipl-fetch", bundle, "--cue", cue, "--manifest-sha256", digest,
                       "--address", hex(ENTRY), "--ipl-ordinals", ",".join(map(str, selected))]
            report = json.loads(subprocess.check_output(command))
            seen = set()
            taken = 0
            for r in report["ipl_dispatches"]:
                pc = r["pc"]
                flags, condition = cases[pc]
                assert r["psw"] & 15 == flags and r["matches_ipl"], r
                assert (flags, condition) not in seen and r["changed_registers"] == [], r
                seen.add((flags, condition))
                assert r.get("branch_predicate") == PREDICATES[condition], r
                if condition == 13:
                    assert r["instruction"] == "Nop" and r["next_pc"] == r["fallthrough"] == pc + 2
                else:
                    assert r["direct_target"] == pc + 4 and r["next_pc"] == r["expected_branch_pc"], r
                    assert r["next_pc"] == pc + (4 if r["branch_taken"] else 2), r
                    taken += int(r["branch_taken"])
            assert len(seen) == 256
            reject_changed_extension(a.cli, bundle)
            a.output.write_text(json.dumps(dict(host=host["host_build"], manifest_sha256=digest,
                instruction_records=report["instruction_records"], condition_cases=240,
                taken=taken, fallthrough=240-taken, nop_cases=16, resealed_extension_rejected=True), indent=2)+"\n")
        finally:
            try:
                if host:
                    w.call("stop", {"launch_id": host["launch_id"]})
            finally:
                w.process.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ["bios", "loader-track", "repo", "server", "cli", "output"]:
        parser.add_argument("--" + arg, type=Path, required=True)
    parser.add_argument("--mednafen", type=Path)
    run(parser.parse_args())
