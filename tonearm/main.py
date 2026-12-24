"""tonearm — a personal, self-hosted Apple Music API driven through your own
logged-in web player session."""
import asyncio
import logging
import os
import re
import time
from contextlib import asynccontextmanager

from fastapi import FastAPI, Request, HTTPException
from fastapi.responses import JSONResponse, FileResponse

from .config import config
from .browser import browser, BrowserError
from .errors import ApiError, install_error_handlers
from .metrics import METRICS
from .models import Health
from . import __version__
from . import keys as keys_mod
from . import musickit as mk
from .routes import (library, favorites, playback, passthrough, catalog,
                     personal, writes, sweeps, stream, audio, metrics, debug,
                     history, overlay, webhooks as webhooks_routes,
                     smartlists as smartlists_routes,
                     watcher as watcher_routes,
                     audit as audit_routes, batch as batch_routes,
                     device as device_routes)
from .routes import party as party_routes
from .routes import voice as voice_routes
from .routes import bridge as bridge_routes

logging.basicConfig(level=logging.INFO,
                    format="%(asctime)s %(name)s %(levelname)s %(message)s")

log = logging.getLogger("tonearm")

# The app's own pages are hand-written HTML with inline scripts, so the CSP
# cannot drop 'unsafe-inline'; everything else is locked to the origin, with
# artwork allowed from Apple's image hosts. frame-ancestors 'none' is the one
# that matters: every console here can drive writes.
CSP = ("default-src 'self'; "
       "script-src 'self' 'unsafe-inline'; "
       "style-src 'self' 'unsafe-inline'; "
       "img-src 'self' data: https:; "
       "media-src 'self' blob:; "
       "font-src 'self' data:; "
       "connect-src 'self' ws: wss:; "
       "frame-ancestors 'none'; base-uri 'none'; form-action 'self'; "
       "object-src 'none'")


class _RedactApiKey(logging.Filter):
    """Keep a working key out of the access log.

    Uvicorn prints the whole request target, and the streaming routes
    legitimately carry ?api_key= — so the value is rewritten before the record
    is formatted. A key at rest in a log file is a leaked key."""
    _RE = re.compile(r"(api_key=)[^&\s\"']+")

    def filter(self, record):
        if isinstance(record.args, tuple):
            record.args = tuple(
                self._RE.sub(r"\1[REDACTED]", a) if isinstance(a, str) else a
                for a in record.args)
        return True


logging.getLogger("uvicorn.access").addFilter(_RedactApiKey())


