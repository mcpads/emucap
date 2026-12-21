"""Blank frames remain a failed check, with the same evidence as a visible scene."""
from contextlib import redirect_stdout
import io
import json
from pathlib import Path
import tempfile
import unittest

from capture import publish_result


class CaptureResultTests(unittest.TestCase):
    def test_different_solid_colors_still_fail_and_retain_frame_boundaries(self):
        images = [{'extrema': [[value, value]] * 3, 'frame_before': frame, 'frame_after': frame + 4}
                  for value, frame in zip((0, 127, 255), (620, 624, 628))]
        with tempfile.TemporaryDirectory() as directory:
            out = Path(directory)
            with self.assertRaisesRegex(AssertionError, 'fixture scene is uniform'):
                publish_result(out, 'frozen_advancing', images)
            self.assertEqual(json.loads((out / 'result.json').read_text()), {
                'passed': False, 'reason': 'uniform_scene', 'capture_mode': 'frozen_advancing',
                'images': images,
            })

    def test_one_visible_channel_in_one_frame_preserves_success_shape(self):
        images = [{'extrema': [[0, 0], [0, value], [0, 0]]} for value in (0, 1, 0)]
        with tempfile.TemporaryDirectory() as directory:
            out = Path(directory)
            with redirect_stdout(io.StringIO()) as log:
                publish_result(out, 'running', images)
            result = json.loads((out / 'result.json').read_text())
            self.assertEqual(result, {'passed': True, 'capture_mode': 'running', 'images': images})
            self.assertEqual(json.loads(log.getvalue()), result)


if __name__ == '__main__':
    unittest.main()
