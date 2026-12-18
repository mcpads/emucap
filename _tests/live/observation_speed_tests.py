#!/usr/bin/env python3
import importlib.util
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch


PATH = Path(__file__).with_name('observation_speed.py')
SPEC = importlib.util.spec_from_file_location('observation_speed_under_test', PATH)
MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MODULE)
from support import with_file_roots  # noqa: E402


class StateErrorTests(unittest.TestCase):
    def test_retry_requires_an_explicit_unsafe_halt_code(self):
        error = {'error': {'code': 'io_error', 'message': 'unexpected unsafe_halt'}}
        client = Mock()
        client.call_result.return_value = (error, True)
        with patch.object(MODULE, 'instruction_units', return_value=True):
            self.assertEqual(MODULE.state_call(client, {}, 'save_state', {}), (None, error))
        client.call.assert_not_called()
        for content in ({'error_code': 'unsafe_halt'}, {'error': {'code': 'unsafe_halt'}}):
            client.call_result.side_effect = [(content, True), ({}, False)]
            with patch.object(MODULE, 'instruction_units', return_value=True):
                self.assertEqual(MODULE.state_call(client, {}, 'save_state', {}), ({}, None))
        self.assertEqual(client.call.call_count, 2)

    def test_lifecycle_fails_on_save_io_error(self):
        client = Mock()
        client.speed.return_value = {'percent': 50}
        client.call.return_value = {'state': 'frozen'}
        client.call_result.return_value = ({'error_code': 'io_error'}, True)
        with self.assertRaisesRegex(AssertionError, 'io_error'):
            MODULE.check_lifecycle(client, Path('work'), {})


class FileRootTests(unittest.TestCase):
    def test_home_preserves_parent_alias_and_explicit_policy(self):
        with tempfile.TemporaryDirectory() as directory:
            parent = Path(directory)
            alias = parent / "alias"
            try:
                alias.symlink_to(parent, target_is_directory=True)
            except OSError as exc:
                self.skipTest(str(exc))
            run = alias / "run"
            run.mkdir()
            env = {"EMUCAP_EMU_HOME": str(run / "home"),
                   "EMUCAP_EXPORT_ROOT": str(parent / "explicit")}
            roots = with_file_roots(env, parent / "other")
            self.assertEqual(roots["EMUCAP_EXPORT_ROOT"], env["EMUCAP_EXPORT_ROOT"])
            self.assertEqual(roots["EMUCAP_MEMORY_IMPORT_ROOT"], str(run.absolute()))
            self.assertNotIn("EMUCAP_MEMORY_IMPORT_ROOT", env)

    def test_witness_without_emulator_home_uses_only_its_output_directory(self):
        self.assertEqual(with_file_roots({}), {})
        with tempfile.TemporaryDirectory() as directory:
            run = Path(directory)
            override = {"EMUCAP_MEMORY_IMPORT_ROOT": str(run / "inputs")}
            with patch("subprocess.Popen", side_effect=FileNotFoundError) as spawn:
                with self.assertRaises(FileNotFoundError):
                    MODULE.Witness(run, override)
            env = spawn.call_args.kwargs["env"]
            self.assertEqual(env, {**override, "EMUCAP_EXPORT_ROOT": str(run.absolute())})


class Witness:
    def __init__(self, replies):
        self.replies = iter(replies)
        self.counts = []

    def call(self, tool, arguments):
        self.assertions(tool, arguments)
        return next(self.replies)

    def assertions(self, tool, arguments):
        assert tool == 'step'
        assert arguments['unit'] == 'frames'
        self.counts.append(arguments['count'])


class WarmupTests(unittest.TestCase):
    def test_continues_after_progressing_host_deadline(self):
        witness = Witness([
            {'status': 'interrupted', 'reason': 'host_deadline', 'completed': 2931},
            {'status': 'completed', 'completed': 669},
        ])
        MODULE.warmup(witness, {'execution_limits': {'frame': {'max_count': 5000}}}, 3600)
        self.assertEqual(witness.counts, [3600, 669])

    def test_rejects_interruption_without_progress(self):
        witness = Witness([
            {'status': 'interrupted', 'reason': 'host_deadline', 'completed': 0},
        ])
        with self.assertRaises(AssertionError):
            MODULE.warmup(witness, {'execution_limits': {'frame': {'max_count': 5000}}}, 3600)

    def test_rejects_unrelated_interruption(self):
        witness = Witness([
            {'status': 'interrupted', 'reason': 'breakpoint', 'completed': 10},
        ])
        with self.assertRaises(AssertionError):
            MODULE.warmup(witness, {'execution_limits': {'frame': {'max_count': 5000}}}, 3600)


if __name__ == '__main__':
    unittest.main()
