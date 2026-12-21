"""Mutations must leave the private fixture intact when preparation fails."""

from pathlib import Path
import tempfile
import unittest

from recording_copy import rewrite_member


class RecordingMutationTests(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.path = Path(scratch.name) / "segment.ndjson"
        self.path.write_bytes(b"original")
        self.path.chmod(0o600)

    def test_publish_on_success(self):
        mode = self.path.stat().st_mode
        with rewrite_member(self.path) as target, self.path.open("rb") as source:
            target.write(source.read() + b"-changed")
        self.assertEqual(self.path.read_bytes(), b"original-changed")
        self.assertEqual(self.path.stat().st_mode, mode)
        self.assertFalse(self.path.with_suffix(".tmp").exists())

    def test_exception_keeps_the_original(self):
        with self.assertRaisesRegex(ValueError, "abort"):
            with rewrite_member(self.path) as target:
                target.write(b"partial")
                raise ValueError("abort")
        self.assertEqual(self.path.read_bytes(), b"original")
        self.assertFalse(self.path.with_suffix(".tmp").exists())

    def test_temporary_collision_is_never_overwritten(self):
        other = self.path.with_suffix(".tmp")
        other.write_bytes(b"keep")
        with self.assertRaises(FileExistsError):
            with rewrite_member(self.path):
                self.fail("unexpected overwrite")
        self.assertEqual(other.read_bytes(), b"keep")
        self.assertEqual(self.path.read_bytes(), b"original")


if __name__ == "__main__":
    unittest.main()
