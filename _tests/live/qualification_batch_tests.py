import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import qualification_batch as batch


class BatchTests(unittest.TestCase):
    def test_focus_cli_checks_reviewed_manifest_and_resumes_only_pending_work(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            profile, artifact = root / 'profile.json', root / 'runtime.bin'
            profile.write_bytes(b'{}')
            artifact.write_bytes(b'approved')
            plan = {'rows': [{'id': 'guest', 'profile': profile.name,
                              'checks': ['capture', 'input_pacing', 'observation_speed']}],
                    'artifacts': [{'path': artifact.name, 'sha256': batch.sha(artifact)}]}
            manifest = root / 'manifest.json'
            manifest.write_text(json.dumps(plan), encoding='utf-8')
            cmd = ['batch', '--manifest', str(manifest), '--output', str(root / 'out')]
            focused = cmd + ['--focus', 'guest/capture', '--focus', 'guest/observation_speed']
            with patch.object(batch, 'run_check', return_value={'passed': True}) as run:
                with patch('sys.argv', focused), self.assertRaises(SystemExit) as exited:
                    batch.main()
                self.assertEqual(exited.exception.code, 0)
                self.assertEqual(run.call_count, 2)
                artifact.write_bytes(b'changed')
                with patch('sys.argv', focused), self.assertRaisesRegex(ValueError, 'changed runtime'):
                    batch.main()
                artifact.write_bytes(b'approved')
                with patch('sys.argv', cmd), self.assertRaises(SystemExit) as exited:
                    batch.main()
                self.assertEqual(exited.exception.code, 0)
                self.assertEqual(run.call_count, 3)
                self.assertEqual(run.call_args.args[0], batch.CHECKS['input_pacing'])

    def test_focus_keeps_matrix_incomplete_and_full_resume_reuses_the_pass(self):
        rows = [{'id': 'guest', 'profile': 'guest.json', 'checks': ['input_pacing', 'capture']},
                {'id': 'other', 'profile': 'other.json', 'checks': ['capture']}]
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp)
            path = output / 'batch.json'
            with patch.object(batch, 'run_check', return_value={'passed': True}) as run:
                self.assertTrue(batch.execute(rows, {}, output, focus=['guest/capture']))
                run.assert_called_once_with(batch.CHECKS['capture'], 'guest.json',
                                            output / 'guest/capture/attempt-1')
                ledger = json.loads(path.read_bytes())
                self.assertFalse(ledger['passed'])
                self.assertEqual(list(ledger['checks']), ['guest/capture'])
                run.reset_mock()
                self.assertTrue(batch.execute(rows, {}, output))
                self.assertEqual([args.args[1] for args in run.call_args_list], ['guest.json', 'other.json'])
                self.assertTrue(json.loads(path.read_bytes())['passed'])

    def test_focus_retries_failures_and_preserves_unselected_failure(self):
        rows = [{'id': 'guest', 'profile': 'guest.json', 'checks': ['capture', 'input_pacing']}]
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp)
            with patch.object(batch, 'run_check', return_value={'passed': False}) as run:
                self.assertFalse(batch.execute(rows, {}, output, focus=['guest/input_pacing', 'guest/capture']))
                self.assertEqual([call.args[0] for call in run.call_args_list],
                                 [batch.CHECKS['capture'], batch.CHECKS['input_pacing']])
            with patch.object(batch, 'run_check', return_value={'passed': True}) as run:
                self.assertTrue(batch.execute(rows, {}, output, focus=['guest/capture']))
                self.assertTrue(batch.execute(rows, {}, output, focus=['guest/capture']))
                self.assertEqual(run.call_count, 1)
                ledger = json.loads((output / 'batch.json').read_bytes())
                self.assertFalse(ledger['passed'])
                self.assertEqual(len(ledger['checks']['guest/capture']), 2)
                self.assertEqual(len(ledger['checks']['guest/input_pacing']), 1)
                with self.assertRaisesRegex(ValueError, 'inputs changed'):
                    batch.execute(rows, {'changed': 'inputs'}, output, focus=['guest/capture'])

    def test_invalid_focus_is_rejected_before_any_launch_or_checkpoint(self):
        rows = [{'id': 'guest', 'profile': 'guest.json', 'checks': ['capture']}]
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp) / 'batch'
            with patch.object(batch, 'run_check') as run:
                for focus in ([], ['guest/capture', 'guest/unknown'], ['unknown/capture']):
                    with self.subTest(focus=focus), self.assertRaisesRegex(ValueError, 'ROW/CHECK'):
                        batch.execute(rows, {}, output, focus=focus)
                run.assert_not_called()
                self.assertFalse(output.exists())
                output.mkdir()
                (output / 'batch.json').write_bytes(b'{"inputs": {}, "checks": {"unexpected": []}}')
                with self.assertRaisesRegex(ValueError, 'outside the manifest'):
                    batch.execute(rows, {}, output)
                run.assert_not_called()

    def test_manifest_decodes_unicode_paths_and_hashes_original_bytes(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            profile = root / '확인 profile.json'
            profile.write_bytes(b'{}')
            binary = root / '실행 파일.exe'
            binary.write_bytes(b'example')
            manifest = root / 'matrix.json'
            plan = {'rows': [{'id': 'guest', 'profile': profile.name, 'checks': ['capture']}],
                    'artifacts': [{'path': binary.name, 'sha256': batch.sha(binary)}]}
            hashes = set()
            for encoding in ('utf-8', 'utf-8-sig'):
                with self.subTest(encoding=encoding):
                    manifest.write_bytes(json.dumps(plan, ensure_ascii=False).encode(encoding))
                    rows, inputs = batch.prepare(manifest)
                    self.assertTrue(profile.samefile(rows[0]['profile']))
                    self.assertEqual(inputs['artifact/0'], batch.sha(binary))
                    self.assertEqual(inputs['manifest'], batch.sha(manifest))
                    hashes.add(inputs['manifest'])
            self.assertEqual(len(hashes), 2)

    def test_checkpoint_survives_transient_windows_reader_and_preserves_denied_write(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'batch.json'
            batch.persist(path, {'generation': 1})
            denied = PermissionError('reader holds the previous checkpoint')
            denied.winerror = 32
            replace = Path.replace
            calls = 0

            def reader_releases(source, destination):
                nonlocal calls
                calls += 1
                if calls == 1:
                    self.assertEqual(json.loads(destination.read_text()), {'generation': 1})
                    raise denied
                return replace(source, destination)

            with patch.object(Path, 'replace', reader_releases):
                batch.persist(path, {'generation': 2})
            self.assertEqual(json.loads(path.read_text()), {'generation': 2})
            with patch.object(Path, 'replace', side_effect=denied), \
                    patch.object(batch.time, 'monotonic', side_effect=[0, 3]):
                with self.assertRaises(PermissionError):
                    batch.persist(path, {'generation': 3})
            self.assertEqual(json.loads(path.read_text()), {'generation': 2})
            self.assertEqual(json.loads(path.with_suffix('.tmp').read_text()), {'generation': 3})
            with patch.object(Path, 'replace', side_effect=PermissionError('permissions')):
                with self.assertRaises(PermissionError):
                    batch.persist(path, {'generation': 4})

    def test_failed_row_does_not_skip_later_checks_and_resume_retries_only_failure(self):
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp)
            rows = [{'id': 'first', 'profile': 'first.json', 'checks': ['observation_speed']},
                    {'id': 'second', 'profile': 'second.json', 'checks': ['input_pacing']}]
            with patch.object(batch, 'run_check', side_effect=[{'passed': False}, {'passed': True}]) as run:
                self.assertFalse(batch.execute(rows, {'frozen': 'inputs'}, output))
                self.assertEqual(run.call_count, 2)
            with patch.object(batch, 'run_check', return_value={'passed': True}) as run:
                self.assertTrue(batch.execute(rows, {'frozen': 'inputs'}, output))
                self.assertEqual(run.call_count, 1)
            with self.assertRaisesRegex(ValueError, 'inputs changed'):
                batch.execute(rows, {'frozen': 'changed'}, output)

    def test_zero_exit_without_managed_stop_receipt_is_not_a_pass(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            script = root / 'witness.py'
            script.write_text('import sys,json\nfrom pathlib import Path\n'
                              'out=Path(sys.argv[sys.argv.index("--output")+1]);out.mkdir()\n'
                              '(out/"result.json").write_text(json.dumps({"passed":True}))\n')
            result = batch.run_check(script, root / 'profile.json', root / 'attempt')
            self.assertEqual(result['exit_code'], 0)
            self.assertFalse(result['passed'])
            with script.open('a') as stream:
                stream.write('(out/"stop.json").write_text(json.dumps({"stopped":False}))\n')
            result = batch.run_check(script, root / 'profile.json', root / 'refused-stop')
            self.assertFalse(result['passed'])
            with script.open('a') as stream:
                stream.write('(out/"stop.json").write_text(json.dumps({"stopped":True}))\n')
            result = batch.run_check(script, root / 'profile.json', root / 'confirmed-stop')
            self.assertTrue(result['passed'])

    def test_changed_artifact_fails_before_any_launch(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / 'profile.json').write_text('{}')
            artifact = root / 'emulator.exe'
            artifact.write_bytes(b'original')
            manifest = root / 'matrix.json'
            manifest.write_text(json.dumps({'rows': [{'id': 'guest', 'profile': 'profile.json',
                                                       'checks': ['observation_speed']}],
                                           'artifacts': [{'path': 'emulator.exe', 'sha256': batch.sha(artifact)}]}))
            batch.prepare(manifest)
            artifact.write_bytes(b'changed')
            with self.assertRaisesRegex(ValueError, 'changed runtime artifact'):
                batch.prepare(manifest)


if __name__ == '__main__':
    unittest.main()
