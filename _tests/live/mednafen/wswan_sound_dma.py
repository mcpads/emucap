"""Read a bounded interval between two frozen native WonderSwan sound DMA snapshots."""

import argparse
import hashlib
import json
import struct
from pathlib import Path

ROW = struct.Struct("<QQQ6I7Bhh")
FIELDS = (
    "index tick next_cpu source remaining next_source next_remaining reload_source "
    "reload_length control next_control timer value port stored serviced left right"
).split()


def require(ok, message):
    if not ok:
        raise ValueError(message)


def snapshot(state):
    h = state["wswan_sound_dma"]
    p = state["processor_observation"]
    c = p["clock"]
    count = h["count"]
    require(
        h["format"] == "wswan_sound_dma_v1"
        and h["valid"] is True
        and c["valid"] is True
        and c["domain"] == "wswan.cpu_cycle"
        and h["epoch"] == p["clock_epoch"],
        "invalid native sound DMA cursor",
    )
    require(
        type(count) is int
        and 0 <= count < 2**64
        and h["capacity"] == 512
        and h["first"] == max(0, count - 512),
        "invalid ring count",
    )
    text = h["rows_le"]
    require(
        len(text) == 2 * ROW.size * (count - h["first"]), "truncated sound DMA ring"
    )
    digest = bytes.fromhex(h["sha256_chain"])
    require(
        len(digest) == 32 and (count or digest == bytes(32)), "invalid DMA chain head"
    )
    return h, p, c, digest


def verify(opening, closing):
    a, ap, ac, chain = snapshot(opening)
    b, bp, bc, expected = snapshot(closing)
    require(
        ap["runtime_generation"] == bp["runtime_generation"]
        and a["epoch"] == b["epoch"],
        "mixed sound DMA runtime or epoch",
    )
    require(
        b["first"] <= a["count"] <= b["count"], "missing native sound DMA transfers"
    )
    require(
        ac["value"] <= bc["value"]
        and ac["next_dispatch_ordinal"] <= bc["next_dispatch_ordinal"],
        "reversed CPU interval",
    )
    data = bytes.fromhex(b["rows_le"])
    require(len(data) == ROW.size * (b["count"] - b["first"]), "invalid row encoding")
    result = []
    tick = ac["value"]
    ordinal = ac["next_dispatch_ordinal"]
    for n in range(a["count"], b["count"]):
        offset = (n - b["first"]) * ROW.size
        record = data[offset : offset + ROW.size]
        r = dict(zip(FIELDS, ROW.unpack(record), strict=True))
        ctl = r["control"]
        require(
            r["index"] == n
            and tick <= r["tick"] <= bc["value"]
            and ordinal <= r["next_cpu"] <= bc["next_dispatch_ordinal"],
            "wrong transfer ordinal or CPU cursor",
        )
        require(
            ctl & 128 and not ctl & 32 and r["timer"] == (5, 3, 1, 0)[ctl & 3],
            "invalid DMA enable/rate",
        )
        require(
            all(r[k] < (1 << 20) for k in FIELDS[3:9]),
            "address or length exceeds 20 bits",
        )
        ns = (r["source"] + (-1 if ctl & 64 else 1)) & 0xFFFFF
        nr = (r["remaining"] - 1) & 0xFFFFF
        nc = ctl
        if nr == 0:
            if ctl & 8:
                ns, nr = r["reload_source"], r["reload_length"]
            else:
                nc &= ~128
        require(
            (ns, nr, nc) == (r["next_source"], r["next_remaining"], r["next_control"]),
            "invalid transfer/reload",
        )
        require(
            r["port"] == (0x95 if ctl & 16 else 0x89)
            and r["stored"] == r["value"]
            and r["serviced"] in (0, 1),
            "wrong DMA destination or consumed value",
        )
        require(
            r["serviced"] or r["left"] == r["right"] == 0, "unserviced synthesis output"
        )
        chain = hashlib.sha256(chain + record).digest()
        tick, ordinal = r["tick"], r["next_cpu"]
        result.append(r)
    require(chain == expected, "native DMA digest differs")
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("opening", type=Path)
    parser.add_argument("closing", type=Path)
    args = parser.parse_args()
    pair = []
    for p in (args.opening, args.closing):
        with p.open("rb") as f:
            data = f.read((1 << 20) + 1)
        require(len(data) <= 1 << 20, "oversized snapshot")
        pair.append(json.loads(data))
    print(json.dumps(verify(*pair), separators=(",", ":")))
