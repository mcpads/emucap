"""Mesen live-test paths, MCP results and controller lifetime."""

import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

from support import McpProcess, campaign_member_path, read_runtime_record, staged_core


class CampaignMemberTests(unittest.TestCase):
    def test_requires_a_descendant_of_the_output_directory(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            bundle = root / "run" / "split" / "capture"
            bundle.mkdir(parents=True)
            self.assertEqual(campaign_member_path(bundle, root / "run"), "split/capture")
            with self.assertRaises(ValueError):
                campaign_member_path(bundle, bundle)
            other = root / "run-again"
            other.mkdir()
            with self.assertRaises(ValueError):
                campaign_member_path(other, root / "run")

    @unittest.skipUnless(os.name == "nt", "Windows verbatim paths")
    def test_verbatim_member_of_ordinary_directory(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            bundle = root / "경로" / "capture"
            bundle.mkdir(parents=True)
            verbatim = Path('\\\\?\\' + str(bundle))
            self.assertTrue(verbatim.samefile(bundle))
            self.assertEqual(campaign_member_path(verbatim, root), "경로/capture")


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


class ControllerResultTests(unittest.TestCase):
    @staticmethod
    def decode(result):
        client = Mock()
        client.request.return_value = {"result": result}
        return McpProcess.tool(client, "disassemble", {})

    def test_legacy_text_arrays_and_structured_results(self):
        for rows in ([], [{"addr": "0x0400", "bytes": "E8 11"}]):
            blocks = [{"type": "text", "text": json.dumps(rows)}]
            self.assertEqual(self.decode({"content": blocks}), rows)
            self.assertEqual(self.decode({"structuredContent": rows}), rows)
            self.assertEqual(self.decode({"structuredContent": {}, "content": blocks}), {})

    def test_rejects_errors_and_unstructured_objects(self):
        text = [{"type": "text", "text": "[]"}]
        for result in (
            {"isError": True, "content": text},
            {"structuredContent": None, "content": text},
            {"content": [{"type": "text", "text": "{}"}]},
            {"content": [{"type": "text", "text": "[broken"}]},
            {"content": [{"type": "image", "text": "[]"}]},
        ):
            with self.subTest(result=result), self.assertRaises(RuntimeError):
                self.decode(result)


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
