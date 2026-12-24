"""Jellyfin/Plex metadata bridge (#185) — hermetic tests.

A local fake HTTP server stands in for Jellyfin (JSON) and Plex (XML);
the store is a temp sqlite db; the routes are exercised through the real
app with TestClient.
"""
import http.server
import json
import os
import sys
import tempfile
import threading
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

from tonearm import bridge
from tonearm.store import Store


JELLYFIN_ITEMS = {
    "Items": [
        {"Id": "jf-1", "Name": "Signal", "Artists": ["Mock Artist 1"],
         "Album": "Synth Sessions", "Genres": ["Electronic", "Synthwave"],
         "RunTimeTicks": 1800000000, "Path": "/music/signal.flac"},
        {"Id": "jf-2", "Name": "Vapor", "Artists": ["Mock Artist 2"],
         "Album": "Plastic Fields", "Genres": ["Ambient"],
         "RunTimeTicks": 2000000000, "Path": "/music/vapor.flac"},
    ]
}

PLEX_SECTIONS = (
    '<MediaContainer>'
    '<Directory key="1" type="artist" title="Music"/>'
    '</MediaContainer>')
PLEX_TRACKS = (
    '<MediaContainer>'
    '<Track ratingKey="p-1" title="Signal" grandparentTitle="Mock Artist 1" '
    'parentTitle="Synth Sessions" duration="180000"/>'
    '</MediaContainer>')


class _Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def do_GET(self):
        if self.path.startswith("/Items"):
            body = json.dumps(JELLYFIN_ITEMS).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(body)
            return
        if self.path.startswith("/library/sections/1/all"):
            body = PLEX_TRACKS.encode()
            self.send_response(200)
            self.end_headers()
            self.wfile.write(body)
            return
        if self.path.startswith("/library/sections"):
            body = PLEX_SECTIONS.encode()
            self.send_response(200)
            self.end_headers()
            self.wfile.write(body)
            return
        self.send_response(404)
        self.end_headers()


class _PagedHandler(http.server.BaseHTTPRequestHandler):
    """Jellyfin that caps pages at 2 items and honors StartIndex."""
    ALL = [
        {"Id": "jf-1", "Name": "One", "Artists": ["A"], "Album": "X"},
        {"Id": "jf-2", "Name": "Two", "Artists": ["A"], "Album": "X"},
        {"Id": "jf-3", "Name": "Three", "Artists": ["A"], "Album": "X"},
    ]

    def log_message(self, *a):
        pass

    def do_GET(self):
        import urllib.parse
        q = urllib.parse.parse_qs(urllib.parse.urlsplit(self.path).query)
        start = int((q.get("StartIndex") or ["0"])[0])
        page = self.ALL[start:start + 2]
        body = json.dumps({"Items": page}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(body)


class TestBridgeFetch(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0),
                                                     _Handler)
        cls.port = cls.server.server_address[1]
        cls.thread = threading.Thread(target=cls.server.serve_forever,
                                      daemon=True)
        cls.thread.start()

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown()
        cls.server.server_close()

    def test_jellyfin_items(self):
        rows = bridge.jellyfin_items(f"http://127.0.0.1:{self.port}", "k")
        self.assertEqual(len(rows), 2)
        self.assertEqual(rows[0]["source"], "jellyfin")
        self.assertEqual(rows[0]["artist"], "Mock Artist 1")
        self.assertEqual(rows[0]["genres"], ["Electronic", "Synthwave"])
        self.assertEqual(rows[0]["duration_ms"], 180000)

    def test_plex_items(self):
        rows = bridge.plex_items(f"http://127.0.0.1:{self.port}", "t")
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["source"], "plex")
        self.assertEqual(rows[0]["title"], "Signal")
        self.assertEqual(rows[0]["artist"], "Mock Artist 1")
        self.assertEqual(rows[0]["duration_ms"], 180000)

    def test_jellyfin_paginates_capped_server(self):
        srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0),
                                              _PagedHandler)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        try:
            rows = bridge.jellyfin_items(
                f"http://127.0.0.1:{srv.server_address[1]}", "k",
                page_size=2)
        finally:
            srv.shutdown()
            srv.server_close()
        self.assertEqual([r["source_id"] for r in rows],
                         ["jf-1", "jf-2", "jf-3"])

    def test_plex_attr_boundary_and_entities(self):
        tag = ('<Track parentKey="9" key="1" title="Rock &amp; Roll" '
               'grandparentTitle="A &amp; B"/>')
        self.assertEqual(bridge._plex_attr(tag, "key"), "1")
        self.assertEqual(bridge._plex_attr(tag, "title"), "Rock & Roll")
        self.assertEqual(bridge._plex_attr(tag, "grandparentTitle"), "A & B")


