"""Closing a controller must not wait on a child that retained its output pipe."""

import io
import os
from pathlib import Path
import sys
import unittest
from unittest.mock import Mock

from support import McpProcess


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
