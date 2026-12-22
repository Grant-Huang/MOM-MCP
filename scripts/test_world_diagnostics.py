"""Bound the paired listener's discovery envelope separately from business rows."""
import json
import unittest
from unittest.mock import patch

import world_diagnostics as diagnostics


class DiscoveryLimits(unittest.TestCase):
    def read(self, method, name, size):
        data = json.dumps({"result": {}}).encode()
        with patch.object(diagnostics, "HTTPConnection") as connection:
            response = connection.return_value.getresponse.return_value
            response.status = 200
            response.read.side_effect = lambda n: data.ljust(size)[:n]
            return diagnostics.request(1, "fixture", method, {"name": name})

    def test_full_card_and_boundaries(self):
        for size in (333958, 512 * 1024):
            self.assertEqual(self.read("tools/call", "world.describe", size), {})
        with self.assertRaises(diagnostics.ListenerError):
            self.read("tools/call", "world.describe", 512 * 1024 + 1)

    def test_other_calls_keep_original_limit(self):
        for method, name in (("tools/list", "world.describe"), ("tools/call", "world.observe")):
            self.assertEqual(self.read(method, name, 256 * 1024), {})
            with self.assertRaises(diagnostics.ListenerError):
                self.read(method, name, 256 * 1024 + 1)


if __name__ == "__main__":
    unittest.main()
