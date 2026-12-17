"""Sample the two owned processes and their files at completed recording boundaries."""

import json
from pathlib import Path
import subprocess
import sys
import time


def process_usage(pid):
    if sys.platform.startswith("linux"):
        proc = Path("/proc") / str(pid)
        rss = next(
            line
            for line in (proc / "status").read_text().splitlines()
            if line.startswith("VmRSS:")
        )
        rss_kib = int(rss.split()[1])
        descriptors = len(list((proc / "fd").iterdir()))
    elif sys.platform == "darwin":
        rss_kib = int(subprocess.check_output(["ps", "-p", str(pid), "-o", "rss="]))
        rows = subprocess.check_output(
            ["lsof", "-nP", "-p", str(pid), "-Ff"], text=True
        )
        descriptors = sum(
            row.startswith("f") and row[1:].isdigit() for row in rows.splitlines()
        )
    else:
        raise RuntimeError(
            "process sampling requires Linux procfs or macOS ps and lsof"
        )
    assert rss_kib > 0 and descriptors > 0
    return dict(pid=pid, rss_kib=rss_kib, descriptors=descriptors)


def files_under(directory):
    sizes = [
        p.stat().st_size
        for p in directory.rglob("*")
        if not p.is_symlink() and p.is_file()
    ]
    return dict(files=len(sizes), bytes=sum(sizes))


class ResourceSamples:
    def __init__(self, root, every):
        self.root = root
        self.every = every
        self.started = time.monotonic()
        self.rows = []

    def observe(self, witness, launch, completed, refs):
        if not self.every or completed % self.every:
            return
        status = witness.call("status")
        runtime = status["runtime_instance"]
        assert status["connected"] and status["state"] == "frozen"
        assert (
            runtime["launch_id"] == launch["launch_id"]
            and runtime["process_state"] == "alive"
        )
        assert runtime["emulator_pid"] == launch["pid"]
        assert {p for p in self.root.iterdir() if p.is_dir()} == (
            {self.root / "home"} | {Path(ref["bundle_path"]) for ref in refs}
        ), "unexpected recording or staging directory"
        row = dict(
            completed=completed,
            seconds=round(time.monotonic() - self.started, 3),
            mesen=process_usage(launch["pid"]),
            control=process_usage(witness.process.process.pid),
            home=files_under(self.root / "home"),
            trace_bytes=sum(ref["bytes"] for ref in refs),
            directory=files_under(self.root),
        )
        self.rows.append(row)
        print(json.dumps(dict(run=self.root.name, **row)), flush=True)
