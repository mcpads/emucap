import hashlib
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import xemu_producer as producer  # noqa: E402


class ProducerTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.out = self.root / 'out'
        self.out.mkdir()
        self.bins = self.root / 'target/release'
        self.bins.mkdir(parents=True)
        self.names = ('emucap', 'emucap-mcp', 'emucap-broker', 'emucap-xemu-bridge')
        self.digests = {name: hashlib.sha256(name.encode()).hexdigest() for name in self.names}
        self.manifest = self.root / 'CORE-BUILD.json'
        self.revision = '7' * 40

    def install(self, suffix):
        for name in self.names:
            (self.bins / (name + suffix)).write_bytes(name.encode())
        self.manifest.write_text(json.dumps({
            'source_revision': self.revision,
            'binaries': {name + suffix: digest for name, digest in self.digests.items()}}))

    def test_windows_install_receipt_binds_exe_files_without_git(self):
        self.install('.exe')
        with patch.object(producer, 'core_binary', lambda folder, name: folder / (name + '.exe')), \
                patch.object(producer.subprocess, 'check_output', side_effect=AssertionError):
            self.assertEqual(producer.identify(self.root, self.out, include_diff=True),
                             (self.revision, self.digests))
        self.assertEqual((self.out / self.manifest.name).read_bytes(), self.manifest.read_bytes())
        self.assertFalse((self.out / 'source.diff').exists())

    def test_mismatched_core_cannot_issue_a_package_receipt(self):
        self.install('')
        (self.bins / 'emucap-mcp').write_bytes(b'changed')
        with patch.object(producer, 'core_binary', lambda folder, name: folder / name), \
                self.assertRaisesRegex(ValueError, 'digest mismatch for emucap-mcp'):
            producer.identify(self.root, self.out)
        self.assertFalse((self.out / self.manifest.name).exists())

    def test_checkout_keeps_git_revision_and_source_diff(self):
        self.install('')
        (self.root / '.git').touch()
        with patch.object(producer, 'core_binary', lambda folder, name: folder / name), \
                patch.object(producer.subprocess, 'check_output',
                             side_effect=['c' * 40 + '\n', b'diff contents']):
            revision, _ = producer.identify(self.root, self.out, include_diff=True)
        self.assertEqual(revision, 'c' * 40)
        self.assertEqual((self.out / 'source.diff').read_bytes(), b'diff contents')
        self.assertFalse((self.out / self.manifest.name).exists())
