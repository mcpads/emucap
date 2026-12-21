"""An arbitrary Windows ephemeral port is not always usable by a MAME profile."""
import unittest
from unittest.mock import patch

from observation_speed import free_port


class ControlPortTests(unittest.TestCase):
    def select(self, ephemeral, busy=()):
        attempts = []
        held = set()

        class Socket:
            address = None

            def __enter__(self):
                return self

            def bind(self, address):
                host, port = address
                assert host == '127.0.0.1'
                port = port or ephemeral
                attempts.append(port)
                if port in busy:
                    raise OSError('in use')
                assert 0 < port <= 65535 and port not in held
                self.address = (host, port)
                held.add(port)

            def getsockname(self):
                return self.address

            def __exit__(self, *args):
                if self.address:
                    held.remove(self.address[1])

        self.addCleanup(self.assertFalse, held)
        self.attempts = attempts
        with patch('observation_speed.socket.socket', Socket), \
             patch('observation_speed.secrets.randbelow', return_value=100):
            return free_port()

    def test_highest_valid_port(self):
        self.assertEqual(self.select(64535), 64535)
        self.assertEqual(self.attempts, [64535, 65535])

    def test_ephemeral_overflow(self):
        for port in (64536, 64775, 65535):
            with self.subTest(port=port):
                self.assertEqual(self.select(port), 20100)
                self.assertEqual(self.attempts, [port, 20100, 21100])

    def test_busy_companion(self):
        self.assertEqual(self.select(49800, {50800}), 20100)
        self.assertEqual(self.attempts, [49800, 50800, 20100, 21100])

    def test_retry_bound(self):
        with self.assertRaisesRegex(RuntimeError, 'port pair'):
            self.select(65535, {20100})
        self.assertEqual(len(self.attempts), 128)


if __name__ == '__main__':
    unittest.main()
