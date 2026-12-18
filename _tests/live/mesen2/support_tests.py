"""Closing a controller must not wait on a child that retained its output pipe."""

import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

from support import McpProcess, read_runtime_record, staged_core


class PublishedRecordTests(unittest.TestCase):
    def test_accepts_only_complete_records(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "link.json"
            path.write_bytes(b'{"state":"active"}')
            self.assertEqual(read_runtime_record(path), {"state": "active"})
            path.write_bytes(b'{"state":')
            with self.assertRaises(json.JSONDecodeError):
                read_runtime_record(path)

    def test_closes_observed_version_before_decoding(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "link.json"
            path.write_bytes(b'{"state":"active"}')
            replacement = path.with_suffix(".tmp")
            replacement.write_bytes(b'{"state":"done"}')

            decode = json.loads

            def replace_during_decode(data):
                os.replace(replacement, path)
                return decode(data)

            with patch("support.json.loads", side_effect=replace_during_decode) as probe:
                self.assertEqual(read_runtime_record(path), {"state": "active"})
                probe.assert_called_once()
            self.assertEqual(read_runtime_record(path), {"state": "done"})


class StagedCoreTests(unittest.TestCase):
    def test_requires_one_pair_and_ignores_the_packaged_dependency(self):
        with tempfile.TemporaryDirectory() as folder:
            session = Path(folder)
            root = session / "portable"
            dependencies = root / "Dependencies"
            dependencies.mkdir(parents=True)
            name = "MesenCore.dll"
            (dependencies / name).touch()
            (root / "Mesen.dll").touch()
            with self.assertRaises(ValueError):
                staged_core(session, name)
            (root / name).touch()
            self.assertEqual(staged_core(session, name), root / name)
            (dependencies / "Mesen.dll").touch()
            with self.assertRaises(ValueError):
                staged_core(session, name)


class ControllerCloseTests(unittest.TestCase):
    def test_normal_exit_closes_both_pipes(self):
        # An interpreter with an empty stdin exits without a protocol exchange.
        client = McpProcess(Path(sys.executable), dict(os.environ))
        client.close()
        self.assertFalse(client.reader.is_alive())
        self.assertTrue(client.process.stdout.closed)
        self.assertTrue(client.process.stderr.closed)

    def test_reader_owns_stdout_even_after_a_timeout(self):
        client = McpProcess.__new__(McpProcess)
        client.reader = Mock()
        client.reader.is_alive.return_value = True
        client.process = Mock(returncode=0, stdin=io.StringIO(), stderr=io.StringIO())
        client.stderr_log = None
        with self.assertRaisesRegex(RuntimeError, "stdout remained open"):
            client.close()
        client.reader.join.assert_called_once_with(timeout=2)
        client.process.stdout.close.assert_not_called()
        self.assertTrue(client.process.stderr.closed)


if __name__ == "__main__":
    unittest.main()
