"""Keep corresponding source names in sync with the release, including reused packages."""
import gzip
import json
from pathlib import Path
import re
import shutil
import tarfile

from native_payload import digest_file
from native_producer import command
from native_provenance import create_record


def source_name(filename, adapter, version):
    match = re.fullmatch(r'emucap-[0-9]+\.[0-9]+\.[0-9]+(?:-rc\.[0-9]+)?-'
                         + re.escape(adapter) + r'-(x86_64-unknown-linux-gnu|(?:x86_64|aarch64)-apple-darwin)-source\.tar\.gz',
                         filename)
    if not match or not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+(?:-rc\.[0-9]+)?', version):
        raise ValueError('invalid native source archive identity')
    return f'emucap-{version}-{adapter}-{match[1]}-source.tar.gz'


def stage_sources(original, output, adapter, version):
    target = output / source_name(original.name, adapter, version)
    if original.name == target.name:
        shutil.copyfile(original, target)
        return target
    old, new = original.name[:-7], target.name[:-7]

    def rename(path):
        root, sep, rest = path.partition('/')
        if root != old or '..' in rest.split('/'):
            raise ValueError('unexpected source archive root')
        return new + sep + rest

    # Windows and Unix can share this asset. Both producers must emit identical bytes.
    with tarfile.open(original, 'r:gz') as src, target.open('xb') as raw, \
            gzip.GzipFile(filename='', fileobj=raw, mode='wb', mtime=0, compresslevel=3) as gz, \
            tarfile.open(fileobj=gz, mode='w') as dst:
        for member in src:
            data = src.extractfile(member) if member.isfile() else None
            member.name = rename(member.name)
            member.pax_headers.pop('path', None)
            if member.islnk():
                member.linkname = rename(member.linkname)
                member.pax_headers.pop('linkpath', None)
            dst.addfile(member, data)
    return target


def refresh_sources(previous, source, output, adapter, platform, name, parents):
    """A same-version source correction must preserve the exact published runtime."""
    directory = previous.directory
    record = json.loads((directory / (name + '.json')).read_text())
    artifacts = record['artifacts']
    sources = [n for n in artifacts if n.endswith('-source.tar.gz')]
    fixed = [name + '.zip', name + '-recipes.tar.gz'] if platform == 'windows' else [name + '.tar.gz']
    if (len(sources) != 1 or set(artifacts) != {*fixed, *sources}
            or record['adapter'] != adapter or name != f'emucap-{record["version"]}-{adapter}-{record["target"]}'
            or record['source_revision'] != previous.record['native']['source_revision']
            or record['packaging_revision'] != previous.record['producer']['revision']
            or any(previous.record['files'][n]['sha256'] != h for n, h in artifacts.items())):
        raise ValueError('source refresh requires a matching authenticated package')
    if platform == 'windows' and previous.record['parents'] != [p.digest for p in parents]:
        raise ValueError('Windows source refresh requires the original runtime and source')
    archive = stage_sources(directory / sources[0], output, adapter, record['version'])
    for filename in fixed:
        shutil.copyfile(directory / filename, output / filename)
    del artifacts[sources[0]]
    artifacts[archive.name] = digest_file(archive)
    record['packaging_revision'] = command('git', '-C', Path(__file__).parent, 'rev-parse', 'HEAD')
    (output / (name + '.json')).write_text(json.dumps(record, indent=2) + '\n')
    (output / (name + '.sha256')).write_text(''.join(f'{h}  {n}\n' for n, h in artifacts.items()))
    create_record(output, source, 'package', adapter, platform, parents=parents)
