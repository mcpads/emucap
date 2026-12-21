#!/usr/bin/env python3
"""Check frozen PFIFO registers against their bytes in a retained 0027 Xbox QCOW2 snapshot."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import tempfile
import tomllib

from gpio_restore import Machine


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def snapshot_stream(image, tag):
    """Read the selected internal snapshot from a plain v3 QCOW2 with standard L2 entries."""

    def read(offset, length):
        image.seek(offset)
        result = image.read(length)
        assert len(result) == length
        return result

    def number(data, offset, width):
        return int.from_bytes(data[offset : offset + width], "big")

    header = read(0, 104)
    assert header[:8] == b"QFI\xfb\0\0\0\3"
    assert number(header, 72, 8) == 0  # no incompatible features, including extended L2
    cluster = 1 << number(header, 20, 4)
    entries = cluster // 8
    pos = number(header, 64, 8)
    for _ in range(number(header, 60, 4)):
        h = read(pos, 40)
        idlen, namelen = struct.unpack_from(">HH", h, 12)
        extra_len = number(h, 36, 4)
        assert extra_len >= 16
        size, disk_size = struct.unpack(">QQ", read(pos + 40, 16))
        name_pos = pos + 40 + extra_len + idlen
        if read(name_pos, namelen).decode() == tag:
            l1 = number(h, 0, 8)
            break
        pos = (name_pos + namelen + 7) & ~7
    else:
        raise ValueError("snapshot tag missing")
    assert disk_size == number(header, 24, 8) and 0 < size <= 256 * 1024**2
    first = (disk_size + cluster * entries - 1) // (cluster * entries)
    clusters = (size + cluster - 1) // cluster
    assert first + (clusters - 1) // entries < number(h, 8, 4)
    mask = 0x00FFFFFFFFFFFE00
    data = bytearray()
    for i in range(clusters):
        l2 = number(read(l1 + 8 * (first + i // entries), 8), 0, 8) & mask
        assert l2
        entry = number(read(l2 + 8 * (i % entries), 8), 0, 8)
        assert not entry & (1 << 62)  # compressed clusters need a separate decoder
        data += (
            read(entry & mask, cluster)
            if entry & mask and not entry & 1
            else bytes(cluster)
        )
    data = data[:size]
    assert data[:4] == b"xemu" and 0 < data.find(b"QEVM") < 4096
    return data


def main(args):
    state = json.loads(args.state.read_text())
    storage, media = state["storage"], state["media"]
    hdd = Path(storage["hdd_path"])
    assert sha256(args.native) == state["host_build"]["binary_sha256"]
    assert sha256(Path(media["path"])) == media["sha256"]
    eeprom = bytes.fromhex(storage["eeprom_hex"])
    assert hashlib.sha256(eeprom).hexdigest() == storage["eeprom_sha256"]
    source = hdd.parent
    tag = storage["snapshot_tag"]
    with hdd.open("rb") as f:
        saved = snapshot_stream(f, tag)
    args.output.mkdir(parents=True, exist_ok=False)
    os.environ["EMUCAP_XEMU_GUEST_DISPATCH"] = "1"
    with tempfile.TemporaryDirectory(dir=args.output) as tmp:
        machine = Path(tmp) / "machine"
        shutil.copytree(source, machine)
        (machine / Path(storage["eeprom_path"]).name).write_bytes(eeprom)
        for item, key in [("mcpx.bin", "mcpx_sha256"), ("flash.bin", "flash_sha256")]:
            assert sha256(machine / item) == state["machine_inputs"][key]
        config = Path(tmp) / "xemu.toml"
        config.write_text(
            (source.parent / "xemu.toml").read_text().replace(str(source), str(machine))
        )
        files = tomllib.loads(config.read_text())["sys"]["files"]
        expected = {
            "bootrom_path": machine / "mcpx.bin",
            "flashrom_path": machine / "flash.bin",
            "eeprom_path": machine / Path(storage["eeprom_path"]).name,
            "hdd_path": machine / hdd.name,
        }
        assert all(
            Path(files[key]).resolve() == value.resolve()
            for key, value in expected.items()
        )
        with Machine(
            args.native, config, Path(media["path"]), args.output / "xemu.log"
        ) as vm:
            vm.snapshot("loadvm", tag)
            # CPU virtual BAR0 for the selected game kernel, frozen before any resume.
            status_args = dict(operation="status", argument=0, limit=0)
            initial = vm.cmd("xemu-emucap-dispatch", **status_args)["text"]
            samples = [bytes.fromhex(vm.rsp("mfd003200,b0")) for _ in range(3)]
            assert len(samples[0]) == 176 and len(set(samples)) == 1
            cpu_pc = vm.regs()[1]
            trace = vm.cmd("xemu-emucap-dispatch", **status_args)["text"]
            assert trace == initial and trace.split()[0] == "1"
    words = struct.unpack("<44I", samples[0])
    # QEMU appends a VMDESCRIPTION section with field sizes from this serialization.
    description = saved.rfind(b'{"configuration":')
    assert description > 5 and saved[description - 5] == 6
    assert (
        struct.unpack_from(">I", saved, description - 4)[0] == len(saved) - description
    )
    devices = json.loads(saved[description:])["devices"]
    (device,) = [d for d in devices if d.get("vmsd_name") == "nv2a"]
    assert device["version"] == 6 and device["instance_id"] == 0
    name = device["name"].encode()
    prefix = (
        bytes([len(name)])
        + name
        + struct.pack(">II", device["instance_id"], device["version"])
    )
    assert saved[:description].count(prefix) == 1
    header = saved.index(prefix)
    assert saved[header - 5] == 4  # FULL section, followed by its 32-bit ID
    payload = device["fields"][0]
    assert payload["vmsd_name"] == "nv2a/payload"
    start = header + len(prefix)
    assert (
        saved[start + payload["size"] : start + payload["size"] + 5]
        == b"\x7e" + saved[header - 4 : header]
    )
    for field in payload["fields"]:
        if field["name"] == "pfifo.regs":
            break
        start += field["size"] * field.get("array_len", 1)
    else:
        raise ValueError("VMState does not describe PFIFO registers")
    assert (field["type"], field["size"], field["array_len"]) == ("uint32", 4, 0x2000)
    # xemu indexes the uint32_t array by the byte address of each MMIO word.
    hit = start + 4 * 0x1200
    serialized = [
        struct.unpack_from(">I", saved, hit + 16 * i)[0] for i in range(len(words))
    ]
    assert serialized == list(words)
    result = dict(
        snapshot_tag=tag,
        vm_bytes=len(saved),
        vm_sha256=hashlib.sha256(saved).hexdigest(),
        nv2a_device_header_at=header,
        cache1_words_at=hit,
        pfifo_array_at=start,
        register_words=words,
        frozen_reads=len(samples),
        cpu_pc=cpu_pc,
        dispatch_status=trace,
        dma_put=words[16],
        dma_get=words[17],
    )
    (args.output / "result.json").write_text(json.dumps(result, indent=2) + "\n")


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    for field in ["native", "state", "output"]:
        p.add_argument("--" + field, type=Path, required=True)
    main(p.parse_args())
