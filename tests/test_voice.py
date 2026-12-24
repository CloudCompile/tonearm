"""Voice-control intent mapping (#187) — hermetic tests.

Covers the pure parser, the resolver against the mock musickit surface,
and the HTTP route through the real app in mock mode.
"""
import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

from tonearm import voice


class TestParse(unittest.TestCase):
    def test_transport_verbs(self):
        self.assertEqual(voice.parse("pause"),
                         {"intent": "transport", "command": "pause"})
        self.assertEqual(voice.parse("Next!"),
                         {"intent": "transport", "command": "next"})
        self.assertEqual(voice.parse("go back"),
                         {"intent": "transport", "command": "previous"})
        self.assertEqual(voice.parse("resume"),
                         {"intent": "transport", "command": "play"})

    def test_play_query(self):
        out = voice.parse("play some ISOxo")
        self.assertEqual(out["intent"], "play_query")
        self.assertEqual(out["query"], "isoxo")
        self.assertEqual(out["type"], "songs")
        self.assertIsNone(out["artist"])

    def test_play_query_with_type_and_artist(self):
        out = voice.parse("play the album Glass Arcade by Mock Artist 1")
        self.assertEqual(out["intent"], "play_query")
        self.assertEqual(out["type"], "albums")
        self.assertEqual(out["query"], "glass arcade")
        self.assertEqual(out["artist"], "mock artist 1")

    def test_playlist_type(self):
        out = voice.parse("play the playlist Mock Favorites")
        self.assertEqual(out["type"], "playlists")
        self.assertEqual(out["query"], "mock favorites")

    def test_shuffle_repeat_volume(self):
        self.assertEqual(voice.parse("shuffle"),
                         {"intent": "shuffle", "mode": "on"})
        self.assertEqual(voice.parse("shuffle off"),
                         {"intent": "shuffle", "mode": "off"})
        self.assertEqual(voice.parse("repeat one"),
                         {"intent": "repeat", "mode": 1})
        self.assertEqual(voice.parse("repeat off"),
                         {"intent": "repeat", "mode": 0})
        self.assertEqual(voice.parse("set volume to 40%"),
                         {"intent": "volume", "value": 0.4})

    def test_unmatched(self):
        self.assertEqual(voice.parse("what is the weather"),
                         {"intent": "unmatched", "text": "what is the weather"})
        self.assertEqual(voice.parse(""), {"intent": "unmatched", "text": ""})