@asynccontextmanager
async def lifespan(app):
    # v0.4.15: background snapshot refresher — keeps the now-playing cache
    # fresh for the device's 5s polls even with zero SSE clients (panel
    # showed "idle" during real playback whenever no stream tab was open).
    try:
        from .routes.stream import start_snapshot_refresher
        start_snapshot_refresher()
    except Exception as e:
        log.error("snapshot refresher failed to start: %s", e)
    # audio pipeline starts eagerly, BEFORE the process is multithreaded:
    # spawning subprocesses from the running event loop wedges the loop
    # (fork-vs-GIL deadlock — found with py-spy the hard way)
    # Audio pipelines are LAZY: they start on first subscribe and stop on
    # last unsubscribe (audio.py does both). The old boot-time prestart()
    # burned a core encoding silence 24/7 on the VPS even with zero
    # listeners — found live (ffmpeg + chrome ~10% CPU for nothing).
    # local store (v0.3 Memory): opens the db and arms the history writer —
    # one flat daemon thread that drains the stream-hook buffer. Never
    # started when TONEARM_STORE is unset; everything history answers 501 then.
    if config.store_enabled:
        try:
            from .store import store, HistoryWriter, SnapshotScheduler
            from .browser import browser as _b
            from . import musickit as _mk
            store.start()
            _writer = HistoryWriter(store, _b, _mk)
            _writer.start()
            _snap = SnapshotScheduler(store, _b, _mk)
            _snap.start()
            import tonearm.store as _store_mod
            _store_mod.history_writer = _writer
            _store_mod.snapshot_scheduler = _snap
        except Exception as e:
            log.error("store failed to start (continuing without it): %s", e)
    if config.party_enabled and config.store_enabled:
        try:
            from .routes.party import PartySteerer
            party_steerer = PartySteerer()
            party_steerer.start()
            app.state.party_steerer = party_steerer
        except Exception as e:
            log.error("party steerer failed to start: %s", e)
    # scheduled exports (heavy walks — OFF unless TONEARM_EXPORT_INTERVAL>0;
    # independent of the store: its outputs are files on the volume)
    if config.export_interval > 0:
        try:
            from .exporter import ExportScheduler
            from .browser import browser as _b
            from . import musickit as _mk
            from .store import store as _store
            _exp = ExportScheduler(_b, _mk, store=_store)
            _exp.start()
            import tonearm.exporter as _exp_mod
            _exp_mod.export_scheduler = _exp
        except Exception as e:
            log.error("export scheduler failed to start: %s", e)
    # Discord Rich Presence (opt-in: TONEARM_DISCORD=1) — daemon thread that
    # reads the stream's emitted state; a hiccup can never touch the server
    try:
        from . import discord
        discord.start()
    except Exception as e:
        log.error("discord bridge failed to start: %s", e)
    # Last.fm scrobbler (opt-in: TONEARM_LASTFM=1) — needs the store (the
    # dedupe marker lives there); rides the same event buffer as the writer
    if config.lastfm_enabled:
        try:
            from .lastfm import Scrobbler, load_creds
            from .store import store
            creds = load_creds()
            if creds and creds.get("sk"):
                Scrobbler(store, creds).start()
            else:
                log.warning("lastfm: TONEARM_LASTFM=1 but no session key — "
                            "run `python -m tonearm.lastfm` first")
        except Exception as e:
            log.error("lastfm scrobbler failed to start: %s", e)
    # Outbound webhooks (opt-in: TONEARM_WEBHOOKS=1) — the delivery worker
    # and the stream watcher. Producers call webhooks.emit(); when off it is
    # a no-op, so every call site stays unconditional.
    try:
        from . import webhooks
        webhooks.start()
    except Exception as e:
        log.error("webhook engine failed to start: %s", e)
    # Scheduled sweep digests (opt-in: TONEARM_DIGEST_INTERVAL>0, needs
    # webhooks). A dry-run walk on a slow cadence; emits `sweep.digest`.
    if config.digest_interval > 0 and config.webhooks_enabled:
        try:
            from .digest import DigestScheduler
            from .browser import browser as _b
            _dig = DigestScheduler(_b)
            _dig.start()
            import tonearm.digest as _digest_mod
            _digest_mod.scheduler = _dig
        except Exception as e:
            log.error("digest scheduler failed to start: %s", e)
    # New-release watcher (opt-in: TONEARM_WATCHER=1, #42). It needs
    # somewhere to notify (webhooks) or somewhere to put new music
    # (auto-add playlist + writes) — otherwise a pass is wasted evals.
    if config.watcher_enabled:
        if config.webhooks_enabled or (config.watcher_auto_playlist
                                       and config.enable_writes):
            try:
                from .store import store as _store
                from .watcher import ReleaseWatcher
                from .browser import browser as _b
                from . import musickit as _mk
                _watch = ReleaseWatcher(_store, _b, _mk)
                _watch.start()
                import tonearm.watcher as _watcher_mod
                _watcher_mod.watcher = _watch
            except Exception as e:
                log.error("release watcher failed to start: %s", e)
        else:
            log.warning("watcher: TONEARM_WATCHER=1 but nothing to do — "
                        "set TONEARM_WEBHOOKS=1 (notify) or "
                        "TONEARM_WATCHER_PLAYLIST + TONEARM_ENABLE_WRITES "
                        "(auto-add)")
    # Smart-playlist engine (opt-in: TONEARM_SMARTLIST_INTERVAL>0; the
    # scheduler re-evaluates + materializes; CRUD works without it).
    if config.smartlist_interval > 0:
        try:
            from .store import store as _store
            from .smartlists import SmartlistScheduler
            from .browser import browser as _b
            _smart = SmartlistScheduler(_store, _b)
            _smart.start()
            import tonearm.smartlists as _smart_mod
            _smart_mod.scheduler = _smart
        except Exception as e:
            log.error("smartlist scheduler failed to start: %s", e)
    yield
    try:
        steerer = getattr(app.state, "party_steerer", None)
        if steerer is not None:
            steerer.stop()
    except Exception:
        pass
    try:
        from . import digest as _digest_mod
        if getattr(_digest_mod, "scheduler", None) is not None:
            _digest_mod.scheduler.stop()
    except Exception:
        pass
    try:
        from . import webhooks
        webhooks.stop()
    except Exception:
        pass
    try:
        from .audio import broadcaster
        broadcaster.stop()          # kill capture subprocesses (#177)
    except Exception:
        pass
    try:
        from . import watcher as _watcher_mod
        if getattr(_watcher_mod, "watcher", None) is not None:
            _watcher_mod.watcher.stop()
    except Exception:
        pass
    try:
        from . import smartlists as _smart_mod
        if getattr(_smart_mod, "scheduler", None) is not None:
            _smart_mod.scheduler.stop()
    except Exception:
        pass
    try:
        from .store import store
        store.close()
    except Exception:
        pass


