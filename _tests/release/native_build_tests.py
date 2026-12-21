import importlib.util
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('native_build', Path(__file__).with_name('native_build.py'))
build = importlib.util.module_from_spec(spec)
spec.loader.exec_module(build)


class NativeBuildTests(unittest.TestCase):
    def test_needs_one_active_utf8_page(self):
        page = '<activeCodePage xmlns="http://schemas.microsoft.com/SMI/2019/WindowsSettings">UTF-8</activeCodePage>'
        wrapper = ('<assembly xmlns="urn:schemas-microsoft-com:asm.v1">'
                   '<application xmlns="urn:schemas-microsoft-com:asm.v3"><windowsSettings>'
                   '{}</windowsSettings></application></assembly>')
        build.check_utf8_manifest(wrapper.format(page).encode('utf-8-sig'))
        for bad in ['', '<!--' + page + '-->', page * 2, page.replace('UTF-8', 'Legacy'),
                    page.replace('2019', '2016')]:
            with self.subTest(page=bad), self.assertRaisesRegex(ValueError, 'UTF-8'):
                build.check_utf8_manifest(wrapper.format(bad))

    def test_utf8_staging_retains_compatibility_and_existing_settings(self):
        wrapper = ('<assembly xmlns="urn:schemas-microsoft-com:asm.v1" '
                   'xmlns:asmv3="urn:schemas-microsoft-com:asm.v3">'
                   '<compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">'
                   '<application><supportedOS Id="test"/></application></compatibility>'
                   '{}</assembly>')
        for body in [
            '',
            '<asmv3:application><asmv3:windowsSettings><dpiAware>true</dpiAware>'
            '</asmv3:windowsSettings></asmv3:application>',
            '<application xmlns="urn:schemas-microsoft-com:asm.v3"><windowsSettings>'
            '<longPathAware>true</longPathAware></windowsSettings></application>',
        ]:
            with self.subTest(body=body):
                raw = wrapper.format(body).encode()
                data = build.with_utf8(raw)
                build.check_utf8_manifest(data)
                self.assertEqual(build.with_utf8(data), data)
                self.assertEqual(data.count(build.PAGE), 1)
                self.assertIn(b'<supportedOS Id="test"/>', data)
                if body:
                    self.assertEqual(data.replace(build.PAGE, b''), raw)

    def test_manifest_edit_keeps_staged_file_identity_and_verifies_readback(self):
        raw = b'<assembly xmlns="urn:schemas-microsoft-com:asm.v1"></assembly>'
        updated = build.with_utf8(raw)
        for valid in (True, False):
            with self.subTest(valid=valid), tempfile.TemporaryDirectory() as tmp:
                host = (Path(tmp) / 'host.exe').resolve()
                host.write_bytes(b'original host')
                original = host.stat()

                def win32(name, _result, _types, *args):
                    if name == 'BeginUpdateResourceW':
                        copy = Path(args[0])
                        self.assertNotEqual(copy, host)
                        self.assertEqual(copy.read_bytes(), b'original host')
                        copy.write_bytes(b'edited')
                    return 1

                resources = [(0, raw), (0, updated if valid else raw)]
                with patch.object(build, 'os') as platform, patch.object(build, '_win32', side_effect=win32), \
                        patch.object(build, 'manifest_resource', side_effect=resources):
                    platform.name = 'nt'
                    if valid:
                        build.embed_utf8(host)
                    else:
                        with self.assertRaisesRegex(ValueError, 'manifest readback'):
                            build.embed_utf8(host)
                self.assertEqual(host.stat().st_ino, original.st_ino)
                self.assertEqual(host.read_bytes(), b'edited' if valid else b'original host')
                self.assertEqual(list(host.parent.iterdir()), [host])

    def test_staging_rejects_shared_executable_and_metadata(self):
        for name in build.UTF8_HOSTS['openmsx']:
            with self.subTest(name=name), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                for member in build.UTF8_HOSTS['openmsx']:
                    (root / member).write_bytes(b'original')
                (root / 'original').hardlink_to(root / name)
                with self.assertRaisesRegex(ValueError, 'fresh openmsx'):
                    build.set_host_encoding('openmsx', root)
                self.assertEqual((root / 'original').read_bytes(), b'original')

    def test_utf8_staging_rejects_unknown_or_conflicting_settings(self):
        for bad in [
            b'<root/>',
            b'<assembly xmlns="urn:schemas-microsoft-com:asm.v1"><activeCodePage>UTF-8</activeCodePage></assembly>',
            b'<assembly xmlns="urn:schemas-microsoft-com:asm.v1"><application xmlns="urn:schemas-microsoft-com:asm.v3"/></assembly>',
        ]:
            with self.subTest(manifest=bad), self.assertRaises(ValueError):
                build.with_utf8(bad)
        valid = build.with_utf8(b'<assembly xmlns="urn:schemas-microsoft-com:asm.v1"></assembly>')
        for bad in [valid.replace(b'UTF-8', b'Legacy'), valid.replace(build.PAGE, build.PAGE * 2)]:
            with self.assertRaisesRegex(ValueError, 'UTF-8'):
                build.with_utf8(bad)

    def test_staged_encoding_checks_the_source_hash_and_preserves_build_identity(self):
        manifest = build.with_utf8(b'<assembly xmlns="urn:schemas-microsoft-com:asm.v1"></assembly>')
        for adapter, (name, sidecar) in build.UTF8_HOSTS.items():
            with self.subTest(adapter=adapter), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                exe = root / name
                meta = root / sidecar
                exe.write_bytes(b'original')
                native = dict(binary_sha256=build.sha(exe), patchset_sha256='a' * 64)
                meta.write_text(json.dumps(native))
                exe.write_bytes(b'other build')
                with self.assertRaisesRegex(ValueError, 'metadata'):
                    build.set_host_encoding(adapter, root)
                self.assertEqual(json.loads(meta.read_text()), native)
                exe.write_bytes(b'original')
                with patch.object(build, 'embed_utf8', side_effect=lambda p: p.write_bytes(b'updated')), \
                        patch.object(build, 'manifest_resource', return_value=(1033, manifest)):
                    build.set_host_encoding(adapter, root)
                self.assertEqual(json.loads(meta.read_text()), dict(native, binary_sha256=build.sha(exe)))
                (root / 'NATIVE-BUILD.json').write_text('{}')
                with self.assertRaisesRegex(ValueError, 'fresh'):
                    build.set_host_encoding(adapter, root)

    def test_ppsspp_staging_hashes_changed_host_without_editing_build_directory(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            folder, name = build.OUTPUTS['ppsspp']
            src = root / 'adapters/ppsspp' / folder
            src.mkdir(parents=True)
            host = src / name
            host.write_bytes(b'original')
            sidecar = src / 'emucap-ppsspp-build.json'
            before = dict(binary_sha256=build.sha(host), assets_sha256='a' * 64)
            sidecar.write_text(json.dumps(before))
            data = build.with_utf8(b'<assembly xmlns="urn:schemas-microsoft-com:asm.v1"></assembly>')
            with patch.object(build, 'ROOT', root), \
                    patch.object(build, 'embed_utf8', side_effect=lambda p: p.write_bytes(b'updated')), \
                    patch.object(build, 'manifest_resource', return_value=(1033, data)):
                build.stage('ppsspp', root / 'payload', 'identity', {})
            hashes = build.verify(root / 'payload', 'identity')['files']
            self.assertEqual(host.read_bytes(), b'original')
            self.assertEqual(json.loads(sidecar.read_text()), before)
            self.assertNotEqual(hashes[name], before['binary_sha256'])
            self.assertEqual(json.loads((root / 'payload' / sidecar.name).read_text()),
                             dict(before, binary_sha256=hashes[name]))

    def test_native_changes_invalidate_but_core_and_documentation_do_not(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            subprocess.run(['git', 'init', '-q', tmp], check=True)
            def write(name, value):
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(value)
            write('adapters/ppsspp/upstream.lock', 'pinned source')
            write('adapters/ppsspp/README.md', 'first docs')
            write('adapters/_common/build-lock.sh', 'MSYS2 helper')
            write('Cargo.toml', 'version = "1.0"')
            subprocess.run(['git', '-C', tmp, 'add', '.'], check=True)
            first = build.identity(root, 'ppsspp', 'compiler-a')[0]
            write('Cargo.toml', 'version = "2.0"')
            write('adapters/ppsspp/README.md', 'second docs')
            write('adapters/_common/build-lock.sh', 'different MSYS2 helper')
            self.assertEqual(first, build.identity(root, 'ppsspp', 'compiler-a')[0])
            self.assertNotEqual(first, build.identity(root, 'ppsspp', 'compiler-b')[0])
            write('adapters/ppsspp/upstream.lock', 'different source')
            self.assertNotEqual(first, build.identity(root, 'ppsspp', 'compiler-a')[0])

    def test_reuse_rejects_changed_missing_extra_and_wrong_identity(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            binary = root / 'native.exe'
            binary.write_bytes(b'original')
            (root / 'NATIVE-BUILD.json').write_text(json.dumps({
                'identity': 'expected', 'files': build.payload_hashes(root)}))
            build.verify(root, 'expected')
            with self.assertRaises(ValueError):
                build.verify(root, 'different')
            binary.write_bytes(b'changed')
            with self.assertRaises(ValueError):
                build.verify(root, 'expected')
            binary.unlink()
            with self.assertRaises(ValueError):
                build.verify(root, 'expected')
            binary.write_bytes(b'original')
            (root / 'unexpected.dll').write_bytes(b'extra')
            with self.assertRaises(ValueError):
                build.verify(root, 'expected')


    def test_stage_retains_runtime_dependencies_and_rejects_missing_executable(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            previous = build.ROOT
            build.ROOT = root
            try:
                source = root / 'adapters/dolphin' / build.OUTPUTS['dolphin'][0]
                source.mkdir(parents=True)
                with self.assertRaises(ValueError):
                    build.stage('dolphin', root / 'missing', 'identity', {})
                (source / 'Dolphin.exe').write_bytes(b'executable')
                (source / 'runtime.dll').write_bytes(b'dependency')
                (source / 'debug.pdb').write_bytes(b'debug symbols')
                (source / 'assets').mkdir()
                (source / 'assets/font.bin').write_bytes(b'font')
                (source / 'assets/.nojekyll').write_bytes(b'')
                (source / 'assets/.git').write_text('gitdir: private build location')
                build.stage('dolphin', root / 'payload', 'identity', {})
                record = build.verify(root / 'payload', 'identity')
                self.assertEqual(set(record['files']), {
                    'Dolphin.exe', 'runtime.dll', 'assets/font.bin', 'assets/.nojekyll'})
                (root / 'payload/assets/NATIVE-BUILD.json').write_text('{}')
                with self.assertRaises(ValueError):
                    build.verify(root / 'payload', 'identity')
            finally:
                build.ROOT = previous


if __name__ == '__main__':
    unittest.main()