class TestBridgeEnrich(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="tonearm-bridge-")
        self.store = Store(path=os.path.join(self.tmp, "t.db"), enabled=True)
        self.store.start()
        self.addCleanup(self.store.close)
        self.store.upsert_library_rows([
            {"library_id": "i.1", "catalog_id": "c.1", "name": "Signal",
             "artist": "Mock Artist 1", "album": "Synth Sessions",
             "duration_ms": 180000, "type": "library-songs",
             "attributes": {}},
            {"library_id": "i.2", "catalog_id": "c.2", "name": "Unknown",
             "artist": "Nobody", "album": "Nowhere",
             "duration_ms": 1000, "type": "library-songs",
             "attributes": {}},
        ])

    def test_enrich_matches_and_persists(self):
        rows = [{"source": "jellyfin", "source_id": "jf-1",
                 "title": "Signal", "artist": "Mock Artist 1",
                 "album": "Synth Sessions", "genres": ["Electronic"],
                 "duration_ms": 180000, "path": "/music/signal.flac",
                 "raw": {"Id": "jf-1"}}]
        report = bridge.enrich(self.store, rows=rows)
        self.assertEqual(report["matched"], 1)
        self.assertEqual(report["unmatched_count"], 1)
        self.assertEqual(report["unmatched"][0]["library_id"], "i.2")
        meta = self.store.track_metadata("i.1")
        self.assertEqual(meta["source"], "jellyfin")
        self.assertEqual(meta["genres"], ["Electronic"])
        self.assertEqual(meta["path"], "/music/signal.flac")
        self.assertEqual(self.store.track_metadata_count(), 1)
        joined = self.store.library_with_metadata()
        by_id = {r["library_id"]: r for r in joined}
        self.assertEqual(by_id["i.1"]["metadata"]["source"], "jellyfin")
        self.assertIsNone(by_id["i.2"]["metadata"])

    def test_enrich_album_title_fallback(self):
        self.store.upsert_library_rows([
            {"library_id": "i.3", "catalog_id": "c.3", "name": "Signal",
             "artist": "Various Artists", "album": "Synth Sessions",
             "duration_ms": 180000, "type": "library-songs",
             "attributes": {}},
        ])
        rows = [{"source": "jellyfin", "source_id": "jf-1",
                 "title": "Signal", "artist": "Mock Artist 1",
                 "album": "Synth Sessions", "genres": ["Electronic"],
                 "duration_ms": 180000, "path": "/music/signal.flac",
                 "raw": {}}]
        report = bridge.enrich(self.store, rows=rows)
        self.assertEqual(report["matched"], 2)
        self.assertEqual(self.store.track_metadata("i.3")["source"],
                         "jellyfin")

    def test_schema_v5_migrates(self):
        self.assertEqual(self.store._conn.execute(
            "SELECT value FROM _meta WHERE key='schema_version'"
        ).fetchone()[0], "5")


class TestBridgeRoutes(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0),
                                                     _Handler)
        cls.port = cls.server.server_address[1]
        threading.Thread(target=cls.server.serve_forever, daemon=True).start()
        os.environ["TONEARM_MOCK"] = "1"
        os.environ["TONEARM_AUTO_CHROME"] = "0"
        os.environ["TONEARM_WEBHOOKS"] = "0"
        from tonearm.config import config
        cls._flags = (config.mock_enabled, config.auto_chrome,
                      config.webhooks_enabled, config.api_key,
                      config.jellyfin_url, config.plex_url,
                      config.store_enabled)
        # NOTE: do not flip config.mock_enabled here — the app is already
        # imported and other modules (test_freeze) rely on the flag as set
        # by the environment; only the bridge knobs are touched.
        config.jellyfin_url = ""
        config.plex_url = ""
        from tonearm.store import store
        cls._store = store
        cls.tmp = tempfile.mkdtemp(prefix="tonearm-bridge-route-")
        store.enabled = True
        store.path = os.path.join(cls.tmp, "t.db")
        store.start()
        store.upsert_library_rows([
            {"library_id": "i.1", "catalog_id": "c.1", "name": "Signal",
             "artist": "Mock Artist 1", "album": "Synth Sessions",
             "duration_ms": 180000, "type": "library-songs",
             "attributes": {}},
        ])
        from fastapi.testclient import TestClient
        from tonearm.main import app
        cls.client = TestClient(app)

    @classmethod
    def tearDownClass(cls):
        from tonearm.config import config
        (config.mock_enabled, config.auto_chrome, config.webhooks_enabled,
         config.api_key, config.jellyfin_url, config.plex_url,
         config.store_enabled) = cls._flags
        cls._store.close()
        cls.server.shutdown()
        cls.server.server_close()

    def test_disabled_is_501(self):
        from tonearm.config import config
        config.jellyfin_url = config.plex_url = ""
        r = self.client.get("/api/bridge/status")
        self.assertEqual(r.status_code, 501)
        self.assertEqual(r.json()["error"]["code"], "bridge_disabled")

    def test_sync_and_status(self):
        from tonearm.config import config
        config.jellyfin_url = f"http://127.0.0.1:{self.port}"
        config.jellyfin_api_key = "k"
        r = self.client.post("/api/bridge/sync")
        self.assertEqual(r.status_code, 200, r.text)
        body = r.json()
        self.assertEqual(body["matched"], 1)
        self.assertEqual(body["sources"], ["jellyfin"])
        r = self.client.get("/api/bridge/status")
        self.assertEqual(r.status_code, 200, r.text)
        self.assertEqual(r.json()["enriched"], 1)
        r = self.client.get("/api/bridge/library")
        self.assertEqual(r.status_code, 200, r.text)
        items = r.json()["items"]
        self.assertEqual(items[0]["metadata"]["source"], "jellyfin")
        # a negative limit is clamped to 0, never "no limit" in sqlite
        r = self.client.get("/api/bridge/library?limit=-1")
        self.assertEqual(r.status_code, 200, r.text)
        self.assertEqual(r.json()["items"], [])
        config.jellyfin_url = ""


if __name__ == "__main__":
    unittest.main(verbosity=2)
