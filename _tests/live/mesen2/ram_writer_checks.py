"""Offline assertions on the generated NES and GBA RAM writer captures."""

import hashlib
import importlib
import json
from pathlib import Path
import subprocess
import tempfile

from saved_recording_checks import sha
from recording_copy import copy_recording
from support import campaign_member_path


def events(bundle):
    m = json.loads((bundle / "manifest.json").read_bytes())
    [member] = [r for r in m["members"] if r["role"] == "events"]
    return m, member, bundle / member["path"]


def frames(ref):
    # Compare every dispatch, service and store, including ones outside the query.
    _, _, file = events(Path(ref["bundle_path"]))
    h = hashlib.sha256()
    with file.open("rb") as stream:
        for line in stream:
            e = json.loads(line)
            p = e["payload"]
            if e["class"].endswith("_bus_block"):
                h.update(bytes.fromhex(p["data"]))
            if e["class"].endswith("_writer_fence") and p["closing"]:
                assert h.hexdigest() == p["rows_sha256"]
                yield p
                h = hashlib.sha256()


def tamper(source, gba, fault, lookup, reason):
    with tempfile.TemporaryDirectory() as work:
        path = Path(source["bundle_path"])
        copy = Path(work) / path.name
        copy_recording(path, copy)
        m, member, file = events(copy)
        rows = [json.loads(line) for line in file.read_bytes().splitlines()]
        h = hashlib.sha256()
        size, kind, owner = (48, 44, 40) if gba else (32, 28, 26)
        changed = False
        for e in rows:
            p = e["payload"]
            if e["class"].endswith("_bus_block"):
                data = bytearray.fromhex(p["data"])
                for i in range(0, len(data), size):
                    if changed:
                        break
                    k = data[i + kind]
                    if fault == "alias" and k == 1:
                        # Keep the physical byte identical but change the bus address.
                        data[i + (34 if gba else 25)] ^= 4 if gba else 8
                    elif fault == "owner" and k == 1:
                        data[i + owner] ^= 4
                    elif fault == "tag" and k == 4:
                        data[i + 24] ^= 1
                    elif fault == "channel" and k == 3:
                        data[i + 46] = 4
                    elif fault == "sequence":
                        data[i] ^= 1
                    else:
                        continue
                    changed = True
                h.update(data)
                p["data"] = data.hex()
            elif e["class"].endswith("_writer_fence") and p["closing"]:
                if fault != "alias":
                    p["rows_sha256"] = h.hexdigest()
        assert changed
        file.write_bytes(
            b"".join(
                json.dumps(r, separators=(",", ":")).encode() + b"\n" for r in rows
            )
        )
        member["bytes"] = m["counters"]["bytes"] = file.stat().st_size
        member["sha256"] = sha(file)
        manifest = copy / "manifest.json"
        manifest.write_text(json.dumps(m, separators=(",", ":")))
        lookup(dict(bundle_path=str(copy), manifest_sha256=sha(manifest)), fail=reason)


def check_nes(first, tail, joined):
    assert first["writes"] == 3 and tail["writes"] == 0
    assert tail["known"] == 0 < tail["unknown"]
    assert all(row["last_write"] is None for row in tail["matches"])
    assert joined["known"] == first["known"] + tail["unknown"]
    assert joined["unknown"] == 0 and joined["writes"] == 3
    assert len(joined["matches"]) == 512 and joined["omitted"] == joined["known"] - 512
    hits = joined["matches"][:5]
    assert [h["fetch"]["pc"] for h in hits] == [0x200, 0x1200, 0x1A00, 0xA00, 0x1A00]
    assert [h["fetch"]["opcode"] for h in hits] == [0xE8] * 3 + [0xCA] * 2
    writes = [h["last_write"] for h in hits]
    assert [w["dispatch"]["pc"] for w in writes] == [
        0x8009,
        0x8016,
        0x8016,
        0x8105,
        0x8105,
    ]
    assert [w["address"] for w in writes] == [0x200, 0xA00, 0xA00, 0x1200, 0x1200]
    assert writes[1] == writes[2] and writes[3] == writes[4]
    return dict(
        known=joined["known"], tail_unknown=tail["unknown"], writes=joined["writes"]
    )


