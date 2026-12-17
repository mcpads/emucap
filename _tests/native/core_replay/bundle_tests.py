"""Exercise the artifact selection boundary without compiling or executing guest code."""

import contextlib
import hashlib
import io
import json
import tarfile
import tempfile
import unittest
from pathlib import Path

import bundle


class ReplayBundle(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory(prefix="emucap-x64.", dir="/tmp")
        self.addCleanup(scratch.cleanup)
        self.job = Path(scratch.name)
        self.revision = "a" * 40
        src = self.job / "src"
        for name in bundle.FIXTURES:
            dest = src / name
            dest.parent.mkdir(exist_ok=True, parents=True)
            dest.write_text("fixture")
        (src / "Cargo.toml").write_text(
            '[lib]\nname="emucap"\n[[bin]]\nname="emucap"\n'
        )
        (src / "unrelated").write_text("exclude me")
        out = self.job / "target" / bundle.TARGET / "release"
        out.mkdir(parents=True)
        (out / "emucap_build_hash").write_text(self.revision)
        self.records = [
            {
                "reason": "build-script-executed",
                "package_id": "path+file:///tmp/src#emucap@1",
                "out_dir": str(out),
            }
        ]
        for kind, name, test in [
            ("lib", "emucap", True),
            ("bin", "emucap", True),
            *(("bin", name, False) for name in bundle.HELPERS),
        ]:
            exe = out / (f"test-{kind}" if test else name)
            exe.write_bytes(b"\x7fELF\x02\x01" + bytes(12) + b"\x3e\x00")
            self.records.append(
                {
                    "reason": "compiler-artifact",
                    "profile": {"test": test},
                    "target": {"kind": [kind], "name": name},
                    "executable": str(exe),
                }
            )
        self.records.append({"reason": "build-finished", "success": True})

    def make(self):
        report = self.job / f"{bundle.TARGET}.jsonl"
        report.write_text("\n".join(map(json.dumps, self.records)))
        with contextlib.redirect_stdout(io.StringIO()):
            bundle.bundle(self.job, self.revision)

    def test_only_selected_files_and_complete_hashes(self):
        self.make()
        with tarfile.open(self.job / "linux.tar.gz") as archive:
            data = {
                item.name.split("/", 1)[1]: archive.extractfile(item).read()
                for item in archive
            }
        self.assertNotIn("unrelated", data)
        self.assertEqual(len(data["tests.list"].splitlines()), 2)
        self.assertEqual(data["revision"].decode().strip(), self.revision)
        checks = data.pop("SHA256SUMS").decode().splitlines()
        self.assertEqual(
            checks,
            [
                f"{hashlib.sha256(content).hexdigest()}  {name}"
                for name, content in sorted(data.items())
            ],
        )

    def test_stale_build(self):
        self.revision = "b" * 40
        with self.assertRaisesRegex(ValueError, "stale build"):
            self.make()

    def test_missing_target(self):
        self.records.pop(2)
        with self.assertRaisesRegex(ValueError, "mismatched tests"):
            self.make()

    def test_wrong_cpu(self):
        Path(self.records[1]["executable"]).write_bytes(
            b"\x7fELF\x02\x01" + bytes(12) + b"\xb7\x00"
        )
        with self.assertRaisesRegex(ValueError, "x86-64"):
            self.make()

    def test_external_executable(self):
        self.records[1]["executable"] = str(self.job / "src/unrelated")
        with self.assertRaisesRegex(ValueError, "outside"):
            self.make()


if __name__ == "__main__":
    unittest.main()
