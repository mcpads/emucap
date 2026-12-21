"""Feed live native windows to the public two-campaign comparator."""

from contextlib import contextmanager
import json
from pathlib import Path
import shutil
import subprocess


@contextmanager
def compare(cli):
    with subprocess.Popen(
        [cli, "compare-instruction-streams"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
    ) as proc:
        try:
            yield proc
        finally:
            if proc.poll() is None:
                proc.kill()


def begin(proc, origin, first_frame, end_frame):
    header = dict(origin=origin, f_start=first_frame, f_end=end_frame)
    print(json.dumps(header), file=proc.stdin, flush=True)


def release_window(proc, ref, owned_directory, campaign, window, end_frame):
    bundle = Path(ref["bundle_path"]).resolve(strict=True)
    # Windows may return a verbatim path for the bundle and an ordinary
    # path for its owner. Verify directory identity before releasing anything.
    owner = owned_directory.resolve(strict=True)
    if not any(parent.samefile(owner) for parent in bundle.parents):
        raise ValueError(f"bundle is outside the campaign directory: {bundle}")
    print(
        json.dumps(
            dict(bundle_path=str(bundle), manifest_sha256=ref["manifest_sha256"])
        ),
        file=proc.stdin,
        flush=True,
    )
    line = proc.stdout.readline()
    if not line:
        raise RuntimeError(
            f"verifier stopped at campaign {campaign}, window {window}, frame {end_frame}"
        )
    expected = dict(
        format="emucap-verified-window-1",
        campaign=campaign,
        window=window,
        f_end=end_frame,
        manifest_sha256=ref["manifest_sha256"],
    )
    if json.loads(line) != expected:
        raise ValueError(f"unexpected verifier acknowledgement for {bundle}")
    shutil.rmtree(bundle)


def finish(proc):
    proc.stdin.close()
    output = proc.stdout.read()
    if proc.wait() != 0:
        raise RuntimeError(f"campaign comparison failed: {output}")
    return json.loads(output)
