#!/usr/bin/env python3
"""Compare contiguous Xbox instruction dispatches to default.xbe in the captured raw XISO."""

import argparse
import hashlib
import json
from pathlib import Path
import struct
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from instruction_block import decoded_rows
from observation_speed import ROOT


def checked_read(stream, offset, length, limit):
    if offset < 0 or length < 0 or offset + length > limit:
        raise ValueError("media extent exceeds file")
    stream.seek(offset)
    data = stream.read(length)
    if len(data) != length:
        raise ValueError("short media read")
    return data


def default_xbe(disc):
    """Walk the XDVDFS root directory tree from its actual root entry."""
    limit = disc.seek(0, 2)
    desc = checked_read(disc, 32 * 2048, 2048, limit)
    if desc[:20] != b"MICROSOFT*XBOX*MEDIA" or desc[-20:] != desc[:20]:
        raise ValueError("expected a raw XISO volume descriptor")
    sector, length = struct.unpack_from("<II", desc, 20)
    base = sector * 2048
    if base + length > limit:
        raise ValueError("XDVDFS directory exceeds disc")
    offset = 0
    visited = set()
    while offset not in visited:
        visited.add(offset)
        entry = checked_read(disc, base + offset, 14, base + length)
        left, right, sec, size, flags, name_len = struct.unpack("<HHIIBB", entry)
        name = checked_read(disc, base + offset + 14, name_len, base + length).lower()
        if name == b"default.xbe":
            if flags & 0x10 or size < 0x128 or sec * 2048 + size > limit:
                raise ValueError("invalid default.xbe extent")
            return sec * 2048, size
        child = left if b"default.xbe" < name else right
        if not child:
            break
        offset = child * 4
    raise ValueError("default.xbe not found in XDVDFS root")


def executable_sections(disc, start, size):
    header = checked_read(disc, start, 0x128, start + size)
    if header[:4] != b"XBEH":
        raise ValueError("expected XBE header")
    base, header_size = struct.unpack_from("<II", header, 0x104)
    count, address = struct.unpack_from("<II", header, 0x11C)
    table = address - base
    if table < 0 or not 0 < count <= (min(size, header_size) - table) // 56:
        raise ValueError("invalid XBE section table")
    sections = []
    for i in range(count):
        entry = checked_read(disc, start + table + 56 * i, 20, start + size)
        flags, va, virtual_size, raw, raw_size = struct.unpack("<5I", entry)
        if raw + raw_size > size:
            raise ValueError("XBE section exceeds file")
        if flags & 4:
            sections.append((va, min(virtual_size, raw_size), raw))
    return sections


def find_dispatch(bundle, manifest, disc, start, size, count):
    sections = executable_sections(disc, start, size)
    run = []
    for member in manifest["members"]:
        if member["role"] != "events":
            continue
        digest = hashlib.sha256()
        with (bundle / member["path"]).open("rb") as events:
            for line in events:
                digest.update(line)
                if len(run) == count:
                    continue
                event = json.loads(line)
                if event["class"] != "xbox_x86_instruction_block":
                    continue
                for ordinal, tick, state in decoded_rows(event, 145):
                    pc = struct.unpack_from("<I", state)[0]
                    n = struct.unpack_from("<I", state, 24)[0]
                    opcode = state[28 : 28 + n]
                    offsets = [
                        raw + pc - va
                        for va, length, raw in sections
                        if va <= pc and pc + n <= va + length
                    ]
                    if (
                        len(offsets) != 1
                        or checked_read(disc, start + offsets[0], n, start + size)
                        != opcode
                    ):
                        run.clear()
                        continue
                    run.append(
                        dict(
                            ordinal=ordinal,
                            tick=tick,
                            pc=pc,
                            file_offset=offsets[0],
                            opcode=opcode.hex(),
                        )
                    )
                    if len(run) == count:
                        break
        if digest.hexdigest() != member["sha256"]:
            raise ValueError("event bytes differ from verified manifest")
        if len(run) == count:
            return run
    raise ValueError(
        f"no {count} consecutive dispatches matched default.xbe executable bytes"
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--content", type=Path, required=True)
    parser.add_argument("--bundle", type=Path, required=True)
    parser.add_argument("--manifest-sha256", required=True)
    parser.add_argument("--count", type=int, default=16)
    parser.add_argument("--cli", type=Path, default=ROOT / "target/release/emucap")
    args = parser.parse_args()
    if not 1 <= args.count <= 4096:
        parser.error("--count must be 1 through 4096")
    check = subprocess.check_output(
        [
            args.cli,
            "verify-instruction-trace",
            args.bundle,
            "--manifest-sha256",
            args.manifest_sha256,
        ]
    )
    verdict = json.loads(check)
    raw = (args.bundle / "manifest.json").read_bytes()
    if hashlib.sha256(raw).hexdigest() != args.manifest_sha256:
        raise ValueError("manifest identity changed after verification")
    manifest = json.loads(raw)
    if (
        manifest["runtime"]["system"] != "xbox"
        or verdict["producer_coverage"]["status"] != "native_ordinals"
    ):
        raise ValueError("expected verified Xbox native ordinal coverage")
    with args.content.open("rb") as disc:
        digest = hashlib.file_digest(disc, "sha256").hexdigest()
        if digest != manifest["runtime"]["content"]["sha256"]:
            raise ValueError("disc SHA-256 differs from recorded content")
        start, size = default_xbe(disc)
        disc.seek(start)
        xbe = hashlib.sha256()
        remaining = size
        while remaining:
            data = disc.read(min(remaining, 1 << 20))
            if not data:
                raise ValueError("truncated XBE")
            xbe.update(data)
            remaining -= len(data)
        run = find_dispatch(args.bundle, manifest, disc, start, size, args.count)
    print(
        json.dumps(
            dict(
                manifest_sha256=args.manifest_sha256,
                disc_sha256=digest,
                executable="default.xbe",
                xbe_sha256=xbe.hexdigest(),
                rows=run,
            ),
            indent=2,
        )
    )


if __name__ == "__main__":
    main()
