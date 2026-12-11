"""Regression tests for the 2026-12-11 security review.

Each class pins one finding so the fix cannot quietly regress:

* webhook egress guard (SSRF through the hook URL)
* party invite links built from config, never the request Host
* a removed party guest cannot rejoin with the same invite
* query-string API keys are redacted from the access log
* security headers on every response
* library resource validation on every handler
* no API key shipped in the repository
"""
import logging
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

from fastapi.testclient import TestClient      # noqa: E402
from fastapi import HTTPException              # noqa: E402

import tonearm.musickit as mk                  # noqa: E402
from tonearm import keys as keys_mod           # noqa: E402
from tonearm import webhooks                   # noqa: E402
from tonearm.config import config              # noqa: E402
from tonearm.mock import install as mock_install  # noqa: E402
from tonearm.routes import library             # noqa: E402


class TestWebhookEgress(unittest.TestCase):
    """F-001: the hook URL must not be able to reach the loopback, the LAN or
    the cloud metadata service."""

    def setUp(self):
        self._allow = config.webhook_allow_private
        config.webhook_allow_private = False
        self.addCleanup(setattr, config, "webhook_allow_private", self._allow)

    def test_internal_targets_are_refused(self):
        for url in ("http://127.0.0.1:9222/json/version",
                    "http://localhost:8188/health",
                    "http://169.254.169.254/latest/meta-data/",
                    "http://10.1.2.3:9200/_cluster/health",
                    "http://192.168.1.10/hook",
                    "http://100.64.0.7:3000/api",
                    "http://[::1]:8188/api"):
            with self.subTest(url=url):
                with self.assertRaises(ValueError):
                    webhooks._assert_public_target(url)

    def test_public_target_is_allowed(self):
        self.assertEqual(
            webhooks._assert_public_target("http://93.184.216.34/hook"),
            "http://93.184.216.34/hook")

    def test_lan_opt_in(self):
        config.webhook_allow_private = True
        self.assertEqual(
            webhooks._assert_public_target("http://192.168.1.10/hook"),
            "http://192.168.1.10/hook")

    def test_registry_refuses_to_store_an_internal_hook(self):
        from tonearm.webhooks import WebhookRegistry
        registry = WebhookRegistry(os.path.join(tempfile.mkdtemp(),
                                                "webhooks.json"))
        with self.assertRaises(ValueError):
            registry.add("http://127.0.0.1:9222/json/version")
        self.assertEqual(registry.count(), 0)


class TestKyQueryRedaction(unittest.TestCase):
    """F-003: a key that rides ?api_key= must not land in the access log."""

    def test_access_log_line_is_redacted(self):
        from tonearm.main import _RedactApiKey
        record = logging.LogRecord(
            "uvicorn.access", logging.INFO, __file__, 1,
            '%s - "%s %s HTTP/%s" %d',
            ("127.0.0.1:5000", "GET",
             "/api/stream?api_key=toneark_do_not_log_me&x=1", "1.1", 200),
            None)
        self.assertTrue(_RedactApiKey().filter(record))
        self.assertNotIn("do_not_log_me", record.getMessage())
        self.assertIn("api_key=[REDACTED]", record.getMessage())

    def test_non_string_args_survive(self):
        from tonearm.main import _RedactApiKey
        record = logging.LogRecord("uvicorn.access", logging.INFO, __file__, 1,
                                   "status %d", (200,), None)
        self.assertTrue(_RedactApiKey().filter(record))
        self.assertEqual(record.getMessage(), "status 200")


class TestLibraryResource(unittest.TestCase):
    """F-005: the path segment is interpolated upstream, so every handler
    validates it."""

    def test_traversal_rejected(self):
        for bad in ("../me", "..%2Fme", "songs/../..", "Songs", "stations"):
            with self.subTest(resource=bad):
                with self.assertRaises(HTTPException) as ctx:
                    library._resource(bad)
                self.assertEqual(ctx.exception.status_code, 404)

    def test_known_resource_passes(self):
        self.assertEqual(library._resource("songs"), "songs")


