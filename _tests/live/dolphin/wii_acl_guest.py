"""Observe the guest's libogc Bluetooth bulk-IN buffer and settled WPAD state."""

import shutil
import struct

from saved_dispatch import capture, launch, packet

EVENT = "dolphin_wii_acl_publication"
FENCE = "dolphin_wii_acl_fence"
FORMAT = "wii_acl_remote1_replay_v1"


def symbols(path):
    names = {}
    for line in path.read_text().splitlines():
        words = line.split()
        if len(words) == 3 and words[2] in (
            "fixture_record",
            "acl_observation",
            "acl_interrupt_hold",
        ):
            names[words[2]] = int(words[0], 16)
    assert {"fixture_record", "acl_observation"} <= names.keys()
    return names


def memory(w, addr, n):
    return bytes.fromhex(
        w.call("read_memory", dict(memory_type="main", address=addr, length=n))["hex"]
    )


def sample(w, sym):
    buf = memory(w, sym["acl_observation"], 16 + 64 * 40)
    count, hold, deferred, errors = struct.unpack_from(">4I", buf)
    assert not errors
    records = []
    for i in range(64):
        addr, n = struct.unpack_from(">2I", buf, 16 + i * 40)
        assert n <= 32
        records.append((addr, buf[24 + i * 40 : 24 + i * 40 + n].hex()))
    wpad = struct.unpack(">14I", memory(w, sym["fixture_record"], 56))
    assert wpad[:2] == (0x57504144, 1) and wpad[8] == 0 and wpad[13] > 0, wpad
    return dict(count=count, hold=hold, deferred=deferred, records=records, wpad=wpad)


def source(a, work):
    folder = work / "source"
    pending = work / "pending.bin"
    sym = symbols(a.symbols) if a.symbols else None
    with launch(a, folder, controlled=bool(sym)) as (w, session):
        cap = w.call("status")["recording_capability"]
        assert {EVENT, FENCE} <= {c["id"] for c in cap["event_classes"]} and cap.get(
            "poll_replay"
        ) == FORMAT, cap
        w.speed({"mode": "unlimited"})
        step = w.call("step", dict(unit="frames", count=a.warmup))
        assert step["status"] == "completed", step
        if sym:
            s = sample(w, sym)
            assert s["count"] > 0, s
        if a.immediate:
            assert sym and "acl_interrupt_hold" in sym
            w.call(
                "write_memory",
                dict(
                    memory_type="main",
                    address=sym["acl_interrupt_hold"],
                    hex="0000000c",
                ),
            )
        if a.queued:
            assert sym
            # Defer the next real IOS bulk-IN for an exact number of guest VSync callbacks.
            w.call(
                "write_memory",
                dict(
                    memory_type="main",
                    address=sym["acl_observation"] + 4,
                    hex=f"{a.hold_fields:08x}",
                ),
            )
        for i in range(6):
            ref = capture(w, folder, 1)
            assert ref["integrity"] == "complete", ref

            shutil.rmtree(ref["bundle_path"])
            w.call("save_state", dict(path=str(pending), mark_external_origin=True))
            marker, _ = packet(pending, b"DLPPCP02")
            q = marker["wii_acl_queue"]
            tags = bytes.fromhex(q["tags_le"])
            own = sum(tags[n] == 1 for n in range(0, len(tags), 28))
            s = sample(w, sym) if sym else None
            print(
                f"source frame {marker['saved_frame']} queue {q['count']} own {own} guest "
                + str((s["count"], s["hold"], s["deferred"]) if s else None),
                flush=True,
            )
            # Once libogc reposts a read, the host may still hold a nonempty ACL
            # backlog. The serialized tagged queue is the origin authority.
            interrupt = (
                struct.unpack(">6I", memory(w, sym["acl_interrupt_hold"], 24))
                if a.immediate
                else None
            )
            if interrupt:
                print("HCI hold state", interrupt, flush=True)
            if ((a.queued and own > 0) or (not a.queued and q["count"] == 0)) and (
                not a.immediate or (interrupt[1] >= 3 and interrupt[2] == 1)
            ):
                return {
                    "launch_id": session["launch_id"],
                    "queue": q,
                    "interrupt_hold": interrupt,
                    "frame": marker["saved_frame"],
                    "guest": s,
                }
            pending.unlink()
        raise AssertionError("No settled VI with requested inherited queue")
