"""The break-ui fixture sets (dev-only, mock mode only)."""
import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

from tonearm import devfixtures
from tonearm.store import Store


class TestDevFixtures(unittest.TestCase):
    def setUp(self):
        self.store = Store(":memory:", enabled=True)
        self.store.start()
        self.addCleanup(self.store.close)

    def test_every_set_seeds_within_the_api_limits(self):
        for which in devfixtures.FIXTURE_SETS:
            with self.subTest(set=which):
                summary = devfixtures.seed(self.store, which, "k-test")
                state = self.store.party_public_state(devfixtures.PARTY_ID, "")
                self.assertIsNotNone(state)
                self.assertLessEqual(len(state["guests"]), 21)      # host + 20
                self.assertLessEqual(len(state["suggestions"]), 100)
                self.assertEqual(summary["guests"], len(state["guests"]))
                for guest in state["guests"]:
                    self.assertLessEqual(len(guest["name"]), 40)
                self.assertLessEqual(len(state["name"]), 80)

    def test_worst_set_carries_the_hard_cases(self):
        devfixtures.seed(self.store, "worst", "k-test")
        state = self.store.party_public_state(devfixtures.PARTY_ID, "")
        titles = [s["title"] for s in state["suggestions"]]
        artists = [s["artist"] or "" for s in state["suggestions"]]
        votes = [s["votes"] for s in state["suggestions"]]
        self.assertTrue(any(len(t) > 100 for t in titles), "long title missing")
        self.assertTrue(any("<script>" in t for t in titles), "escaping case missing")
        self.assertTrue(any(not a for a in artists), "missing-artist case missing")
        self.assertTrue(any(art is None for art in
                            [s["artwork"] for s in state["suggestions"]]))
        self.assertGreaterEqual(max(votes), len(state["guests"]))

    def test_seeding_twice_replaces_instead_of_accumulating(self):
        devfixtures.seed(self.store, "worst", "k-test")
        devfixtures.seed(self.store, "one", "k-test")
        state = self.store.party_public_state(devfixtures.PARTY_ID, "")
        self.assertEqual(len(state["guests"]), 1)
        self.assertEqual(len(state["suggestions"]), 1)

    def test_unknown_set_is_rejected(self):
        with self.assertRaises(ValueError):
            devfixtures.seed(self.store, "nope", "k-test")


if __name__ == "__main__":
    unittest.main()