class SurfaceTest(unittest.TestCase):
    """Route-level checks: headers, invite links, guest revocation."""

    @classmethod
    def setUpClass(cls):
        cls._mock_was = config.mock_enabled
        cls._api_key = config.api_key
        cls._store_enabled = config.store_enabled
        cls._party_enabled = config.party_enabled
        cls._public_url = config.public_url
        cls._registry = keys_mod.registry
        config.mock_enabled = True
        mock_install(mk)
        config.api_key = ""
        config.public_url = ""
        keys_mod.registry = keys_mod.KeysRegistry(
            os.path.join(tempfile.mkdtemp(), "keys.json"))

        import tonearm.store as store_module
        from tonearm.store import Store
        from tonearm.routes import party as party_routes
        cls._store = store_module.store
        cls.test_store = Store(":memory:", enabled=True)
        store_module.store = cls.test_store
        party_routes.store = cls.test_store
        config.store_enabled = True
        config.party_enabled = True

        from tonearm.main import app
        cls.client = TestClient(app)
        cls.client.__enter__()

    @classmethod
    def tearDownClass(cls):
        cls.client.__exit__(None, None, None)
        import tonearm.store as store_module
        from tonearm.routes import party as party_routes
        store_module.store = cls._store
        party_routes.store = cls._store
        cls.test_store.close()
        keys_mod.registry = cls._registry
        config.mock_enabled = cls._mock_was
        config.api_key = cls._api_key
        config.store_enabled = cls._store_enabled
        config.party_enabled = cls._party_enabled
        config.public_url = cls._public_url

    def setUp(self):
        config.public_url = ""
        with self.test_store._lock:
            for table in ("party_votes", "party_suggestions", "party_guests",
                          "parties"):
                self.test_store._conn.execute(f"DELETE FROM {table}")
            self.test_store._conn.commit()

    # -- F-008: headers ---------------------------------------------------
    def test_html_surfaces_refuse_framing(self):
        # "/" is the PWA shell and only exists once web-dist is built;
        # the companion pages are always mounted.
        for path in ("/demo", "/bench", "/ledger"):
            with self.subTest(path=path):
                r = self.client.get(path)
                self.assertEqual(r.status_code, 200)
                self.assertEqual(r.headers.get("x-frame-options"), "DENY")
                self.assertIn("frame-ancestors 'none'",
                              r.headers.get("content-security-policy", ""))
                self.assertEqual(r.headers.get("x-content-type-options"),
                                 "nosniff")

    def test_json_errors_carry_nosniff(self):
        config.api_key = "k-test"
        try:
            r = self.client.get("/api/library/songs")
        finally:
            config.api_key = ""
        self.assertEqual(r.status_code, 401)
        self.assertEqual(r.headers.get("x-content-type-options"), "nosniff")
        self.assertEqual(r.headers.get("referrer-policy"), "no-referrer")

    # -- F-002: invite links ----------------------------------------------
    def test_invite_link_is_relative_without_a_public_url(self):
        r = self.client.post("/api/party", json={"name": "link check"})
        self.assertEqual(r.status_code, 200, r.text)
        body = r.json()
        self.assertTrue(body["invite_path"].startswith("/party/join?invite="))
        # no configured origin -> the path is echoed back, never a Host-derived
        # absolute URL
        self.assertEqual(body["invite_url"], body["invite_path"])

    def test_invite_link_ignores_a_foreign_host_header(self):
        r = self.client.post("/api/party", json={"name": "host check"},
                             headers={"Host": "evil.attacker.example"})
        self.assertEqual(r.status_code, 200, r.text)
        body = r.json()
        self.assertNotIn("evil.attacker.example", body["invite_path"])
        self.assertNotIn("evil.attacker.example", body["invite_url"])
        self.assertEqual(body["invite_url"], body["invite_path"])

    def test_invite_link_uses_the_configured_origin(self):
        config.public_url = "https://music.example.net"
        r = self.client.post("/api/party", json={"name": "origin check"},
                             headers={"Host": "evil.attacker.example"})
        self.assertEqual(r.status_code, 200, r.text)
        body = r.json()
        self.assertEqual(body["invite_url"],
                         "https://music.example.net" + body["invite_path"])

    # -- F-004: a kick sticks ---------------------------------------------
    def test_removed_guest_cannot_rejoin_with_the_old_invite(self):
        created = self.client.post("/api/party",
                                   json={"name": "kick check"}).json()
        party_id, invite = created["party_id"], created["invite"]
        joined = self.client.post("/api/party/join",
                                  json={"invite": invite, "name": "mallory"})
        self.assertEqual(joined.status_code, 200, joined.text)
        guest_key = joined.json()["party_key"]

        state = self.client.get(f"/api/party/{party_id}",
                                headers={"X-Party-Key": guest_key}).json()
        guest_id = next(g["id"] for g in state["guests"]
                        if g["name"] == "mallory")

        removed = self.client.delete(f"/api/party/{party_id}/guests/{guest_id}")
        self.assertEqual(removed.status_code, 200, removed.text)
        new_invite = removed.json()["invite"]
        self.assertNotEqual(new_invite, invite)

        replay = self.client.post("/api/party/join",
                                  json={"invite": invite, "name": "mallory"})
        self.assertEqual(replay.status_code, 404)

        fresh = self.client.post("/api/party/join",
                                 json={"invite": new_invite, "name": "jo"})
        self.assertEqual(fresh.status_code, 200, fresh.text)


class TestNoCommittedKeys(unittest.TestCase):
    """F-009: the repository must not ship a working API key."""

    def test_no_key_literals_in_the_tree(self):
        root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
        needle = "toneark_" + "A" * 24          # shape, never a real value
        pattern = needle[:9]
        skip_dirs = {".git", "node_modules", "web-dist", "__pycache__",
                     ".venv", "clients"}
        hits = []
        for base, dirs, files in os.walk(root):
            dirs[:] = [d for d in dirs if d not in skip_dirs]
            for name in files:
                if not name.endswith((".py", ".html", ".js", ".yaml", ".yml",
                                      ".md", ".ts", ".json")):
                    continue
                path = os.path.join(base, name)
                try:
                    with open(path, encoding="utf-8", errors="ignore") as f:
                        for lineno, line in enumerate(f, 1):
                            if pattern in line and "token_urlsafe" not in line:
                                hits.append(f"{os.path.relpath(path, root)}:{lineno}")
                except OSError:
                    continue
        self.assertEqual(hits, [], f"API key literals committed: {hits}")


if __name__ == "__main__":
    unittest.main()
