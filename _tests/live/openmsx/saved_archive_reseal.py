#!/usr/bin/env python3
"""Check that independently resealed MSX save/first-dispatch contradictions are refused."""
import argparse
import gzip
import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from xml.etree import ElementTree as ET

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "mednafen"))
from host_identity import file_digest

FIELDS = {
    "first-opcode": "opcode",
    "first-af2": "af2",
    "first-iff1": "iff1",
    "first-clock": "tick",
    "opening-clock": "tick",
}
NATIVE = {
    "saved-vdp": ("machine/config/device[@type='VDP']/frameCount", "vdp_frame"),
    "saved-clock": ("machine/cpu/z80/clock/lastTick/time", "tick"),
    "saved-sp": ("machine/cpu/z80/regs/sp", "sp"),
    "saved-cartridge": (
        "machine/extensions/item/config/extension/devices/primary/secondary/ROM/rom/resolvedSha1",
        None,
    ),
}


FIRMWARE = ("firmware-filename", "firmware-device", "firmware-sha1")


IC18 = (
    "ic18-empty-resolved-sha1",
    "ic18-window-base",
    "ic18-window-size",
    "ic18-sibling-owner",
)


def change_ic18(node, case):
    devices = node.find("machine/config/config/msxconfig/devices")
    (owner,) = [d for d in devices.iter() if d.get("id") == "MSX BIOS with BASIC ROM"]
    (rom,) = [
        r for r in owner.findall("rom") if r.findtext("filename") == "fs-a1wsx_IC18.rom"
    ]
    assert rom.find("resolvedSha1") is None
    window = rom.find("window")
    assert window.attrib == {"base": "0x70000", "size": "0x8000"}
    if case == "ic18-empty-resolved-sha1":
        ET.SubElement(rom, "resolvedSha1")
    elif case == "ic18-window-base":
        window.set("base", "0x60000")
    elif case == "ic18-window-size":
        window.set("size", "0x4000")
    else:
        # The previous sibling owns no ROM. The actual ROM device has no id.
        # A reader retaining the last id across closed XML elements attributes this ROM to the decoy.
        (parent,) = [p for p in devices.iter() if owner in list(p)]
        previous = ET.Element(owner.tag, {"id": owner.attrib.pop("id")})
        parent.insert(list(parent).index(owner), previous)
        return "missing saved firmware device owner"
    return "unrecognized or resolved composite firmware alternative"


def change_digest(value):
    return ("0" if value[0] != "0" else "1") + value[1:]


def change_state(node, case):
    if case in IC18:
        return change_ic18(node, case)
    if case in FIRMWARE:
        devices = node.find("machine/config/config/msxconfig/devices")
        device = next(
            device
            for device in devices.iter()
            if device.get("id") and device.find("rom/resolvedSha1") is not None
        )
        if case == "firmware-filename":
            name = device.find("rom/filename")
            name.text = "other-" + name.text
            return "missing native firmware"
        if case == "firmware-device":
            device.set("id", "other-" + device.get("id"))
        else:
            sha = device.find("rom/resolvedSha1")
            sha.text = change_digest(sha.text)
        return "incorrect saved firmware device or resolved sha-1"
    path, key = NATIVE[case]
    (field,) = node.findall(path)
    if key is None:
        field.text = change_digest(field.text)
        return "saved cartridge or firmware differs"
    field.text = str(int(field.text) ^ 1)
    return f"differs at {key}"


def encoded(obj):
    return json.dumps(obj, separators=(",", ":"), ensure_ascii=False).encode()


def member(m, role):
    (item,) = [x for x in m["members"] if x["role"] == role]
    return item


def rewrite(target, desc, data):
    path = target / desc["path"]
    mode = path.stat().st_mode & 0o777
    path.chmod(mode | 0o200)
    path.write_bytes(data)
    path.chmod(mode)
    desc.update(sha256=file_digest(path), bytes=len(data))


