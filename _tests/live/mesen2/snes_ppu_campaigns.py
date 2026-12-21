"""Offline controls using the field fixture's existing pinned captures."""

import hashlib
import json
import shutil
import tempfile
from pathlib import Path

from recording_archive import digest


def single_index(folder, destination):
    """Make a one-window control without using the CLI's campaign reader."""
    record = json.loads((folder / "record.json").read_bytes())
    bundle = folder.resolve() / record["capture_id"]
    pin = digest(bundle / "manifest.json")
    assert pin == record["manifest_sha256"]
    scope = json.loads((bundle / "manifest.json").read_bytes())["scope"]
    index = destination / (folder.name + ".jsonl")
    header = {k: scope[k] for k in ("origin", "f_start", "f_end")}
    ref = {"bundle_path": str(bundle), "manifest_sha256": pin}
    index.write_text(json.dumps(header) + "\n" + json.dumps(ref) + "\n")
    chain = hashlib.sha256(b"emucap-snes-ppu-lineage-campaign-v1\0" + bytes(32) + bytes.fromhex(pin))
    return index, chain.hexdigest()


def compare_controls(cli, root, query, cart_dir=None):
    """Compare the partitioned fixture to independent launches of several ROMs."""
    from snes_ppu_fields import expected_pixels

    cart_dir = cart_dir or root
    first = root / "seam/campaign.jsonl"
    report = json.loads((first.parent / "examples.json").read_bytes())
    pin = report["manifest_chain_sha256"]
    movie = report["input_movie_sha256"]
    rom = cart_dir / "sprite.sfc"
    out = {}
    with tempfile.TemporaryDirectory(dir=root) as tmp:
        for case in ("sprite", "same", "flip", "obj", "off"):
            second, chain = single_index(root / case, Path(tmp))
            cmd = [
                cli,
                "compare-snes-ppu-campaigns",
                first,
                second,
                "--rom",
                rom,
                "--first-chain-sha256",
                pin,
                "--second-chain-sha256",
                chain,
            ]
            if case != "sprite":
                cmd += ["--second-rom", cart_dir / (case + ".sfc")]
            if case == "off":
                # A valid extra frame must never disappear in a truncated zip.
                query(cmd, fail="first campaign ended before the second")
                continue
            x = query([*cmd, "--movie-sha256", movie])
            assert x["independent_launches"] and x["same_runtime_components"] and x["same_profile"]
            assert x["same_media"] == x["matches_on_shared_observations"] == (case == "sprite")
            assert x["first"]["manifest_chain_sha256"] == pin
            assert x["second"]["manifest_chain_sha256"] == chain
            data = x["comparison"]
            assert data["frames"]["compared"] == data["fields"]["compared"] == 4
            for key in ("pixel_records", "display_writers"):
                records = data[key]
                assert records["compared"] == records["packed"]["compared"] == 4
            halts = data["shared_halts"]
            assert halts["compared"] == 1 and halts["first_frame"] == halts["last_frame"] == 4
            assert halts["terminal_state"]["compared"] == 1 and halts["memory_ranges"]["compared"] == 5
            output = data["submitted_output"]
            diff = output["first_difference"]
            if case == "sprite":
                assert data["frames"]["different"] == halts["different"] == 0 and diff is None
                bad = [*cmd[:-1], "0" * 64]
                query(bad, fail="manifest chain differs")
                # The first three frames agree. A bad last member on either side
                # must fail the entire comparison without printing a partial diff.
                damaged = Path(tmp) / "late.jsonl"
                rows = [json.loads(row) for row in first.read_bytes().splitlines()]
                for row in rows[1:]:
                    row["bundle_path"] = str(first.resolve().parent / row["bundle_path"])
                rows[-1]["manifest_sha256"] = "0" * 64
                damaged.write_text("".join(json.dumps(row) + "\n" for row in rows))
                for i in (2, 3):
                    broken = cmd.copy()
                    broken[i] = damaged
                    query(broken, fail="manifest digest mismatch")
                query([*cmd, "--movie-sha256", "0" * 64], fail="input movie differs")
                query(
                    [
                        cli,
                        "lookup-snes-ppu-lineage-campaign",
                        first,
                        "--rom",
                        rom,
                        "--chain-sha256",
                        "0" * 64,
                    ],
                    fail="manifest chain differs",
                )
            elif case == "same":
                # Only the current field changes brightness on frame 4.
                assert data["native_rows"]["first_difference"]["frame"] == 3
                assert (
                    halts["terminal_state"]["first_difference"]["first_changed_key"] == "ppu.screenBrightness"
                )
                assert output["different"] == 1 and diff["frame"] == 4
                assert diff["first_pixel"] == {"x": 160, "y": 313, "first_bgr555": 14, "second_bgr555": 31}
                for side, name in (("first", "sprite"), ("second", case)):
                    expected = expected_pixels(name, 4, True)
                    assert diff[side]["output_sha256"] == hashlib.sha256(expected).hexdigest()
            elif case == "flip":
                # A flipped sprite with equal rows changes provenance, not color.
                pixels = data["pixel_records"]["first_difference"]
                assert diff is None and pixels["frame"] == 3
                assert pixels["first"]["decoded_sha256"] != pixels["second"]["decoded_sha256"]
                memory = halts["memory_ranges"]["first_difference"]
                assert memory["range"]["memory_type"] == "snesSpriteRam" and memory["frame"] == 4
                assert memory["first_byte"] == {"address": 3, "first": 56, "second": 184}
            else:
                assert diff["first"]["output_width"] != diff["second"]["output_width"]
                assert "first_pixel" not in diff
            out[case] = {"changed_frames": data["frames"]["different"], "output": output}
    return out


