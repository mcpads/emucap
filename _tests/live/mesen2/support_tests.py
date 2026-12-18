"""Closing a controller must not wait on a child that retained its output pipe."""

import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

from support import McpProcess, read_runtime_record


class PublishedRecordTests(unittest.TestCase):
    def test_accepts_only_complete_records(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "link.json"
            path.write_bytes(b'{"state":"active"}')
            self.assertEqual(read_runtime_record(path), {"state": "active"})
            path.write_bytes(b'{"state":')
            with self.assertRaises(json.JSONDecodeError):
                read_runtime_record(path)

    def test_observer_does_not_block_atomic_replacement(self):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "link.json"
            path.write_bytes(b'{"state":"active"}')
            replacement = path.with_suffix(".tmp")
            replacement.write_bytes(b'{"state":"done"}')

            def read_during_replace(stream):
                os.replace(replacement, path)
                return json.loads(stream.read())

            with patch("support.json.load", side_effect=read_during_replace) as probe:
                self.assertEqual(read_runtime_record(path), {"state": "active"})
                probe.assert_called_once()
            self.assertEqual(read_runtime_record(path), {"state": "done"})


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
