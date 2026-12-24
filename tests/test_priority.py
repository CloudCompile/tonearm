"""CDP eval priorities (#188) — hermetic tests for the priority lock and
the priority plumbing through musickit / background walks.

The rule under test: playback evals are never stuck behind a background
library walk or a user read when the single CDP socket is contended.
"""
import os
import sys
import threading
import time
import unittest
from unittest import mock

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

from tonearm.browser import (Browser, BrowserError, PriorityLock,
                             PRIORITY_BACKGROUND, PRIORITY_PLAYBACK,
                             PRIORITY_USER, priority_name)
from tonearm import musickit as mk


class TestPriorityLock(unittest.TestCase):
    def test_reentrant_same_thread(self):
        lock = PriorityLock()
        self.assertTrue(lock.acquire(timeout=1, priority=PRIORITY_USER))
        self.assertTrue(lock.acquire(timeout=1, priority=PRIORITY_PLAYBACK))
        lock.release()
        # still owned by this thread (depth 1)
        self.assertTrue(lock.acquire(timeout=1, priority=PRIORITY_USER))
        lock.release()
        lock.release()
        self.assertTrue(lock.acquire(timeout=0.1, priority=PRIORITY_USER))
        lock.release()

    def test_playback_beats_background_and_user(self):
        lock = PriorityLock()
        lock.acquire()                       # held by the test thread
        order = []
        started = threading.Event()

        def waiter(name, prio):
            started.set()
            lock.acquire(priority=prio)
            order.append(name)
            lock.release()

        threads = [
            threading.Thread(target=waiter, args=("background", PRIORITY_BACKGROUND)),
            threading.Thread(target=waiter, args=("user", PRIORITY_USER)),
            threading.Thread(target=waiter, args=("playback", PRIORITY_PLAYBACK)),
        ]
        for t in threads:
            t.start()
        # let all three queue up while the lock is held
        deadline = time.time() + 2
        while len(lock._waiters) < 3 and time.time() < deadline:
            time.sleep(0.005)
        self.assertEqual(len(lock._waiters), 3)
        lock.release()
        for t in threads:
            t.join(2)
        self.assertEqual(order, ["playback", "user", "background"])

    def test_fifo_within_same_priority(self):
        lock = PriorityLock()
        lock.acquire()
        order = []

        def waiter(name):
            lock.acquire(priority=PRIORITY_USER)
            order.append(name)
            lock.release()

        threads = []
        for name in ("a", "b", "c"):
            t = threading.Thread(target=waiter, args=(name,))
            t.start()
            threads.append(t)
            deadline = time.time() + 2
            while len(lock._waiters) < len(threads) and time.time() < deadline:
                time.sleep(0.005)
        lock.release()
        for t in threads:
            t.join(2)
        self.assertEqual(order, ["a", "b", "c"])

    def test_timed_out_waiter_is_removed(self):
        lock = PriorityLock()
        lock.acquire()
        result = []

        def waiter():
            result.append(lock.acquire(timeout=0.05,
                                       priority=PRIORITY_PLAYBACK))

        t = threading.Thread(target=waiter)
        t.start()
        t.join(2)
        self.assertEqual(result, [False])
        self.assertEqual(lock._waiters, [])
        lock.release()

    def test_priority_names(self):
        self.assertEqual(priority_name(PRIORITY_PLAYBACK), "playback")
        self.assertEqual(priority_name(PRIORITY_USER), "user")
        self.assertEqual(priority_name(PRIORITY_BACKGROUND), "background")


class TestBrowserPriority(unittest.TestCase):
    def _browser(self):
        b = Browser.__new__(Browser)          # no watchdog thread
        b._lock = PriorityLock()
        b._ws = object()
        b._n = 0
        b._target_id = None
        b._watchdog_armed = threading.Event()
        b._wd_lock = threading.Lock()
        b._wd = {"running": False, "last_ping_ts": None, "last_ok": None,
                 "consecutive_failures": 0, "recycles": 0, "last_action": ""}
        b._recent_lock = threading.Lock()
        from collections import deque
        b._recent = deque(maxlen=50)
        return b

    def test_eval_passes_priority_to_call(self):
        b = self._browser()
        seen = {}

        def fake_call(method, **kw):
            seen.update(kw)
            return {"result": {"value": 2}}

        with mock.patch.object(b, "call", side_effect=fake_call):
            self.assertEqual(b.eval("(() => 2)()", priority=PRIORITY_PLAYBACK), 2)
        self.assertEqual(seen["priority"], PRIORITY_PLAYBACK)

    def test_call_records_priority_in_recent_calls(self):
        b = self._browser()
        with mock.patch.object(b, "_raw_call_inner", return_value={}):
            b.call("Runtime.evaluate", expression="x()",
                   priority=PRIORITY_BACKGROUND)
        self.assertEqual(b.recent_calls()[-1]["priority"], "background")

    def test_playback_eval_served_before_queued_background(self):
        b = self._browser()
        b._lock.acquire()                     # simulate an in-flight eval
        order = []

        def run(name, prio):
            with mock.patch.object(b, "_raw_call_inner", return_value={}):
                b.call("Runtime.evaluate", expression=f"{name}()",
                       priority=prio)
            order.append(name)

        threads = [
            threading.Thread(target=run, args=("walk", PRIORITY_BACKGROUND)),
            threading.Thread(target=run, args=("play", PRIORITY_PLAYBACK)),
        ]
        for t in threads:
            t.start()
        deadline = time.time() + 2
        while len(b._lock._waiters) < 2 and time.time() < deadline:
            time.sleep(0.005)
        b._lock.release()
        for t in threads:
            t.join(2)
        self.assertEqual(order, ["play", "walk"])