class TestResolveMock(unittest.TestCase):
    """Resolver against the mock musickit surface (installed by the route
    harness; install here directly so this file stands alone)."""

    @classmethod
    def setUpClass(cls):
        from tonearm.config import config
        cls._mock_flag = config.mock_enabled
        config.mock_enabled = True
        import tonearm.musickit as mk
        from tonearm.mock import install
        cls._saved = dict(mk.__dict__)
        cls.mock = install(mk)
        cls.mk = mk

    @classmethod
    def tearDownClass(cls):
        from tonearm.config import config
        config.mock_enabled = cls._mock_flag
        cls.mk.__dict__.clear()
        cls.mk.__dict__.update(cls._saved)

    def test_dry_run_does_not_touch_playback(self):
        before = self.mock.now_playing()
        out = voice.resolve("play some Mock Artist 1", execute=False)
        self.assertEqual(out["intent"], "play_query")
        self.assertFalse(out["executed"])
        self.assertEqual(out["action"]["type"], "play_song")
        self.assertEqual(self.mock.now_playing(), before)

    def test_play_song_executes(self):
        out = voice.resolve("play some Mock Artist 2")
        self.assertTrue(out["executed"])
        self.assertEqual(out["action"]["type"], "play_song")
        self.assertIn("Mock Artist 2", self.mock.now_playing()["artist"])

    def test_play_album_executes_collection(self):
        out = voice.resolve("play the album Synth Sessions")
        self.assertTrue(out["executed"])
        self.assertEqual(out["action"]["type"], "play_collection")
        self.assertEqual(out["action"]["kind"], "album")

    def test_play_playlist_executes_collection(self):
        out = voice.resolve("play the playlist Mock Favorites")
        self.assertTrue(out["executed"])
        self.assertEqual(out["action"]["type"], "play_collection")
        self.assertEqual(out["action"]["kind"], "playlist")

    def test_transport_executes(self):
        out = voice.resolve("pause")
        self.assertTrue(out["executed"])
        self.assertFalse(self.mock.now_playing()["isPlaying"])
        voice.resolve("play")
        self.assertTrue(self.mock.now_playing()["isPlaying"])

    def test_volume_and_shuffle(self):
        out = voice.resolve("set volume to 25%")
        self.assertTrue(out["executed"])
        self.assertAlmostEqual(self.mock.playback_property("volume"), 0.25)
        out = voice.resolve("shuffle off")
        self.assertTrue(out["executed"])
        self.assertEqual(self.mock.playback_property("shuffle"), "off")

    def test_no_match_is_reported_not_guessed(self):
        out = voice.resolve("play some zzzz nonexistent zzzz")
        self.assertFalse(out["executed"])
        self.assertIsNone(out["action"])
        self.assertIn("no songs matched", out["error"])

    def test_unmatched(self):
        out = voice.resolve("what is the weather")
        self.assertEqual(out["intent"], "unmatched")
        self.assertFalse(out["executed"])
        self.assertIsNotNone(out["error"])

    def test_malformed_row_without_id_is_reported(self):
        from unittest import mock
        with mock.patch.object(voice, "_search",
                               return_value={"songs": [{"name": "No Id"}]}):
            out = voice.resolve("play some No Id")
        self.assertFalse(out["executed"])
        self.assertIsNone(out["action"])
        self.assertIn("no id", out["error"])


class TestVoiceRoute(unittest.TestCase):
    """HTTP route through the real app in mock mode (no server socket)."""

    @classmethod
    def setUpClass(cls):
        os.environ["TONEARM_MOCK"] = "1"
        os.environ["TONEARM_AUTO_CHROME"] = "0"
        os.environ["TONEARM_STORE"] = "0"
        os.environ["TONEARM_WEBHOOKS"] = "0"
        from tonearm.config import config
        cls._flags = (config.mock_enabled, config.auto_chrome,
                      config.store_enabled, config.webhooks_enabled,
                      config.api_key)
        config.mock_enabled = True
        config.auto_chrome = False
        config.store_enabled = False
        config.webhooks_enabled = False
        config.api_key = ""
        import tonearm.musickit as mk
        from tonearm.mock import install
        cls._saved = dict(mk.__dict__)
        cls.mock = install(mk)
        from fastapi.testclient import TestClient
        from tonearm.main import app
        cls.client = TestClient(app)

    @classmethod
    def tearDownClass(cls):
        from tonearm.config import config
        (config.mock_enabled, config.auto_chrome, config.store_enabled,
         config.webhooks_enabled, config.api_key) = cls._flags
        import tonearm.musickit as mk
        mk.__dict__.clear()
        mk.__dict__.update(cls._saved)

    def test_command_route(self):
        r = self.client.post("/api/voice/command",
                             json={"text": "play some Mock Artist 3"})
        self.assertEqual(r.status_code, 200, r.text)
        body = r.json()
        self.assertEqual(body["intent"], "play_query")
        self.assertTrue(body["executed"])
        self.assertEqual(body["action"]["type"], "play_song")

    def test_dry_run_route(self):
        r = self.client.post("/api/voice/command",
                             json={"text": "next", "execute": False})
        self.assertEqual(r.status_code, 200, r.text)
        self.assertFalse(r.json()["executed"])

    def test_empty_text_400(self):
        r = self.client.post("/api/voice/command", json={"text": "  "})
        self.assertEqual(r.status_code, 400)


if __name__ == "__main__":
    unittest.main(verbosity=2)