def exact_files(index, restored, receipt):
    """Check the complete file set and member digests without the Rust archive reader."""
    rows = index.read_bytes().splitlines()
    portable = restored / "campaign.jsonl"
    new = portable.read_bytes().splitlines()
    assert json.loads(new[0]) == json.loads(rows[0])
    assert digest(portable) == receipt["index_sha256"]
    expected = {portable}
    assert len(rows) == len(new) == receipt["windows"] + 1
    for i, (a, b) in enumerate(zip(rows[1:], new[1:], strict=True)):
        original, archived = json.loads(a), json.loads(b)
        path = index.parent / original["bundle_path"]
        pin = original["manifest_sha256"]
        assert archived == {"bundle_path": f"window-{i:05}", "manifest_sha256": pin}
        target = restored / archived["bundle_path"]
        manifest = target / "manifest.json"
        assert digest(path / "manifest.json") == pin == digest(manifest)
        expected.add(manifest)
        for m in json.loads(manifest.read_bytes())["members"]:
            member = target / m["path"]
            assert digest(path / m["path"]) == m["sha256"] == digest(member)
            expected.add(member)
    assert {p for p in restored.rglob("*") if p.is_file()} == expected
    assert len(expected) == receipt["files"]
    assert sum(p.stat().st_size for p in expected) == receipt["expanded_bytes"]


def rehashed_seam(cli, index, rom, query, dest):
    """Break a native halt across two individually sealed windows."""
    header, first, second = map(json.loads, index.read_bytes().splitlines())
    source = index.parent / second["bundle_path"]
    copied = dest / source.name
    shutil.copytree(source, copied)
    manifest = json.loads((copied / "manifest.json").read_bytes())
    (member,) = (m for m in manifest["members"] if m["role"] == "events")
    events = copied / member["path"]
    lines = events.read_bytes().splitlines(keepends=True)
    opening = json.loads(lines[1])
    assert opening["class"].endswith("_fence") and not opening["payload"]["closing"]
    opening["payload"]["master"] += 1
    lines[1] = json.dumps(opening, separators=(",", ":")).encode() + b"\n"
    size = events.write_bytes(b"".join(lines))
    member.update(bytes=size, sha256=digest(events))
    manifest["counters"]["bytes"] = size
    (copied / "manifest.json").write_text(json.dumps(manifest))
    first["bundle_path"] = str(index.resolve().parent / first["bundle_path"])
    second.update(bundle_path=copied.name, manifest_sha256=digest(copied / "manifest.json"))
    chain = bytes(32)
    for ref in (first, second):
        chain = hashlib.sha256(
            b"emucap-snes-ppu-lineage-campaign-v1\0" + chain + bytes.fromhex(ref["manifest_sha256"])
        ).digest()
    invalid = dest / "broken.jsonl"
    invalid.write_text("".join(json.dumps(r) + "\n" for r in (header, first, second)))
    fail = "lineage window seam differs"
    target = dest / "broken.tar.zst"
    query(
        [
            cli,
            "pack-snes-ppu-campaign",
            invalid,
            "--rom",
            rom,
            "--chain-sha256",
            chain.hex(),
            "--output",
            target,
        ],
        fail=fail,
    )
    assert not target.exists()
    query(
        [
            cli,
            "compare-snes-ppu-campaigns",
            index,
            invalid,
            "--rom",
            rom,
            "--second-chain-sha256",
            chain.hex(),
        ],
        fail=fail,
    )