def check_gba(first, tail, joined, lanes):
    module = importlib.import_module("gba-ewram-writer")
    module.check_initial_calls(joined["executions"][:7])
    assert first["dma_writes"] == 1 and first["cpu_writes"] == 6
    assert tail["dma_writes"] == tail["cpu_writes"] == tail["known_bytes"] == 0
    assert tail["unknown_bytes"] == 4 * tail["execution_count"] > 0
    assert tail["fetched_before_interval"] == 1
    inherited = tail["executions"][0]
    assert inherited["service"] is None and inherited["fetched_before_interval"]
    assert joined["fetched_before_interval"] == joined["unknown_bytes"] == 0
    # The standalone second window cannot name the previously prefetched slot.
    # The same dispatch must resolve to the earlier service and CPU store when joined.
    seam = joined["executions"][first["execution_count"]]
    assert (
        seam["ordinal"] == inherited["ordinal"]
        and seam["sequence"] == inherited["sequence"]
    )
    assert seam["opcode"] == inherited["opcode"] == 0xEAFFFFFE
    service = seam["service"]
    assert service["tick"] <= first["closing"]["master"] <= seam["tick"]
    assert service["tag"] <= first["closing"]["services"]
    assert all(
        b["writer"]["actor"] == "cpu_instruction"
        and b["writer"]["dispatch"]["pc"] >= module.BASE
        and b["writer"]["sequence"] < service["sequence"]
        for b in service["bytes"]
    )
    assert joined["known_bytes"] == first["known_bytes"] + tail["unknown_bytes"]
    assert (
        joined["execution_count"] == first["execution_count"] + tail["execution_count"]
    )
    assert (
        len(joined["executions"]) == 128
        and joined["omitted"] == joined["execution_count"] - 128
    )
    assert lanes["execution_count"] == 1 and lanes["known_bytes"] == 4
    [op] = lanes["executions"]
    assert op["opcode"] == 0xE3A00007
    low, *rest = [b["writer"] for b in op["service"]["bytes"]]
    assert (
        low["address"] == module.MIRROR + 0x20
        and low["width"] == 1
        and low["value"] == 7
    )
    assert all(w == rest[0] for w in rest)
    word = rest[0]
    assert (
        word["address"] == module.WORD + 0x20
        and word["width"] == 4
        and word["value"] == 0xE3A0002A
    )
    assert (
        word["sequence"] < low["sequence"] < op["service"]["sequence"] < op["sequence"]
    )
    return dict(
        executions=joined["execution_count"],
        known_bytes=joined["known_bytes"],
        tail_unknown_bytes=tail["unknown_bytes"],
        inherited=tail["fetched_before_interval"],
        cpu_writes=first["cpu_writes"],
        dma_writes=first["dma_writes"],
    )


def check_pages(cli, cmd, index, base, joined, tail, whole, gba):
    key = "executions" if gba else "matches"

    def page(start):
        return cli(
            cmd + "-campaign",
            index,
            "--address",
            hex(base),
            "--from-ordinal",
            str(start),
        )

    def ordinal(row):
        return row["ordinal"] if gba else row["fetch"]["ordinal"]

    first = page(0)
    cursor = first.pop("page")
    assert first == joined and cursor["skipped"] == 0
    following = page(cursor["next_ordinal"])
    assert following["page"]["skipped"] == len(first[key])
    assert (
        ordinal(following[key][0]) == cursor["next_ordinal"] > ordinal(first[key][-1])
    )
    assert following["campaign"] == joined["campaign"]
    assert following["omitted"] == joined["omitted"]

    # A late page still resolves writers from the beginning of the launch.
    start = tail["opening"]["cpu"]
    late = page(start)
    direct = cli(
        cmd,
        whole["bundle_path"],
        "--manifest-sha256",
        whole["manifest_sha256"],
        "--address",
        hex(base),
        "--from-ordinal",
        str(start),
    )
    assert late[key] == direct[key] and late["page"] == direct["page"]
    hit = late[key][0]
    assert ordinal(hit) == ordinal(tail[key][0])
    writer = hit["service"]["bytes"][0]["writer"] if gba else hit["last_write"]
    assert writer["dispatch"]["ordinal"] < start <= ordinal(hit)
    empty = page(joined["closing"]["cpu"])
    assert empty[key] == [] and empty["page"]["next_ordinal"] is None
    count = joined["execution_count"] if gba else joined["known"] + joined["unknown"]
    assert empty["omitted"] == empty["page"]["skipped"] == count


