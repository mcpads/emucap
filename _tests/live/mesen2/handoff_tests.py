"""Exercise cleanup when a managed handoff cannot reach the recipient."""

import importlib.util
import io
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch


def load_handoff():
    path = Path(__file__).with_name("runtime-handoff-test.py")
    spec = importlib.util.spec_from_file_location("handoff", path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class HandoffTests(unittest.TestCase):
    def run_until_failure(self, home, responses):
        module = load_handoff()
        origin = Mock()
        origin.process.poll.return_value = None
        origin.tool.side_effect = responses
        binary = str(Path(sys.executable).resolve())
        with (
            patch.object(module, "McpProcess", return_value=origin),
            patch.object(module, "require_current_build", return_value="abcdef0"),
            patch.object(module.tempfile, "mkdtemp", return_value=str(home)),
            patch.object(module.sys, "argv", ["handoff", binary, binary, "--mcp-binary", binary]),
            patch.object(module.sys, "stderr", new_callable=io.StringIO) as message,
            self.assertRaises((RuntimeError, TimeoutError)),
        ):
            module.main()
        origin.close.assert_called_once()
        return [call.args[0] for call in origin.tool.call_args_list], message.getvalue()

    def test_cleanup_after_refused_launch_plan(self):
        with tempfile.TemporaryDirectory() as outer:
            home = Path(outer) / "unused"
            home.mkdir()
            tools, _ = self.run_until_failure(home, [{}, {"ready_to_launch": False}])
            self.assertEqual(tools, ["bootstrap", "launch_plan"])
            self.assertFalse(home.exists())

    def test_retain_home_when_launch_reply_is_lost(self):
        plan = {"adapter": "mesen2", "ready_to_launch": True, "preferred_launcher": {"args": {}}}
        with tempfile.TemporaryDirectory() as outer:
            home = Path(outer) / "in-flight"
            home.mkdir()
            evidence = home / "evidence"
            evidence.write_bytes(b"pending")
            tools, message = self.run_until_failure(home, [{}, plan, TimeoutError()])
            self.assertEqual(tools, ["bootstrap", "launch_plan", "launch"])
            self.assertIn(str(home), message)
            self.assertEqual(evidence.read_bytes(), b"pending")


if __name__ == "__main__":
    unittest.main()