app = FastAPI(
    title="tonearm",
    description="Unofficial personal Apple Music API — powered by your own "
                "logged-in web player session. Not affiliated with Apple.",
    version=__version__,
    lifespan=lifespan,
)

# the freeze (#50/#127): the pinnable surface (major.minor). The
# deprecation middleware is registered further down, after auth_guard,
# so it wraps it.
from . import deprecate                      # module-level import (house rule)

SURFACE = deprecate.init_surface(__version__)



# the auth dialect is enforced by middleware, not a FastAPI dependency, so
# OpenAPI can't see it — document it explicitly. Generated clients (CI on
# release tags) read this and speak both flavors out of the box.
def _openapi_with_auth():
    if app.openapi_schema:
        return app.openapi_schema
    from fastapi.openapi.utils import get_openapi
    schema = get_openapi(title=app.title, version=app.version,
                         description=app.description, routes=app.routes)
    schema["components"]["securitySchemes"] = {
        "bearerAuth": {"type": "http", "scheme": "bearer",
                       "description": "Authorization: Bearer <TONEARM_API_KEY>"},
        "apiKeyQuery": {"type": "apiKey", "in": "query", "name": "api_key",
                        "description": "?api_key=<TONEARM_API_KEY> — the "
                                       "fallback EventSource needs (it "
                                       "cannot send headers)"},
    }
    schema["security"] = [{"bearerAuth": []}, {"apiKeyQuery": []}]
    app.openapi_schema = schema
    return schema


app.openapi = _openapi_with_auth


@app.middleware("http")
async def auth_guard(request: Request, call_next):
    path = request.url.path
    # the key guards the API SURFACE (/api/, /metrics) — the PWA shell,
    # /demo and the companion pages load without it (#90): a locked-down
    # server must still serve its own UI (it carries no data). EventSource
    # can't send headers, so the key rides ?api_key= there; both dialects
    # are accepted everywhere.
    if not (path.startswith("/api/") or path == "/metrics"):
        return await call_next(request)
    # Party guest credentials are intentionally a different capability from
    # API keys. Only the guest-specific routes bypass the general write-scope
    # guard; each route validates X-Party-Key itself before doing any work.
    parts = path.strip("/").split("/")
    guest_party_read = (request.method == "GET"
                        and parts[:2] == ["api", "party"]
                        and len(parts) >= 3
                        and parts[2] not in ("active", "join")
                        and (len(parts) == 3 or parts[3] in ("search", "events"))
                        and bool(request.headers.get("X-Party-Key")))
    guest_party_write = (request.method == "POST"
                         and path.startswith("/api/party/")
                         and (path.endswith("/suggest") or path.endswith("/vote"))
                         and bool(request.headers.get("X-Party-Key")))
    guest_party_audio = (request.method == "GET" and len(parts) == 4
                         and parts[:2] == ["api", "party"] and parts[3] == "audio"
                         and bool(request.cookies.get(f"party_audio_{parts[2]}")))
    if guest_party_read or guest_party_write or guest_party_audio:
        return await call_next(request)
    if request.method == "POST" and path == "/api/party/join":
        return await call_next(request)  # one-time invite is validated by route
    # v0.7 multi-key: no master key AND no keys file = a keyless server,
    # exactly the old behavior. Anything configured resolves to an identity.
    if not config.api_key and not keys_mod.registry.has_keys():
        return await call_next(request)
    presented = request.headers.get("Authorization", "")
    if presented.startswith("Bearer "):
        presented = presented[7:]
    else:
        # The query dialect stays, because two first-class clients cannot send
        # headers: EventSource in the PWA, and ESPHome's http_request on the
        # Tidbyt firmware. What changed is the logging side: _RedactApiKey
        # keeps the value out of the access log, so a query key is no longer a
        # key at rest in `docker logs` (~F-003). Prefer the header elsewhere.
        presented = request.query_params.get("api_key", "")
    identity = keys_mod.registry.resolve(presented)
    if identity is None:
        return JSONResponse(status_code=401, content={
            "error": {"code": "unauthorized",
                      "hint": "pass 'Authorization: Bearer <key>' "
                              "(or ?api_key= for clients that cannot send "
                              "headers)"}})
    # per-key rate ceiling (#116) — the master is never limited
    ok, retry = keys_mod.limiter.check(identity)
    if not ok:
        return JSONResponse(
            status_code=429, headers={"Retry-After": str(retry)},
            content={"error": {"code": "rate_limited",
                               "hint": f"key {identity.describe()} hit its "
                                       f"ceiling — retry after {retry}s"}})
    # scopes (#115): non-GET requires write — playback control included
    # (a friend's UI watches; yours drives)
    if request.method not in ("GET", "HEAD", "OPTIONS") \
            and not identity.can_write:
        return JSONResponse(status_code=403, content={
            "error": {"code": "insufficient_scope",
                      "hint": f"key {identity.describe()} is read-only — "
                              f"mutations need a write key"}})
    request.state.identity = identity
    response = await call_next(request)
    # per-key metrics (#119): keyed requests by key id + outcome class
    METRICS.inc("tonearm_api_requests_total",
                {"key": identity.describe(),
                 "code": f"{response.status_code // 100}xx"},
                help_text="API requests by key and status class")
    # the audit trail (#47): every authenticated MUTATION — who did what
    if request.method not in ("GET", "HEAD", "OPTIONS"):
        try:
            from . import audit
            audit.record(identity, request.method, path,
                         response.status_code)
        except Exception:                 # the audit never breaks the request
            pass
    return response


