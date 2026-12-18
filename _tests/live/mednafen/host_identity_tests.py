"""Check that phases share only the selected file roots."""

from pathlib import Path
import os
import unittest
from unittest.mock import patch

from host_identity import host_environment


class HostEnvironmentTests(unittest.TestCase):
    def test_optional_file_roots_are_independent(self):
        folder = Path("private-case")
        with patch.dict(os.environ, {}, clear=True):
            plain = host_environment(None)
            self.assertNotIn("EMUCAP_EXPORT_ROOT", plain)
            self.assertNotIn("EMUCAP_MEMORY_IMPORT_ROOT", plain)
            env = host_environment(None, import_root=folder, export_root=folder / "out")
            self.assertEqual(env["EMUCAP_MEMORY_IMPORT_ROOT"], str(folder.absolute()))
            self.assertEqual(env["EMUCAP_EXPORT_ROOT"], str(folder.absolute() / "out"))

    def test_operator_policy_takes_precedence(self):
        original = {"EMUCAP_MEMORY_IMPORT_ROOT": "input", "EMUCAP_EXPORT_ROOT": "output"}
        with patch.dict(os.environ, original, clear=True):
            env = host_environment(None, import_root=Path("case"), export_root=Path("case"))
            self.assertEqual(env, original)


if __name__ == "__main__":
    unittest.main()
