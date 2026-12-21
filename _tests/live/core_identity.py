"""Verify the exact installed executables used by a live witness."""

import json
import re


def installed_revision(manifest, digests):
    """Require a release receipt that binds every selected filename and hash."""
    build = json.loads(manifest.read_bytes())
    revision = build["source_revision"]
    if not re.fullmatch(r"[a-f0-9]{40}", revision):
        raise ValueError("invalid package source revision")
    if not digests:
        raise ValueError("no core tools selected")
    for name, digest in digests.items():
        if build["binaries"].get(name) != digest:
            raise ValueError(f"installed core digest mismatch for {name}")
    return revision