install_error_handlers(app)


install_error_handlers(app)


# the deprecation/surface middleware (#127) — registered AFTER auth_guard
# so it sits OUTSIDE it: deprecated routes get their loud headers even on
# the 401 a keyless client receives. Headers never break a response.
@app.middleware("http")
async def deprecation_guard(request: Request, call_next):
    response = await call_next(request)
    path = request.url.path
    # the PWA SHELL must revalidate every load — a heuristically-cached
    # index.html pairs an old bundle with a new stylesheet (or the reverse)
    # and renders a broken half-app (found live: the redesigned PWA loaded
    # stale through the funnel until a second hard reload). no-cache = the
    # browser may cache, but MUST revalidate against the etag each time.
    if path in ("/", "/index.html", "/sw.js", "/build.json"):
        response.headers.setdefault("Cache-Control", "no-cache")
    if path.startswith("/api/") or path == "/health":
        try:
            deprecate.stamp(response, path, SURFACE)
        except Exception:
            pass
    return response


@app.middleware("http")
async def security_headers(request: Request, call_next):
    """Defence in depth on every response, and the framing refusal every page
    here needs (~F-008): /bench can delete playlists and run sweeps."""
    response = await call_next(request)
    headers = response.headers
    headers.setdefault("X-Content-Type-Options", "nosniff")
    headers.setdefault("Referrer-Policy", "no-referrer")
    headers.setdefault("X-Frame-Options", "DENY")
    if headers.get("content-type", "").startswith("text/html"):
        headers.setdefault("Content-Security-Policy", CSP)
    return response


@app.get("/health", response_model=Health)
def health():
    if config.mock_enabled:
        return {"status": "ok", "browser": "mock (TONEARM_MOCK=1)",
                "watchdog": None, "surface": SURFACE,
                "session": {"state": "mock", "since": time.time()}}
    wd = browser.health()
    try:
        browser.check()
        return {"status": "ok", "browser": "authorized", "watchdog": wd,
                "surface": SURFACE,
                "session": dict(mk.session_state)}
    except BrowserError as e:
        return JSONResponse(status_code=503, content={
            "status": "degraded", "detail": str(e), "watchdog": wd,
            "surface": SURFACE,
            "session": dict(mk.session_state)})


