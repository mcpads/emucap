"""Identify the actual core tools used by the Xbox clock and IRQ witnesses."""

import hashlib
import json
import re
import shutil
import subprocess

from observation_speed import core_binary


def identify(root, out, *, include_diff=False):
    tools = ('emucap', 'emucap-mcp', 'emucap-broker', 'emucap-xemu-bridge')
    paths = {name: core_binary(root / 'target/release', name) for name in tools}
    digests = {}
    for name, binary in paths.items():
        with binary.open('rb') as stream:
            digests[name] = hashlib.file_digest(stream, 'sha256').hexdigest()

    manifest = root / 'CORE-BUILD.json'
    if not (root / '.git').exists() and manifest.is_file():
        build = json.loads(manifest.read_bytes())
        revision = build['source_revision']
        if not re.fullmatch(r'[a-f0-9]{40}', revision):
            raise ValueError('invalid package source revision')
        for name, path in paths.items():
            if build['binaries'].get(path.name) != digests[name]:
                raise ValueError(f'installed core digest mismatch for {path.name}')
        shutil.copyfile(manifest, out / manifest.name)
    else:
        revision = subprocess.check_output(
            ['git', 'rev-parse', 'HEAD'], cwd=root, text=True).strip()
        if include_diff:
            diff = subprocess.check_output(['git', 'diff', 'HEAD'], cwd=root)
            (out / 'source.diff').write_bytes(diff)
    return revision, digests