def packed_comparison(cli, root, query, cart_dir, dest, archive, first):
    """Compare a carried field with an independent launch at different brightness."""
    peer, chain = single_index(root / "same", dest)
    second = dest / "same.tar.zst"
    rom = cart_dir / "same.sfc"
    packed = query(
        [cli, "pack-snes-ppu-campaign", peer, "--chain-sha256", chain, "--rom", rom, "--output", second]
    )
    compare = [cli, "compare-snes-ppu-campaigns", archive]
    options = [
        "--rom",
        cart_dir / "sprite.sfc",
        "--second-rom",
        rom,
        "--first-chain-sha256",
        first["manifest_chain_sha256"],
        "--second-chain-sha256",
        chain,
        "--movie-sha256",
        first["input_movie_sha256"],
        "--first-archive-sha256",
        first["archive_sha256"],
    ]
    mixed = query([*compare, peer, *options])
    full = [*compare, second, *options, "--second-archive-sha256", packed["archive_sha256"]]
    assert query(full) == mixed
    changes = mixed["comparison"]
    assert changes["submitted_output"]["first_difference"]["first_pixel"] == {
        "x": 160,
        "y": 313,
        "first_bgr555": 14,
        "second_bgr555": 31,
    }
    terminal = changes["shared_halts"]["terminal_state"]["first_difference"]
    assert terminal["first_changed_key"] == "ppu.screenBrightness"
    for flag in ("--first-archive-sha256", "--second-archive-sha256"):
        broken = full.copy()
        broken[broken.index(flag) + 1] = "0" * 64
        query(broken, fail="archive digest mismatch")


def archive_controls(cli, root, query, cart_dir=None):
    """Refuse incomplete, redirected or conflicting publications. Leave no extra recordings."""
    cart_dir = cart_dir or root
    index = root / "seam/campaign.jsonl"
    pin = json.loads((index.parent / "examples.json").read_bytes())["manifest_chain_sha256"]
    with tempfile.TemporaryDirectory(dir=root) as tmp:
        dest = Path(tmp)
        archive = dest / "test.tar.zst"
        unpacked = dest / "campaign"
        options = ["--chain-sha256", pin, "--rom", cart_dir / "sprite.sfc"]
        pack = [cli, "pack-snes-ppu-campaign", index, *options, "--output", archive]
        packed = query(pack)
        sha = digest(archive)
        assert packed["archive_sha256"] == sha and packed["manifest_chain_sha256"] == pin
        assert packed["archive_bytes"] == archive.stat().st_size < packed["expanded_bytes"]
        restore = [cli, "restore-snes-ppu-campaign", archive, *options, "--output", unpacked]
        query(pack, fail="output already exists")
        assert digest(archive) == sha
        query([*restore, "--archive-sha256", "0" * 64], fail="archive digest mismatch")
        wrong = restore.copy()
        wrong[4] = "0" * 64
        query(wrong, fail="manifest chain differs")
        wrong = restore.copy()
        wrong[6] = cart_dir / "same.sfc"
        query(wrong, fail="recorded cartridge identity differs")
        bad = dest / "bad.tar.zst"
        bad.write_bytes(archive.read_bytes() + b"x")
        query([*restore[:2], bad, *restore[3:]], fail="trailing data")
        lookup = [cli, "lookup-snes-ppu-lineage-campaign"]
        query([*lookup, bad, *options, "--frame", "1"], fail="trailing data")
        query([*lookup, archive, "--rom", cart_dir / "sprite.sfc"], fail="trusted manifest chain")
        query([*lookup, archive, *options, "--archive-sha256", "0" * 64], fail="archive digest mismatch")
        # The first offset is retained from frame 3 across the window seam.
        # A filtered reverse query needs a second pass to recover its origin.
        args = ["--pixel-prg-offset", "0x2300", "--pixel-prg-offset", "0x2302", "--frame", "4"]
        before = query([*lookup, index, *options, *args])
        direct = query([*lookup, archive, *options, *args, "--archive-sha256", sha])
        assert direct == before
        retained = direct["result"]["pixels"]["prg_lookups"][0]["first_example"]
        assert retained["field_source"]["frame"] == 3
        assert set(dest.iterdir()) == {archive, bad}
        packed_comparison(cli, root, query, cart_dir, dest, archive, packed)
        recovered = query([*restore, "--archive-sha256", sha])
        assert packed.pop("path") == str(archive.resolve())
        assert recovered.pop("path") == str(unpacked.resolve())
        assert recovered == packed
        query(restore, fail="output already exists")
        exact_files(index, unpacked, packed)
        portable = unpacked / "campaign.jsonl"
        after = query([*lookup, portable, *options, *args])
        assert before == after and after["result"]["pixels"]["prg_lookups"][0]["output_pixels"] == 16
        repack = dest / "repack.tar.zst"
        query([*pack[:2], portable, *options, "--output", repack])
        assert digest(repack) == sha
        rehashed_seam(cli, index, cart_dir / "sprite.sfc", query, dest)
    return packed
