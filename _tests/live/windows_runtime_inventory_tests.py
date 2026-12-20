import json
from pathlib import Path
import tempfile
import unittest

from qualification_batch import sha
from windows_runtime_inventory import freeze


class InventoryTests(unittest.TestCase):
    def test_freeze_checks_media_firmware_hosts_and_profile_bindings(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name in ('media/game/test.rom', 'firmware/test/bios.bin',
                         'native/test/emulator.exe', 'repo/target/release/emucap-mcp.exe',
                         'repo/target/release/emucap-bridge.exe'):
                path = root / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(name.encode())
            (root / 'repo/Cargo.toml').write_text(
                '[[bin]]\nname="emucap-mcp"\n[[bin]]\nname="emucap-bridge"\n')
            def entry(name):
                path = root / name
                return {'member': path.name, 'bytes': path.stat().st_size, 'sha256': sha(path)}
            media = {'rows': [{'id': 'game', 'adapter': 'test', 'content': 'test.rom',
                               'status': 'media_ready', 'files': [entry('media/game/test.rom')]}]}
            firmware = {'files': [dict(entry('firmware/test/bios.bin'), group='test')]}
            layout = {'core_directory': 'repo/target/release', 'native_directory': 'native',
                      'adapter_env': {'test': {'TEST_BIN': 'native/test/emulator.exe'}}}
            profile = {'launch_plan': {'content_path': str(root / 'media/game/test.rom')},
                       'env': {'TEST_BIN': str(root / 'native/test/emulator.exe')}}
            (root / 'game.json').write_text(json.dumps(profile), encoding='utf-8-sig')
            draft = {'rows': [{'id': 'game', 'profile': 'game.json', 'checks': ['observation_speed']}]}
            result = freeze(root, layout, media, firmware, draft)
            self.assertEqual(len(result['artifacts']), 6)
            (root / 'repo/target/release/emucap-bridge.exe').unlink()
            with self.assertRaisesRegex(ValueError, 'missing Windows host'):
                freeze(root, layout, media, firmware, draft)
            (root / 'media/game/test.rom').write_bytes(b'wrong')
            with self.assertRaisesRegex(ValueError, 'deployed bytes differ'):
                freeze(root, layout, media, firmware, draft)

    def test_software_gl_deployment_follows_the_n64_host_and_catches_deleted_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            core = root / 'repo/target/release'
            plugin = root / 'native/mupen64plus'
            native = plugin / 'mupen64plus.dll'
            for path in (core / 'emucap-mupen64plus.exe', native, root / 'media/game/test.rom'):
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(b'fixture')
            (root / 'repo/Cargo.toml').write_text('[[bin]]\nname="emucap-mupen64plus"\n')
            rom = {'member': 'test.rom', 'bytes': 7, 'sha256': sha(root / 'media/game/test.rom')}
            media = {'rows': [{'id': 'game', 'adapter': 'mupen64plus', 'content': 'test.rom',
                               'status': 'media_ready', 'files': [rom]}]}
            layout = {'core_directory': 'repo/target/release', 'native_directory': 'native',
                      'adapter_env': {'mupen64plus': {'EMUCAP_M64P_ROOT': plugin.relative_to(root).as_posix()}}}
            profile = {'launch_plan': {'content_path': str(root / 'media/game/test.rom')},
                       'env': {'EMUCAP_M64P_ROOT': str(plugin), 'GALLIUM_DRIVER': 'llvmpipe'}}
            (root / 'game.json').write_text(json.dumps(profile))
            draft = {'rows': [{'id': 'game', 'profile': 'game.json', 'checks': ['capture']}]}
            args = (root, layout, media, {'files': []}, draft)

            def install(where):
                copies = []
                for name in ('opengl32.dll', 'libgallium_wgl.dll'):
                    dst = where / name
                    dst.write_bytes(name.encode())
                    copies.append({'path': str(dst), 'sha256': sha(dst)})
                return {'files': copies}

            # Existing batches can omit the optional installer record.
            freeze(*args)
            with self.assertRaisesRegex(ValueError, 'deployment files'):
                freeze(*args, software_gl={'files': []})
            with self.assertRaisesRegex(ValueError, 'required host directory'):
                freeze(*args, software_gl=install(plugin))
            receipt = install(core)

            # A receipt for the default directory cannot vouch for a
            # different process selected through the launch profile.
            alternate = plugin / 'emucap-mupen64plus.exe'
            alternate.write_bytes(b'host')
            for override in ('EMUCAP_M64P_BIN', 'emucap_m64p_bin'):
                with self.subTest(override=override):
                    profile['env'][override] = str(alternate)
                    (root / 'game.json').write_text(json.dumps(profile))
                    with self.assertRaisesRegex(ValueError, 'required host directory'):
                        freeze(*args, software_gl=receipt)
                    freeze(*args, software_gl=install(plugin))
                    profile['env'].pop(override)

            outside = root / 'old-host.exe'
            outside.write_bytes(b'old')
            profile['env']['EMUCAP_M64P_BIN'] = str(outside)
            (root / 'game.json').write_text(json.dumps(profile))
            with self.assertRaisesRegex(ValueError, 'outside the installed executables'):
                freeze(*args, software_gl=receipt)
            profile['env']['EMUCAP_M64P_BIN'] = str(core / 'emucap-mupen64plus.exe')
            (root / 'game.json').write_text(json.dumps(profile))
            manifest = freeze(*args, software_gl=receipt)
            frozen = {item['path']: item['sha256'] for item in manifest['artifacts']}
            for item in receipt['files']:
                self.assertEqual(frozen[Path(item['path']).relative_to(root).as_posix()], item['sha256'])
            with self.assertRaisesRegex(ValueError, 'incomplete software OpenGL'):
                freeze(*args, software_gl={'files': receipt['files'][:1]})
            loader = core / 'opengl32.dll'
            loader.write_bytes(b'changed')
            with self.assertRaisesRegex(ValueError, 'missing or changed'):
                freeze(*args, software_gl=receipt)
            loader.unlink()
            with self.assertRaisesRegex(ValueError, 'missing or changed'):
                freeze(*args, software_gl=receipt)


if __name__ == '__main__':
    unittest.main()
