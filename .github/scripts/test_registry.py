import unittest
from unittest.mock import patch

from audit_registry import check_crate, check_versions, index_path


class RegistryTests(unittest.TestCase):
    def test_sparse_layout(self):
        for name, path in [("A", "1/a"), ("ab", "2/ab"), ("xYz", "3/x/xyz"),
                           ("pin-project-lite", "pi/n-/pin-project-lite")]:
            self.assertEqual(index_path(name), path)

    def test_every_locked_version(self):
        locked = {"1": "a", "2": "b", "3": "c", "4": "d"}
        index = [dict(vers="1", cksum="a", yanked=False),
                 dict(vers="2", cksum="b", yanked=True),
                 dict(vers="3", cksum="wrong", yanked=False)]
        self.assertEqual(list(check_versions(locked, index)),
                         ["2 yanked", "3 checksum mismatch", "4 missing from registry"])

    @patch("audit_registry.time.sleep")
    @patch("audit_registry.urlopen", side_effect=TimeoutError("timeout"))
    def test_lookup_failure_blocks_release(self, fetch, sleep):
        self.assertIn("lookup failed", check_crate(("toml", {"1": "a"}))[0])
        self.assertEqual(fetch.call_count, 3)
