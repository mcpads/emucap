"""Native package boundaries: preserve relocatable links; reject path escape and ambiguity."""
import io
from release_sources import stage_sources
import tempfile
from pathlib import Path
import unittest
import subprocess
import json
import tarfile
import plistlib
import sys
import shutil
from contextlib import ExitStack
from unittest.mock import patch
import package_native
from package_native import copy_dolphin_gui, copy_pcsx2_qt_plugins, files_manifest, one, format_of, copy_library, move_app_metadata, refresh_executable_metadata, macho_dependencies, source_archive, restore_package, sha, select_outputs, linux_dependencies


class PackageBoundaries(unittest.TestCase):
    def test_reused_source_paths_and_links_follow_release(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            old = 'emucap-1.2.0-rc.0-mesen2-x86_64-unknown-linux-gnu-source'
            new = old.replace('-rc.0', '')
            source = root / (old + '.tar.gz')
            long_path = '/upstream/' + 'x' * 120
            with tarfile.open(source, 'w:gz') as archive:
                data = tarfile.TarInfo(old + long_path)
                data.size = 4
                archive.addfile(data, io.BytesIO(b'test'))
                for link, kind, target in [('hard', tarfile.LNKTYPE, data.name), ('sym', tarfile.SYMTYPE, 'hard')]:
                    member = tarfile.TarInfo(old + '/' + link)
                    member.type, member.linkname = kind, target
                    archive.addfile(member)
            for directory in [root / 'unix', root / 'windows']:
                directory.mkdir()
                result = stage_sources(source, directory, 'mesen2', '1.2.0')
                self.assertEqual(result.name, new + '.tar.gz')
                with tarfile.open(result) as archive:
                    self.assertEqual(archive.getnames(), [new + long_path, new + '/hard', new + '/sym'])
                    self.assertEqual(archive.extractfile(new + '/sym').read(), b'test')
            self.assertEqual(sha(root / 'unix' / result.name), sha(result))
            with self.assertRaisesRegex(ValueError, 'identity'):
                stage_sources(source, root, 'dolphin', '1.2.0')

    def test_fresh_package_has_no_reuse_parent(self):
        with tempfile.TemporaryDirectory() as d, ExitStack() as mocks:
            root = Path(d).resolve()
            src, output = root / 'native', root / 'artifacts'
            src.mkdir()
            binary = src / 'emulator'
            binary.write_bytes(b'native binary fixture')
            (src / 'emucap-build.json').write_text('{}')
            (root / 'Cargo.toml').write_text('[package]\nversion="1.1.0"\n')
            (root / 'NOTICE').write_text('notice')
            def archive(*args):
                result = output / 'fixture-source.tar.gz'
                result.write_bytes(b'source fixture')
                return result
            mocks.enter_context(patch.object(sys, 'argv', ['package_native', '--source', str(root),
                '--adapter', 'np2kai', '--platform', 'linux', '--output', str(output)]))
            mocks.enter_context(patch.object(package_native, 'select_outputs', return_value=(src, src, binary, binary)))
            mocks.enter_context(patch.object(package_native, 'run', return_value='a' * 40))
            mocks.enter_context(patch.object(package_native, 'linux_dependencies', return_value=[]))
            mocks.enter_context(patch.object(package_native, 'refresh_executable_metadata'))
            mocks.enter_context(patch.object(package_native, 'source_archive', side_effect=archive))
            record = mocks.enter_context(patch('native_provenance.create_record'))
            package_native.main()
            self.assertEqual(record.call_args.kwargs['parents'], [])
            self.assertTrue(list(output.glob('emucap-*.tar.gz')))

    def test_dolphin_gui_materializes_verified_source_license_links(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d).resolve()
            src, stage = root / 'dolphin', root / 'package'
            gui = src / 'build-emucap-gui/Binaries'
            gui.mkdir(parents=True)
            stage.mkdir()
            (gui / 'dolphin-emu').write_bytes(b'executable')
            (src / 'COPYING').write_bytes(b'license')
            (src / 'LICENSES').mkdir()
            (src / 'LICENSES/MIT.txt').write_bytes(b'mit')
            (gui / 'COPYING').symlink_to(src / 'COPYING')
            (gui / 'Licenses').symlink_to(src / 'LICENSES', target_is_directory=True)

            copy_dolphin_gui(src, stage)

            self.assertFalse((stage / 'gui/COPYING').is_symlink())
            self.assertFalse((stage / 'gui/Licenses').is_symlink())
            self.assertEqual((stage / 'gui/COPYING').read_bytes(), b'license')
            self.assertEqual((stage / 'gui/Licenses/MIT.txt').read_bytes(), b'mit')
            files_manifest(stage)

    def test_dolphin_gui_rejects_license_link_outside_verified_source(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d).resolve()
            src, stage = root / 'dolphin', root / 'package'
            gui = src / 'build-emucap-gui/Binaries'
            gui.mkdir(parents=True)
            stage.mkdir()
            outside = root / 'outside-license'
            outside.write_bytes(b'host data')
            (gui / 'COPYING').symlink_to(outside)
            with self.assertRaisesRegex(ValueError, 'escapes its verified source tree'):
                copy_dolphin_gui(src, stage)

    def test_internal_link_and_content_identity(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            (root / 'library').write_bytes(b'first')
            (root / 'alias').symlink_to('library')
            before = files_manifest(root)
            self.assertEqual(before['alias'], {'symlink': 'library'})
            (root / 'library').write_bytes(b'second')
            self.assertNotEqual(before['library'], files_manifest(root)['library'])

    def test_external_link_rejected(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d) / 'payload'
            root.mkdir()
            (Path(d) / 'private').write_bytes(b'outside')
            (root / 'escape').symlink_to('../private')
            with self.assertRaisesRegex(ValueError, 'escaping package symlink'):
                files_manifest(root)

    def test_library_alias_resolves_one_binary(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            ((root / 'lib.so.1').resolve()).write_bytes(b'ELF')
            (root / 'lib.so').symlink_to('lib.so.1')
            self.assertEqual(one(root, 'lib.so*').resolve(), (root / 'lib.so.1').resolve())
            (root / 'lib.so.other').write_bytes(b'different')
            with self.assertRaisesRegex(ValueError, 'expected one'):
                one(root, 'lib.so*')

    def test_shared_dependency_reuses_original_identity_after_relocation(self):
        with tempfile.TemporaryDirectory() as d:
            source, target = Path(d) / 'source', Path(d) / 'target'
            source.write_bytes(b'original library')
            origins = {}
            self.assertTrue(copy_library(source, target, origins))
            target.write_bytes(b'relocated library')
            self.assertFalse(copy_library(source, target, origins))
            source.write_bytes(b'different library')
            with self.assertRaisesRegex(ValueError, 'dependency collision'):
                copy_library(source, target, origins)

    def test_app_metadata_is_outside_resource_seal(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            metadata = root / 'Game.app/Contents/MacOS/emucap-game-build.json'
            metadata.parent.mkdir(parents=True)
            metadata.write_bytes(b'identity')
            binary = metadata.parent / 'game'
            binary.write_bytes(b'executable')
            move_app_metadata(root)
            self.assertFalse(metadata.exists())
            self.assertEqual((root / metadata.name).read_bytes(), b'identity')
            self.assertEqual(binary.read_bytes(), b'executable')
            metadata.write_bytes(b'conflicting identity')
            with self.assertRaisesRegex(ValueError, 'conflicting app metadata'):
                move_app_metadata(root)

    def test_relocated_executable_refreshes_every_identity_field(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            executable = root / 'np2kai_libretro.so'
            executable.write_bytes(b'relocated executable')
            metadata = root / 'emucap-np2kai-build.json'
            metadata.write_text(json.dumps({
                'core_sha256': '1' * 64,
                'binary_sha256': '2' * 64,
                'patchset_sha256': '3' * 64,
            }))

            refresh_executable_metadata(root, executable)

            value = json.loads(metadata.read_text())
            self.assertEqual(value['core_sha256'], sha(executable))
            self.assertEqual(value['binary_sha256'], sha(executable))
            self.assertEqual(value['patchset_sha256'], '3' * 64)

    def test_relocated_mupen_plugins_refresh_independently_from_core(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            core = root / 'libmupen64plus.so.2'
            core.write_bytes(b'relocated core')
            metadata = root / 'emucap-mupen64plus-build.json'
            plugins = ['mupen64plus-video-rice', 'mupen64plus-input-sdl', 'mupen64plus-rsp-hle']
            for name in plugins:
                (root / (name + '.so')).write_bytes(name.encode())
            metadata.write_text(json.dumps({'core_sha256': '0' * 64, 'plugin_sha256': dict.fromkeys(plugins, '1' * 64)}))
            refresh_executable_metadata(root, core)
            value = json.loads(metadata.read_text())
            self.assertEqual(value['core_sha256'], sha(core))
            self.assertEqual(value['plugin_sha256'], {name: sha(root / (name + '.so')) for name in plugins})

    @unittest.skipUnless(sys.platform == 'darwin', 'Mach-O loader fixture')
    def test_relocated_library_resolves_original_loader_relative_dependency(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d).resolve()
            original, stage = root / 'original', root / 'package'
            original.mkdir()
            stage.mkdir()
            (original / 'leaf.c').write_text('int leaf(void) { return 42; }')
            (original / 'parent.c').write_text('int leaf(void); int parent(void) { return leaf(); }')
            (root / 'main.c').write_text('int parent(void); int main(void) { return parent() != 42; }')
            leaf, parent = original / 'libleaf.dylib', original / 'libparent.dylib'
            subprocess.run(['cc', '-dynamiclib', str(original / 'leaf.c'), '-o', str(leaf),
                            '-Wl,-install_name,@loader_path/libleaf.dylib'], check=True)
            subprocess.run(['cc', '-dynamiclib', str(original / 'parent.c'), str(leaf),
                            '-o', str(parent), '-Wl,-install_name,' + str(parent)], check=True)
            binary = stage / 'probe'
            subprocess.run(['cc', str(root / 'main.c'), str(parent), '-Wl,-rpath,' + str(original),
                            '-o', str(binary)], check=True)
            macho_dependencies(stage, binary)
            self.assertNotIn(str(original), subprocess.check_output(['otool', '-l', binary], text=True))
            identity = subprocess.check_output(['otool', '-D', stage / 'lib' / parent.name], text=True)
            self.assertEqual(identity.splitlines()[1], '@rpath/' + parent.name)
            # Removing the build directory proves the original library is no longer needed.
            original.rename(root / 'unavailable')
            subprocess.run([str(binary)], check=True)

    @unittest.skipUnless(sys.platform == 'darwin', 'Mach-O signature fixture')
    def test_keep_verified_dylib_signature_only_when_unchanged(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            stage = root / 'package'
            stage.mkdir()
            (root / 'leaf.c').write_text('int leaf(void) { return 42; }')
            (root / 'main.c').write_text('int main(void) { return 0; }')
            app = stage / 'app'
            subprocess.run(['cc', str(root / 'main.c'), '-o', str(app)], check=True)
            keep, change, unsigned = (stage / (n + '.dylib') for n in ('keep', 'change', 'unsigned'))
            for lib in (keep, change, unsigned):
                ident = str(lib) if lib == change else '@rpath/' + lib.name
                subprocess.run(['cc', '-dynamiclib', str(root / 'leaf.c'), '-o', str(lib),
                                '-Wl,-install_name,' + ident], check=True)
                subprocess.run(['codesign', '--force', '--sign', '-', '--identifier', 'test.' + lib.stem,
                                str(lib)], check=True)
            subprocess.run(['codesign', '--remove-signature', str(unsigned)], check=True)
            before = sha(keep)
            with patch.object(subprocess, 'run', wraps=subprocess.run) as calls:
                macho_dependencies(stage, app)
            signed = {args.args[0][-1] for args in calls.call_args_list
                      if args.args[0][0] == 'codesign' and '--sign' in args.args[0]}
            self.assertNotIn(str(keep), signed)
            self.assertEqual(sha(keep), before)
            self.assertIn(str(change), signed)
            self.assertIn(str(unsigned), signed)
            for lib in (keep, change, unsigned):
                subprocess.run(['codesign', '--verify', '--strict', str(lib)], check=True)

    @unittest.skipUnless(sys.platform == 'darwin', 'Mach-O loader fixture')
    def test_standalone_headless_relative_rpath_resolves_before_packaging(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            build = root / 'original' / 'build-headless'
            libraries = build.parent / 'SDL' / 'macOS'
            stage = root / 'package'
            for path in (build, libraries, stage):
                path.mkdir(parents=True)
            (root / 'leaf.c').write_text('int leaf(void) { return 42; }')
            (root / 'main.c').write_text('int leaf(void); int main(void) { return leaf() != 42; }')
            leaf = libraries / 'libleaf.dylib'
            binary = build / 'probe'
            subprocess.run(['cc', '-dynamiclib', str(root / 'leaf.c'), '-o', str(leaf),
                            '-Wl,-install_name,@rpath/libleaf.dylib'], check=True)
            subprocess.run(['cc', str(root / 'main.c'), str(leaf), '-o', str(binary),
                            '-Wl,-rpath,@executable_path/../SDL/macOS'], check=True)
            copy = stage / binary.name
            shutil.copy2(binary, copy)
            macho_dependencies(stage, copy, build_executable=binary)
            self.assertNotIn('SDL/macOS', subprocess.check_output(['otool', '-l', copy], text=True))
            build.parent.rename(root / 'unavailable')
            subprocess.run([str(copy)], check=True)

    def test_source_omits_in_tree_build_products_and_keeps_their_inputs(self):
        cases = {
            'mednafen': (['src/mednafen', 'src/mednafen.emucap-build.json', 'config.log',
                          'config.status', 'Makefile', 'src/Makefile', 'po/Makefile.in',
                          'src/video/.dirstamp', 'include/config.h'],
                         ['configure', 'src/Makefile.in', 'po/Makefile.in.in', 'src/emucap.cpp']),
            'mesen2': (['UI/obj/project.assets.json', 'UI/bin/Release/Mesen', 'UI/Dependencies.zip'],
                       ['UI/UI.csproj', 'UI/Dependencies/data.txt']),
            'desmume-nds': (['desmume/src/frontend/posix/build-headless/cli/desmume-cli'],
                            ['desmume/src/frontend/posix/Makefile']),
        }
        for adapter, (outputs, inputs) in cases.items():
            with self.subTest(adapter=adapter), tempfile.TemporaryDirectory() as d:
                root = Path(d)
                src = root / 'src'
                subprocess.run(['git', 'init', '-q', str(root / 'repo')], check=True)
                for path in inputs + outputs:
                    (src / path).parent.mkdir(parents=True, exist_ok=True)
                    (src / path).write_text('source' if path in inputs else str(root))
                archive = source_archive(root / 'repo', src, adapter, root, 'example')
                with tarfile.open(archive) as packed:
                    self.assertEqual(
                        {p.name for p in packed if p.isfile() and '/upstream/' in p.name},
                        {'example-source/upstream/' + p for p in inputs},
                    )

    def test_source_omits_native_programs_regardless_of_filename(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            src = root / 'src'
            src.mkdir()
            subprocess.run(['git', 'init', '-q', str(root / 'repo')], check=True)
            (src / 'tool').write_bytes(b'\x7fELF')
            (src / 'tool.old').write_bytes(b'\xcf\xfa\xed\xfe')
            (src / 'device.sys').write_bytes(b'MZ' + bytes(58) + b'\x40\0\0\0PE\0\0')
            (src / 'module.DLL').write_bytes(b'library')
            (src / 'configure').write_bytes(b'#!/bin/sh\n')
            (src / 'configure').chmod(0o755)
            (src / 'readme').write_bytes(b'MZ text')
            archive = source_archive(root / 'repo', src, 'np2kai', root, 'example')
            with tarfile.open(archive) as packed:
                self.assertEqual({p.name for p in packed if p.isfile() and '/upstream/' in p.name},
                                 {'example-source/upstream/configure', 'example-source/upstream/readme'})

    def test_external_source_reference_is_preserved_without_host_content(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            repo, src, output = root / 'repo', root / 'upstream', root / 'output'
            for p in (repo, src, output): p.mkdir()
            subprocess.run(['git', 'init', '-q', str(repo)], check=True)
            (root / 'host-header').write_text('private host bytes')
            (src / 'system-headers').symlink_to('../host-header')
            (src / 'source.c').write_text('int main(void) { return 0; }')
            (src / 'absolute').symlink_to((root / 'host-header').resolve())
            (src / 'internal').symlink_to((src / 'source.c').resolve())
            archive = source_archive(repo, src, 'xemu', output, 'example')
            with tarfile.open(archive) as packed:
                self.assertNotIn('example-source/upstream/system-headers', packed.getnames())
                data = json.load(packed.extractfile('example-source/EXTERNAL-SYMLINKS.json'))
                self.assertEqual(data, {'system-headers': '../host-header', 'absolute': None})
                self.assertEqual(packed.getmember('example-source/upstream/internal').linkname, 'source.c')
                self.assertFalse(packed.getmember('example-source/upstream/source.c').uname)
                packed.extractall(root / 'restored', filter='data')
            self.assertFalse((root / 'restored/example-source/upstream/system-headers').exists())

    def test_reuse_requires_matching_revision_and_archive_bytes(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            old, inputs = root / 'old' / 'example', root / 'inputs'
            old.mkdir(parents=True)
            inputs.mkdir()
            (old / 'game').write_bytes(b'executable')
            identity = dict(source_revision='revision', adapter='example', target='test',
                            version='1.0.0', executable='game')
            (old / 'NATIVE-PACKAGE.json').write_text(json.dumps(dict(identity, files=files_manifest(old))))
            archive = inputs / 'example.tar.gz'
            with tarfile.open(archive, 'w:gz') as packed: packed.add(old, arcname='example')
            sources = inputs / 'example-source.tar.gz'
            sources.write_bytes(b'preserved upstream source archive')
            record = dict(identity, artifacts={p.name: sha(p) for p in (archive, sources)})
            (inputs / 'example.json').write_text(json.dumps(record))
            stage = root / 'restored' / 'example'
            self.assertEqual(restore_package(inputs, 'example', 'revision', stage).read_bytes(), b'executable')
            with self.assertRaisesRegex(ValueError, 'producer revision mismatch'):
                restore_package(inputs, 'example', 'other', root / 'wrong' / 'example')
            archive.write_bytes(b'tampered')
            with self.assertRaisesRegex(ValueError, 'digest mismatch'):
                restore_package(inputs, 'example', 'revision', root / 'tampered' / 'example')

    def test_pcsx2_outputs_follow_recipe_layout(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            build = root / 'adapters/pcsx2/work/pcsx2/build-emucap'
            app = build / 'pcsx2-qt/PCSX2.app'
            binary = app / 'Contents/MacOS/PCSX2'
            binary.parent.mkdir(parents=True)
            binary.write_bytes(b'native')
            (app / 'Contents/Info.plist').write_bytes(plistlib.dumps({'CFBundleExecutable': 'PCSX2'}))
            self.assertEqual(select_outputs(root, 'pcsx2', True)[2:], (app, binary))
            linux = build / 'pcsx2-qt/pcsx2-qt'
            linux.write_bytes(b'native')
            self.assertEqual(select_outputs(root, 'pcsx2', False)[2:], (linux.parent, linux))

    def test_pcsx2_linux_package_carries_producer_qt_plugins(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            plugins = root / 'native-dependencies/pcsx2/plugins'
            (plugins / 'platforms').mkdir(parents=True)
            (plugins / 'platforms/libqxcb.so').write_bytes(b'xcb')
            (plugins / 'imageformats').mkdir()
            (plugins / 'imageformats/libqpng.so').write_bytes(b'png')
            executable = root / 'package/runtime/pcsx2-qt'
            executable.parent.mkdir(parents=True)
            executable.write_bytes(b'native')

            copy_pcsx2_qt_plugins(root, executable)

            self.assertEqual((executable.parent / 'plugins/platforms/libqxcb.so').read_bytes(), b'xcb')
            self.assertEqual((executable.parent / 'plugins/imageformats/libqpng.so').read_bytes(), b'png')
            self.assertEqual((executable.parent / 'qt.conf').read_text(), '[Paths]\nPlugins = plugins\n')

    def test_pcsx2_linux_package_requires_xcb_plugin(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            executable = root / 'package/runtime/pcsx2-qt'
            executable.parent.mkdir(parents=True)
            executable.write_bytes(b'native')
            with self.assertRaisesRegex(ValueError, 'missing PCSX2 Qt platform plugin'):
                copy_pcsx2_qt_plugins(root, executable)

    @unittest.skipUnless(sys.platform == 'linux' and shutil.which('patchelf'), 'ELF loader fixture')
    def test_linux_closure_uses_producer_libraries_for_transitive_imports(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d).resolve()
            producer, system, stage = root / 'producer', root / 'system', root / 'stage'
            for p in (producer, system, stage): p.mkdir()
            for directory, value in ((producer, 7), (system, 99)):
                code = directory / 'value.c'
                code.write_text(f'int value(void) {{ return {value}; }}')
                subprocess.run(['cc', '-shared', '-fPIC', str(code), '-Wl,-soname,libvalue.so.1',
                                '-o', str(directory / 'libvalue.so.1')], check=True)
            wrapper = system / 'wrapper.c'
            wrapper.write_text('int value(void); int wrapper(void) { return value(); }')
            subprocess.run(['cc', '-shared', '-fPIC', str(wrapper), str(system / 'libvalue.so.1'),
                            '-Wl,-soname,libwrapper.so.1', '-Wl,-rpath,' + str(system),
                            '-o', str(system / 'libwrapper.so.1')], check=True)
            main = root / 'main.c'
            main.write_text('int value(void); int wrapper(void); int main(void) { return value()!=7 || wrapper()!=7; }')
            binary = stage / 'probe'
            subprocess.run(['cc', str(main), str(producer / 'libvalue.so.1'), str(system / 'libwrapper.so.1'),
                            '-Wl,-rpath,' + str(producer), '-Wl,-rpath,' + str(system), '-o', str(binary)], check=True)
            linux_dependencies(stage, [producer])
            producer.rename(root / 'unavailable-producer')
            system.rename(root / 'unavailable-system')
            subprocess.run([str(binary)], check=True)

    def test_file_type_uses_header(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / 'no-extension'
            path.write_bytes(b'\x7fELFpayload')
            self.assertEqual(format_of(path), 'elf')
            path.write_bytes(b'\xcf\xfa\xed\xfepayload')
            self.assertEqual(format_of(path), 'macho')
            path.write_bytes(b'ordinary resource')
            self.assertIsNone(format_of(path))


if __name__ == '__main__':
    unittest.main()
