"""Input identity and verified runtime cache for native build CI (no publication)."""
import argparse
import ctypes as c
from ctypes import wintypes as w
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import xml.etree.ElementTree as ET

ROOT = Path(__file__).resolve().parents[2]
OUTPUTS = {
    'mesen2': ('work/mesen/bin/win-x64/Release', 'Mesen.exe'),
    'dolphin': ('work/dolphin-src/Binary/x64', 'Dolphin.exe'),
    'ppsspp': ('work/ppsspp/build-headless/Release', 'PPSSPPHeadless.exe'),
}


def sha(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def identity(root, adapter, toolchain):
    if adapter not in OUTPUTS:
        raise ValueError(f'unknown native recipe: {adapter}')
    # These PowerShell recipes consume only their adapter trees. The MSYS2
    # recipes own _common; changing their helpers must not rebuild MSVC outputs.
    paths = subprocess.check_output(
        ['git', 'ls-files', '-z', '--', f'adapters/{adapter}',
         '_tests/release/native_build.py',
         'tools/deploy/public/.github/workflows/native-adapters.yml',
         '.github/workflows/native-adapters.yml'], cwd=root,
    ).decode().split('\0')
    files = {}
    for name in sorted(set(filter(None, paths))):
        if name.endswith('.md'):
            continue
        path = root / name
        if path.is_symlink():
            raise ValueError(f'symlink build input: {name}')
        files[name] = sha(path)
    if f'adapters/{adapter}/upstream.lock' not in files:
        raise ValueError('native identity requires a tracked upstream lock')
    # The public workflow replaces the private overlay at sync time.
    workflow = 'tools/deploy/public/.github/workflows/native-adapters.yml'
    if workflow in files:
        files['.github/workflows/native-adapters.yml'] = files.pop(workflow)
    record = dict(schema=1, adapter=adapter, target='windows-x86_64',
                  toolchain=toolchain, inputs=files)
    encoded = json.dumps(record, sort_keys=True, separators=(',', ':')).encode()
    return hashlib.sha256(encoded).hexdigest(), record


def payload_hashes(directory):
    files = {}
    for path in sorted(directory.rglob('*')):
        if path.is_symlink():
            raise ValueError(f'symlink payload: {path}')
        relative = path.relative_to(directory).as_posix()
        # Provenance is independently authenticated before cache consumption.
        # The compilation manifest owns only the original runtime payload.
        if relative in ('NATIVE-PROVENANCE.json', 'NATIVE-PROVENANCE.sigstore.json') or relative.startswith('provenance/'):
            continue
        if path.is_file() and path != directory / 'NATIVE-BUILD.json':
            files[path.relative_to(directory).as_posix()] = sha(path)
    return files


def verify(directory, key):
    record = json.loads((directory / 'NATIVE-BUILD.json').read_text())
    if record['identity'] != key or record['files'] != payload_hashes(directory):
        raise ValueError('native cache identity or payload mismatch')
    if not record['files']:
        raise ValueError('empty native payload')
    return record


ASSEMBLY = 'urn:schemas-microsoft-com:asm.v1'
APP = 'urn:schemas-microsoft-com:asm.v3'
SETTINGS = 'http://schemas.microsoft.com/SMI/2019/WindowsSettings'
PAGE = f'<activeCodePage xmlns="{SETTINGS}">UTF-8</activeCodePage>'.encode()
# The staging step owns these files until the build manifest is written.
# Keep each native build's hash in sync with its startup path encoding.
UTF8_HOSTS = {
    'mame-pc98': ('mame.exe', 'emucap-mame-build.json'),
    'mame-neogeo': ('mame.exe', 'emucap-mame-build.json'),
    'flycast': ('flycast.exe', 'emucap-flycast-build.json'),
    'desmume-nds': ('desmume-cli.exe', 'emucap-desmume-build.json'),
    'openmsx': ('openmsx.exe', 'emucap-openmsx-build.json'),
    'pcsx2': ('pcsx2-qt.exe', 'emucap-pcsx2-build.json'),
    'ppsspp': ('PPSSPPHeadless.exe', 'emucap-ppsspp-build.json'),
}


def check_utf8_manifest(data):
    root = ET.fromstring(data)
    pages = root.findall(f'{{{APP}}}application/{{{APP}}}windowsSettings/{{{SETTINGS}}}activeCodePage')
    all_pages = [item for item in root.iter() if item.tag.split('}')[-1] == 'activeCodePage']
    if (root.tag != f'{{{ASSEMBLY}}}assembly' or all_pages != pages
            or [p.text for p in pages] != ['UTF-8']):
        raise ValueError('Windows host requires one UTF-8 process code page')


def with_utf8(data):
    """Retain all other XML, including MAME's window and DPI declarations."""
    root = ET.fromstring(data)
    if root.tag != f'{{{ASSEMBLY}}}assembly' or data.count(b'</assembly>') != 1:
        raise ValueError('expected one Windows application manifest')
    if any(element.tag.split('}')[-1] == 'activeCodePage' for element in root.iter()):
        check_utf8_manifest(data)
        return data
    if root.findall(f'{{{APP}}}application'):
        end = b'</asmv3:windowsSettings>' if b'</asmv3:windowsSettings>' in data else b'</windowsSettings>'
        if data.count(end) != 1:
            raise ValueError('unrecognized application settings')
        updated = data.replace(end, PAGE + end)
    else:
        settings = (f'<application xmlns="{APP}"><windowsSettings>'.encode() + PAGE
                    + b'</windowsSettings></application></assembly>')
        updated = data.replace(b'</assembly>', settings)
    check_utf8_manifest(updated)
    return updated


def _win32(name, result, types, *args):
    function = getattr(c.WinDLL('kernel32', use_last_error=True), name)
    function.restype = result
    function.argtypes = types
    value = function(*args)
    if not value:
        raise c.WinError(c.get_last_error())
    return value


def manifest_resource(path):
    # LOAD_LIBRARY_AS_DATAFILE, RT_MANIFEST, CREATEPROCESS_MANIFEST_RESOURCE_ID.
    module = _win32('LoadLibraryExW', w.HMODULE, [w.LPCWSTR, w.HANDLE, w.DWORD], str(path), None, 2)
    try:
        languages = []
        callback = c.WINFUNCTYPE(w.BOOL, w.HMODULE, c.c_void_p, c.c_void_p, w.WORD, w.LPARAM)

        @callback
        def record(_module, _type, _name, language, _context):
            languages.append(language)
            return True

        _win32('EnumResourceLanguagesW', w.BOOL,
               [w.HMODULE, c.c_void_p, c.c_void_p, callback, w.LPARAM], module, 24, 1, record, 0)
        if len(languages) != 1:
            raise ValueError('expected exactly one manifest language')
        item = _win32('FindResourceW', w.HRSRC, [w.HMODULE, c.c_void_p, c.c_void_p], module, 1, 24)
        length = _win32('SizeofResource', w.DWORD, [w.HMODULE, w.HRSRC], module, item)
        handle = _win32('LoadResource', w.HGLOBAL, [w.HMODULE, w.HRSRC], module, item)
        address = _win32('LockResource', c.c_void_p, [w.HGLOBAL], handle)
        return languages[0], c.string_at(address, length)
    finally:
        _win32('FreeLibrary', w.BOOL, [w.HMODULE], module)


def embed_utf8(path):
    if os.name != 'nt' or path.is_symlink() or not path.is_file():
        raise ValueError('expected a freshly built Windows host')
    path = path.resolve(strict=True)
    language, original = manifest_resource(path)
    data = with_utf8(original)
    if original == data:
        return
    with tempfile.TemporaryDirectory(dir=path.parent) as folder:
        output = Path(folder) / path.name
        shutil.copyfile(path, output)
        edit = _win32('BeginUpdateResourceW', w.HANDLE, [w.LPCWSTR, w.BOOL], str(output), False)
        try:
            _win32('UpdateResourceW', w.BOOL, [w.HANDLE, c.c_void_p, c.c_void_p, w.WORD, c.c_void_p, w.DWORD],
                   edit, 24, 1, language, c.create_string_buffer(data), len(data))
        except BaseException:
            _win32('EndUpdateResourceW', w.BOOL, [w.HANDLE, w.BOOL], edit, True)
            raise
        _win32('EndUpdateResourceW', w.BOOL, [w.HANDLE, w.BOOL], edit, False)
        if manifest_resource(output) != (language, data):
            raise ValueError('Windows manifest readback failed')
        # The temporary file inherits private ACLs. Keep the staged file
        # and its inherited permissions when copying the verified bytes.
        with output.open('rb') as source, path.open('r+b') as staged:
            shutil.copyfileobj(source, staged)
            staged.truncate()
        if sha(path) != sha(output):
            raise ValueError('Windows host copy verification failed')


def set_host_encoding(adapter, directory):
    """Finalize only the staged host, before payload hashing and attestation."""
    if adapter not in UTF8_HOSTS:
        return
    filename, sidecar = UTF8_HOSTS[adapter]
    binary, metadata = directory / filename, directory / sidecar
    if (not binary.is_file() or binary.is_symlink() or not metadata.is_file()
            or metadata.is_symlink() or binary.stat().st_nlink != 1 or metadata.stat().st_nlink != 1
            or any(directory.glob('NATIVE-*.json'))):
        raise ValueError(f'expected a fresh {adapter} staging directory')
    info = json.loads(metadata.read_text(encoding='utf-8-sig'))
    if info.get('binary_sha256') != sha(binary):
        raise ValueError(f'build metadata does not match the staged {adapter} executable')
    embed_utf8(binary)
    check_utf8_manifest(manifest_resource(binary.resolve(strict=True))[1])
    digest = sha(binary)
    if info['binary_sha256'] != digest:
        info['binary_sha256'] = digest
        metadata.write_text(json.dumps(info, indent=2) + '\n', encoding='utf-8')


def stage(adapter, directory, key, inputs):
    if directory.exists():
        raise ValueError('staging directory must be absent')
    relative, binary = OUTPUTS[adapter]
    source = ROOT / 'adapters' / adapter / relative
    if not (source / binary).is_file():
        raise ValueError(f'missing native executable: {binary}')
    if adapter == 'mesen2':
        check_utf8_manifest(manifest_resource((source / binary).resolve(strict=True))[1])
    excluded = {'.pdb', '.lib', '.exp', '.ilk', '.obj', '.iobj', '.ipdb', '.log'}
    for path in source.rglob('*'):
        if '.git' in path.relative_to(source).parts:
            continue
        if path.is_symlink():
            raise ValueError(f'symlink build output: {path}')
        if path.is_file() and path.suffix.lower() not in excluded:
            target = directory / path.relative_to(source)
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(path, target)
    set_host_encoding(adapter, directory)
    record = dict(identity=key, build_inputs=inputs, files=payload_hashes(directory))
    (directory / 'NATIVE-BUILD.json').write_text(json.dumps(record, indent=2) + '\n')
    verify(directory, key)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('operation', choices=['identity', 'stage', 'verify'])
    parser.add_argument('--adapter', choices=OUTPUTS, required=True)
    parser.add_argument('--toolchain', required=True)
    parser.add_argument('--directory', type=Path, default=Path('native-payload'))
    args = parser.parse_args()
    key, inputs = identity(ROOT, args.adapter, args.toolchain)
    if args.operation == 'identity':
        print(key)
        if os.environ.get('GITHUB_OUTPUT'):
            with open(os.environ['GITHUB_OUTPUT'], 'a') as stream:
                stream.write(f'key={key}\n')
    elif args.operation == 'stage':
        stage(args.adapter, args.directory, key, inputs)
    else:
        verify(args.directory, key)


if __name__ == '__main__':
    main()
