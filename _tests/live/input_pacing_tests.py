import unittest
from pathlib import Path
from unittest.mock import Mock, patch

import input_pacing


class InputTimingTests(unittest.TestCase):
    def setUp(self):
        self.client = Mock()
        self.client.call.return_value = {'state': 'frozen'}
        self.session = input_pacing.Session(self.client, {})

    def origin(self):
        status = {'methods': ['instruction_snapshot_capture']}
        return input_pacing.Origin(self.client, Path('work'), status, 1, self.session)

    def test_repeated_saved_origins_use_fresh_paths_and_keys(self):
        with patch.object(input_pacing, 'state_call', return_value=({'status': 'completed'}, None)) as call:
            first = self.origin()
            second = self.origin()
            first.restore()
        self.assertEqual(first.kind(), 'saved_state')
        self.assertEqual(second.kind(), 'saved_state')
        self.assertNotEqual(first.path, second.path)
        saves = [c.args[3] for c in call.call_args_list if c.args[2] == 'save_state']
        self.assertNotEqual(saves[0]['snapshot_key'], saves[1]['snapshot_key'])
        self.assertEqual(call.call_args.args[2:], ('load_state', {'path': first.path}))

    def test_only_initial_unsupported_boundary_permits_power_on_fallback(self):
        error = {'error_code': 'unsafe_halt'}
        with patch.object(input_pacing, 'state_call', return_value=(None, error)):
            self.assertEqual(self.origin().kind(), 'relaunch_warmup')
        self.session = input_pacing.Session(self.client, {})
        with patch.object(input_pacing, 'state_call', side_effect=[({}, None), (None, error)]):
            self.origin()
            with self.assertRaisesRegex(AssertionError, 'unsafe_halt'):
                self.origin()

    def test_save_io_errors_never_fall_back_to_power_on(self):
        error = {'error': {'code': 'io_error', 'message': 'unexpected unsafe_halt'}}
        with patch.object(input_pacing, 'state_call', return_value=(None, error)):
            with self.assertRaisesRegex(AssertionError, 'io_error'):
                self.origin()

    def test_advertised_poll_boundary_is_preferred(self):
        status = {'input_poll_capability': {'step_method': 'step_input_polls'}}
        self.assertEqual(input_pacing.input_timing({}, status), ('input_polls', 1, 7))
        self.assertEqual(
            input_pacing.input_timing({'poll_press': 2, 'poll_after': 5}, status),
            ('input_polls', 2, 5),
        )

    def test_frames_remain_the_fallback(self):
        self.assertEqual(input_pacing.input_timing({}, {}), ('frames', 2, 30))
        self.assertEqual(
            input_pacing.input_timing({'press_frames': 4, 'after_frames': 9}, {}),
            ('frames', 4, 9),
        )


if __name__ == '__main__':
    unittest.main()
