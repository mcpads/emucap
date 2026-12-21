#!/usr/bin/env python3
"""Exercise the fallback for handheld CPUs waiting for an interrupt."""
import unittest
from unittest.mock import Mock, call

from state_roundtrip import prepare_regression, seek_handheld_instruction


def handheld(bus='gameboyMemory'):
    return {'memory_regions': [{'memory_type': bus, 'size': 0x10000}]}


def fetch(point, safe):
    return [
        {'id': point},
        {'status': 'interrupted', 'reason': 'breakpoint', 'breakpoint_id': point},
        {'events': [{'type': 'breakpoint_hit', 'kind': 'exec', 'breakpoint_id': point}]},
        {},
        {'status': 'completed', 'count': 1},
        {'halt_savestate_safe': safe},
    ]


class HandheldSaveTests(unittest.TestCase):
    def test_next_fetch_precedes_the_instruction_halt(self):
        for bus in ('gameboyMemory', 'gbaMemory'):
            with self.subTest(bus=bus):
                client = Mock(side_effect=fetch(17, False) + fetch(21, True))
                facts = {'instruction_steps_before_save': 3}
                seek_handheld_instruction(client, handheld(bus), facts)
                self.assertEqual(client.call_args_list, [
                    entry for point in (17, 21) for entry in (
                        call('set_breakpoint', dict(kind='exec', memory_type=bus,
                                                    start=0, end=0xffff, pause_on_hit=True)),
                        call('step', dict(unit='frames', count=2)),
                        call('poll_events'),
                        call('clear_breakpoint', {'id': point}),
                        call('step', dict(unit='instructions', count=1)),
                        call('status'))])
                self.assertEqual(facts, dict(instruction_steps_before_save=5,
                                             fetch_breaks_before_save=2, halt_savestate_safe=True))

    def test_only_the_witness_breakpoint_is_released_on_failure(self):
        for replies in (
            [{'status': 'completed'}],
            [{'status': 'interrupted', 'breakpoint_id': 99}],
            [fetch(17, True)[1], {'events': []}],
            [fetch(17, True)[1], fetch(99, True)[2]],
            [TimeoutError()],
        ):
            with self.subTest(replies=replies):
                client = Mock(side_effect=[{'id': 17}, *replies, {}])
                with self.assertRaises((AssertionError, TimeoutError)):
                    seek_handheld_instruction(client, handheld(), {})
                self.assertEqual(client.call_args_list[-1], call('clear_breakpoint', {'id': 17}))

    def test_idle_cpu_has_a_bounded_wait_and_requires_positive_confirmation(self):
        client = Mock(side_effect=sum((fetch(i, None) for i in (1, 2, 3)), []))
        with self.assertRaisesRegex(AssertionError, 'after three'):
            seek_handheld_instruction(client, handheld(), {})
        self.assertEqual(client.call_count, 18)

    def test_probe_rechecks_the_same_handheld_before_regression(self):
        status = dict(handheld('gbaMemory'), runtime_instance={'launch_id': 'our-launch'})
        client = Mock(side_effect=[dict(status, halt_savestate_safe=False), *fetch(3, True)])
        facts = {}
        prepare_regression(client, status, facts)
        self.assertEqual(facts, dict(instruction_steps_before_regression=1,
                                    fetch_breaks_before_regression=1, halt_savestate_safe=True))

    def test_never_advances_a_replacement_safe_or_unrelated_cpu(self):
        status = dict(handheld(), runtime_instance={'launch_id': 'one'})
        client = Mock(side_effect=[dict(status, halt_savestate_safe=True),
                                   dict(status, runtime_instance={'launch_id': 'two'},
                                        halt_savestate_safe=False)])
        prepare_regression(client, handheld('cpu'), {})
        prepare_regression(client, status, {})
        with self.assertRaises(AssertionError):
            prepare_regression(client, status, {})
        self.assertEqual(client.call_args_list, [call('status'), call('status')])

    def test_unknown_bus_is_never_armed(self):
        client = Mock()
        for data in ({}, handheld('cpu'), {'memory_regions': handheld()['memory_regions'] * 2}):
            with self.assertRaises(AssertionError):
                seek_handheld_instruction(client, data, {})
        client.assert_not_called()


if __name__ == '__main__':
    unittest.main()