class TestMusickitPriority(unittest.TestCase):
    """The real musickit surface (not the mock swap) — patch browser.eval."""

    def setUp(self):
        from tonearm import musickit as real_mk
        self._saved = dict(real_mk.__dict__)
        # other test modules may have flipped config.mock_enabled on the
        # shared config singleton — force the real surface for this test
        from tonearm.config import config
        self._mock_flag = config.mock_enabled
        config.mock_enabled = False
        import importlib
        importlib.reload(real_mk)
        self.mk = real_mk
        self._browser = real_mk.browser
        self._reload = importlib.reload

    def tearDown(self):
        from tonearm.config import config
        config.mock_enabled = self._mock_flag
        self._reload(self.mk)
        self.mk.__dict__.clear()
        self.mk.__dict__.update(self._saved)

    def test_playback_helpers_use_playback_priority(self):
        calls = []

        def fake_eval(js, timeout=60, priority=PRIORITY_USER):
            calls.append(priority)
            return True

        with mock.patch.object(self._browser, "eval", side_effect=fake_eval):
            self.mk.playback_command("play")
            self.mk.play_song("123")
            self.mk.play_collection("albums", "456")
            self.mk.queue_add("123")
            self.mk.set_playback_property("volume", 0.5)
        self.assertEqual(calls, [PRIORITY_PLAYBACK] * 5)

    def test_reads_default_to_user_priority(self):
        calls = []

        def fake_eval(js, timeout=60, priority=PRIORITY_USER):
            calls.append(priority)
            return {"status": 200, "body": "{}"}

        with mock.patch.object(self._browser, "eval", side_effect=fake_eval):
            self.mk._raw_api_now("/v1/me/library/songs")
        self.assertEqual(calls, [PRIORITY_USER])

    def test_background_priority_threads_through_api_music(self):
        calls = []

        def fake_eval(js, timeout=60, priority=PRIORITY_USER):
            calls.append(priority)
            return {"status": 200, "body": '{"data": []}'}

        with mock.patch.object(self._browser, "eval", side_effect=fake_eval):
            self.mk.api_music("/v1/me/library/songs",
                              priority=PRIORITY_BACKGROUND)
        self.assertEqual(calls, [PRIORITY_BACKGROUND])

    def test_paginated_forwards_priority(self):
        seen = []

        def fake_api(path, timeout=90, fresh=False, priority=PRIORITY_USER):
            seen.append(priority)
            return {"data": [1]}

        with mock.patch.object(self.mk, "api_music", side_effect=fake_api):
            self.mk.paginated("/v1/me/library/songs?limit=100",
                              lambda d: d["data"],
                              priority=PRIORITY_BACKGROUND)
        self.assertEqual(seen, [PRIORITY_BACKGROUND])


class TestBackgroundWalksUseBackgroundPriority(unittest.TestCase):
    def test_exporter_defaults_to_background(self):
        from tonearm import exporter
        seen = []

        class FakeMK:
            def paginated(self, path, extract, fresh=False, priority=None):
                seen.append(priority)
                return []

            def song_row(self, t):
                return t

            def playlist_tracks(self, pid, priority=None):
                seen.append(priority)
                return []

        exporter.build_export(FakeMK())
        self.assertTrue(seen)
        self.assertTrue(all(p == PRIORITY_BACKGROUND for p in seen))

    def test_sweeps_default_to_background(self):
        from tonearm import sweeps
        seen = []

        def fake_paginated(path, extract, fresh=False, priority=None):
            seen.append(priority)
            return []

        with mock.patch.object(sweeps.mk, "paginated", side_effect=fake_paginated):
            sweeps.all_library_songs()
        self.assertEqual(seen, [PRIORITY_BACKGROUND])


if __name__ == "__main__":
    unittest.main(verbosity=2)
