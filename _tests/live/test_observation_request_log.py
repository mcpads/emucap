"""The shared witness preserves responses without accumulating session history."""
import gc
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch
import weakref

from observation_speed import Witness


class Response(dict):
    pass


class RequestLogTests(unittest.TestCase):
    def test_appends_complete_success_and_failure_records_and_keeps_only_timing(self):
        with tempfile.TemporaryDirectory() as directory, patch('observation_speed.McpProcess') as process:
            out = Path(directory)
            prior = b'{"prior":true}\n'
            (out/'requests.jsonl').write_bytes(prior)
            witness = Witness(out, {})
            refs = []
            def reply(*args, **kwargs):
                response = Response(result={'structuredContent': {'hex':'ab'*8192},
                                            'isError': len(refs) % 2 == 1})
                refs.append(weakref.ref(response))
                return response
            process.return_value.request.side_effect = reply
            witness.revision = 'cached'
            for i in range(100):
                content, failed = witness.call_result('load_state', {'index':i})
                self.assertEqual(failed, i % 2 == 1)
                self.assertEqual(content, {'hex':'ab'*8192})
                self.assertGreaterEqual(witness.seconds(), 0)
                if failed:
                    self.assertEqual(witness.revision, 'cached')
                else:
                    self.assertIsNone(witness.revision)
                witness.revision = 'cached'
            del content
            gc.collect()
            self.assertTrue(all(ref() is None for ref in refs))
            data = witness.log_path.read_bytes()
            self.assertTrue(data.startswith(prior))
            rows = [json.loads(line) for line in data.splitlines()[1:]]
            self.assertEqual(len(rows), 100)
            self.assertEqual([row['arguments']['index'] for row in rows], list(range(100)))
            self.assertTrue(all(row['response']['result']['structuredContent']['hex']=='ab'*8192 for row in rows))
            self.assertFalse((out/'requests.json').exists())

    def test_log_failure_is_not_reported_as_success(self):
        with tempfile.TemporaryDirectory() as directory, patch('observation_speed.McpProcess') as process:
            witness = Witness(Path(directory), {})
            process.return_value.request.return_value = {'result': {'structuredContent': {'saved':True}}}
            witness.log_path.mkdir()
            with self.assertRaises(OSError):
                witness.call_result('save_state')
            with self.assertRaises(RuntimeError):
                witness.seconds()


if __name__ == '__main__':
    unittest.main()
