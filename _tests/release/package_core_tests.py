import os
from pathlib import Path
import shutil
import tempfile
import unittest
from unittest.mock import patch

from package_core import check_registration


class RegistrationTests(unittest.TestCase):
    def test_real_script_preserves_unicode_and_uses_only_the_packaged_servers(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "확인 'cost $5' & release"
            tools = root / "tools"
            tools.mkdir(parents=True)
            script = "register-codex-mcp." + ("ps1" if os.name == "nt" else "sh")
            shutil.copyfile(Path(__file__).resolve().parents[2] / "tools" / script, tools / script)
            bindir = root / "target/release"
            bindir.mkdir(parents=True)
            for name in ("emucap-mcp", "emucap-track-mcp"):
                binary = bindir / (name + (".exe" if os.name == "nt" else ""))
                binary.touch(mode=0o700)
            env = dict(os.environ, EMUCAP_EXPORT_ROOT=tmp, EMUCAP_MEMORY_IMPORT_ROOT=tmp,
                       EMUCAP_REGISTER_DRY_RUN="0", CODEX_CLI=str(root / "missing"))
            check_registration(root, env)
            self.assertEqual(env["EMUCAP_EXPORT_ROOT"], tmp)
            self.assertEqual(env["EMUCAP_REGISTER_DRY_RUN"], "0")

    def test_wrong_binary_still_fails_identity_check(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bindir = root / "target/release"
            bindir.mkdir(parents=True)
            suffix = ".exe" if os.name == "nt" else ""
            wrong = root / ("emucap-mcp" + suffix)
            wrong.touch()
            (bindir / wrong.name).touch()
            output = f"emucap -> {wrong}\nemucap-track -> {wrong}"
            with patch("package_core.run", return_value=output), self.assertRaises(AssertionError):
                check_registration(root, os.environ)


if __name__ == "__main__":
    unittest.main()