def verify(binary, out, prefix, refs):
    gba = prefix == "gba_ewram"
    cmd = "lookup-" + prefix.replace("_", "-") + "-writer"
    base, alias = (0x02000100, 0x02040100) if gba else (0x200, 0x1A00)
    left, right, edited, clipped, recovered = refs["split"]
    whole, extra, *following = refs["whole"]
    [restored] = refs["restored"]

    def cli(*args, fail=None):
        p = subprocess.run([binary, *args], capture_output=True, text=True)
        if fail is not None:
            assert p.returncode > 0 and not p.stdout and fail in p.stderr, (
                fail,
                p.stderr,
            )
            return
        assert p.returncode == 0, p.stderr
        return json.loads(p.stdout)

    def lookup(ref, address=base, fail=None):
        return cli(
            cmd,
            ref["bundle_path"],
            "--manifest-sha256",
            ref["manifest_sha256"],
            "--address",
            hex(address),
            fail=fail,
        )

    def campaign(label, entries, address=base, end=2, fail=None):
        index = out / (label + ".jsonl")
        scope = dict(origin="launch_first_instruction", f_start=0, f_end=end)
        with index.open("x") as f:
            f.write(json.dumps(scope) + "\n")
            for ref in entries:
                path = campaign_member_path(Path(ref["bundle_path"]), out)
                f.write(json.dumps(dict(ref, bundle_path=path)) + "\n")
        return cli(cmd + "-campaign", index, "--address", hex(address), fail=fail)

    first, tail, after, single, loaded = map(
        lookup, (left, right, edited, whole, restored)
    )
    if not gba:
        # At this exact park Mesen has serviced one more opcode than its
        # post-cycle CPU counter has accepted. Do not drop or repeat the fetch.
        close = lookup(extra)["closing"]
        assert (close["master"], close["cpu"]) == (1070748, 20878)
        [fourth] = following
        final = lookup(fourth)
        assert final["opening"] == close and final["closing"]["cpu"] == 27884
        four = campaign("four-frames", refs["whole"], end=4)
        assert four["unknown"] == 0
        assert (
            four["known"]
            == single["known"] + lookup(extra)["unknown"] + final["unknown"]
        )
    lookup(clipped, fail="complete qualified WRAM recording")
    resumed = lookup(recovered)
    assert resumed["opening"]["cpu"] > after["closing"]["cpu"]
    if gba:
        assert resumed["known_bytes"] == 0 < resumed["unknown_bytes"]
    else:
        assert resumed["known"] == 0 < resumed["unknown"]
    assert first["closing"] == tail["opening"]
    assert (
        after["opening"]["host_write_generation"]
        > tail["closing"]["host_write_generation"]
    )
    assert loaded["opening"]["epoch"] > first["opening"]["epoch"]
    if gba:
        assert loaded["known_bytes"] == 0 < loaded["unknown_bytes"]
    else:
        assert loaded["known"] == 0 < loaded["unknown"]
    joined = campaign("split", [left, right])
    assert joined["campaign"]["windows"] == 2
    assert dict(campaign("mirror", [left, right], alias), bus_address=base) == joined
    assert {k: v for k, v in single.items() if k != "manifest_sha256"} == {
        k: v for k, v in joined.items() if k != "campaign"
    }
    seals = list(frames(left)) + list(frames(right))
    assert seals == list(frames(whole)) and len(seals) == 2
    counts = (
        check_gba(first, tail, joined, lookup(left, base + 0x20))
        if gba
        else check_nes(first, tail, joined)
    )

    packed = []
    for i, (ref, expected) in enumerate([(left, first), (right, tail)]):
        output = out / f"window-{i}.tar.zst"
        cli(
            "pack-recording",
            ref["bundle_path"],
            "--output",
            output,
            "--manifest-sha256",
            ref["manifest_sha256"],
        )
        item = dict(ref, bundle_path=str(output))
        assert lookup(item) == expected
        packed.append(item)
    assert campaign("packed", packed) == campaign("mixed", [left, packed[1]]) == joined
    check_pages(cli, cmd, out / "packed.jsonl", base, joined, tail, whole, gba)
    for ref in [left, packed[0]]:
        lookup(dict(ref, manifest_sha256="0" * 64), fail="manifest digest mismatch")
    payload = Path(packed[0]["bundle_path"]).read_bytes()
    for suffix, data, reason in [
        ("tail", payload + b"x", "trailing data"),
        ("cut", payload[:-4], ""),
    ]:
        path = out / (suffix + ".tar.zst")
        path.write_bytes(data)
        lookup(dict(left, bundle_path=str(path)), fail=reason)

    lookup(left, 0x02000102 if gba else 0x2000, fail="expected an")
    campaign("omitted", [left], fail="incomplete WRAM campaign")
    campaign("duplicate", [left, left], fail="frame seam")
    campaign("reversed", [right, left], fail="origin or frame seam")
    campaign("edited", [left, right, edited], end=3, fail="native frame seam")
    campaign(
        "other-launch",
        [left, right, extra],
        end=3,
        fail="launch, build or content changed",
    )
    checks = {
        "alias": "native row digest differs",
        "owner": "writer differs from the preceding",
        "sequence": "row order",
    }
    if gba:
        checks.update(channel="invalid GBA DMA", tag="service tag or address differs")
    for fault, reason in checks.items():
        tamper(left, gba, fault, lookup, reason)
    return dict(
        prefix=prefix,
        counts=counts,
        campaign=joined["campaign"],
        frames=seals,
        restore_epoch=loaded["opening"]["epoch"],
        after_loss_cpu=resumed["opening"]["cpu"],
        mutations=list(checks),
    )