app.include_router(library.router, prefix="/api")
app.include_router(catalog.router, prefix="/api")
app.include_router(personal.router, prefix="/api")
app.include_router(favorites.router, prefix="/api")
app.include_router(playback.router, prefix="/api")
app.include_router(passthrough.router, prefix="/api")
app.include_router(writes.router, prefix="/api")
app.include_router(sweeps.router, prefix="/api")
app.include_router(stream.router, prefix="/api")
app.include_router(audio.router, prefix="/api")
app.include_router(metrics.router)
app.include_router(debug.router, prefix="/api")
app.include_router(history.router, prefix="/api")
app.include_router(overlay.router, prefix="/api")
app.include_router(webhooks_routes.router, prefix="/api")
app.include_router(smartlists_routes.router, prefix="/api")
app.include_router(watcher_routes.router, prefix="/api")
app.include_router(audit_routes.router, prefix="/api")
from .serial_bridge import router as serial_bridge_router
app.include_router(serial_bridge_router)  # /serial-ws + /api/device/serial/* (paths include /api)
app.include_router(batch_routes.router, prefix="/api")
app.include_router(device_routes.router, prefix="/api")
app.include_router(party_routes.router, prefix="/api")
app.include_router(voice_routes.router, prefix="/api")
app.include_router(bridge_routes.router, prefix="/api")
if config.mock_enabled:
    # break-ui fixtures: mock mode only, never in a production process
    from .routes import dev as dev_routes
    app.include_router(dev_routes.router, prefix="/api")



@app.get("/party", include_in_schema=False)
@app.get("/party/join", include_in_schema=False)
@app.get("/party/{party_id}", include_in_schema=False)
def party_page(party_id: str = ""):
    return FileResponse(os.path.join(os.path.dirname(__file__), "sites",
                                     "party.html"), media_type="text/html")


@app.get("/demo", include_in_schema=False)
def demo():
    """Minimal live player UI — example of what the streaming API enables."""
    return FileResponse(os.path.join(os.path.dirname(__file__), "demo", "index.html"),
                        media_type="text/html")


# ---- companion pages (v0.6.2) — /ledger /radar /bench, served like /demo.
# Keyless shell, the PWA's auth dialect: the page loads without the key and
# the fetches carry it (Bearer from localStorage; a 401 prompts once).

_SITES = os.path.join(os.path.dirname(__file__), "sites")


@app.get("/ledger", include_in_schema=False)
def ledger_page():
    return FileResponse(os.path.join(_SITES, "ledger.html"),
                        media_type="text/html")


@app.get("/radar", include_in_schema=False)
def radar_page():
    return FileResponse(os.path.join(_SITES, "radar.html"),
                        media_type="text/html")


@app.get("/bench", include_in_schema=False)
def bench_page():
    return FileResponse(os.path.join(_SITES, "bench.html"),
                        media_type="text/html")


@app.get("/tidbyt", include_in_schema=False)
def tidbyt_page():
    """The Tidbyt companion remote: library search, playlists, volume,
    display mode, and the device's button profile live on the server so the
    ESP32 never has to carry the library."""
    return FileResponse(os.path.join(_SITES, "tidbyt.html"),
                        media_type="text/html")


@app.get("/tidbyt-status", include_in_schema=False)
def tidbyt_status_page():
    return FileResponse(os.path.join(_SITES, "tidbyt-status.html"),
                        media_type="text/html")


@app.get("/serial", include_in_schema=False)
def serial_bridge_page():
    return FileResponse(os.path.join(_SITES, "serial.html"),
                        media_type="text/html")


@app.get("/sites/{filename}", include_in_schema=False)
def site_asset(filename: str):
    """Static assets for the companion pages (js/css). Path-traversal safe:
    a flat allowlist check, no subdirectories, no dots."""
    if ("/" in filename or ".." in filename or filename.startswith(".")):
        raise HTTPException(404)
    path = os.path.join(_SITES, filename)
    if not os.path.isfile(path):
        raise HTTPException(404)
    media = {"js": "text/javascript", "css": "text/css"}.get(
        filename.rsplit(".", 1)[-1], "application/octet-stream")
    return FileResponse(path, media_type=media)


# ---- PWA static serving (#84) — LAST, so every API route above wins ----
# web/ is built by `node web/build.mjs` (esbuild — the only npm dep) into
# tonearm/web-dist; CI and the Docker build stage both run it (the runtime
# image has NO node). Missing dist => the API still boots fine; only the
# SPA 404s. The service worker is served from the root so its scope is "/".
_WEB_DIST = os.path.join(os.path.dirname(__file__), "web-dist")
if os.path.isdir(_WEB_DIST):
    from fastapi.staticfiles import StaticFiles
    app.mount("/", StaticFiles(directory=_WEB_DIST, html=True),
              name="pwa")
else:
    log.info("web-dist not built — the PWA is not served "
             "(run: node web/build.mjs)")