def alter(target, m, case):
    anchor = m["request"]["save_start"]
    if case in FIELDS:
        desc = member(m, "events")
        events = (target / desc["path"]).read_bytes().splitlines(keepends=True)
        for i, line in enumerate(events):
            e = json.loads(line)
            opening = case == "opening-clock"
            if e["class"] != (
                "msx_z80_instruction_fence" if opening else "msx_z80_instruction"
            ):
                continue
            if opening and e["payload"]["closing"]:
                continue
            key = FIELDS[case]
            if key == "tick":
                e["clock"]["tick"] += -1 if opening else 1
            elif key == "iff1":
                e["payload"][key] = not e["payload"][key]
            else:
                e["payload"][key] ^= 1
            events[i] = encoded(e) + b"\n"
            break
        else:
            raise AssertionError(f"missing source event for {case}")
        data = b"".join(events)
        m["counters"]["bytes"] += len(data) - desc["bytes"]
        rewrite(target, desc, data)
        return "external save"
    if case == "runtime-firmware":
        runtime = m["runtime"]
        runtime["firmware_manifest_sha256"] = change_digest(
            runtime["firmware_manifest_sha256"]
        )
        return "saved cartridge or firmware differs"
    if case == "scope-origin":
        m["scope"]["origin"] = "next_frame_boundary"
        return "save"
    if case == "declared-vdp":
        anchor["alignment"]["vdp_frame"] += 1
        return "vdp_frame"
    desc = member(m, "initial_state")
    native = gzip.decompress((target / desc["path"]).read_bytes())
    # Keep the native document declaration. Edit by full XML path to avoid same-name devices.
    prefix, body = native.split(b"<serial ", 1)
    node = ET.fromstring(b"<serial " + body)
    expected = change_state(node, case)
    data = gzip.compress(prefix + ET.tostring(node, encoding="utf-8"), mtime=0)
    rewrite(target, desc, data)
    # Rebind both digest declarations: only the native save fact should now be inconsistent.
    anchor.update(bytes=desc["bytes"], sha256=desc["sha256"])
    return expected


def check(cli, bundle, digest):
    return subprocess.run(
        [cli, "verify-instruction-trace", bundle, "--manifest-sha256", digest],
        capture_output=True,
        text=True,
    )


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--cli", type=Path, required=True)
    p.add_argument("--bundle", type=Path, required=True)
    p.add_argument(
        "--manifest-sha256",
        required=True,
        help="Digest from the original record_window result",
    )
    p.add_argument("--output", type=Path, required=True)
    a = p.parse_args()
    source = a.bundle.resolve(strict=True)
    manifest = source / "manifest.json"
    assert file_digest(manifest) == a.manifest_sha256
    clean = check(a.cli, source, a.manifest_sha256)
    assert clean.returncode == 0, clean.stderr
    baseline = json.loads(manifest.read_bytes())
    assert baseline["scope"]["origin"] == "external_save_alignment"
    assert baseline["request"]["save_start"]["alignment"]["cpu"] == "z80"
    a.output.mkdir(parents=True, exist_ok=False)
    report = {
        "manifest_sha256": a.manifest_sha256,
        "baseline": json.loads(clean.stdout),
        "cases": {},
    }
    cases = [
        *FIELDS,
        *NATIVE,
        "scope-origin",
        "declared-vdp",
        *FIRMWARE,
        "runtime-firmware",
    ]
    if baseline["runtime"]["system"] == "msx2p":
        cases.extend(IC18)
    for case in cases:
        with tempfile.TemporaryDirectory(dir=a.output) as work:
            target = Path(work) / source.name
            shutil.copytree(source, target)
            mf = target / "manifest.json"
            m = json.loads(mf.read_bytes())
            expected = alter(target, m, case)
            mf.write_bytes(encoded(m))
            digest = file_digest(mf)
            assert digest != a.manifest_sha256
            for item in m["members"]:
                file = target / item["path"]
                assert (
                    file_digest(file) == item["sha256"]
                    and file.stat().st_size == item["bytes"]
                )
            result = check(a.cli, target, digest)
            assert result.returncode != 0 and expected in result.stderr.lower(), (
                case,
                result.stderr,
            )
            report["cases"][case] = {
                "manifest_sha256": digest,
                "rejection": result.stderr.strip(),
            }
    (a.output / "result.json").write_text(json.dumps(report, indent=2) + "\n")
    print(f"Verified {len(report['cases'])} resealed negative controls")


if __name__ == "__main__":
    main()
