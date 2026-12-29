# tonearm

A personal, self-hosted Apple Music API driven through your own logged-in web-player session. The server is written in Rust with Axum + Tokio and keeps the same REST surface, environment configuration, safe defaults, mock mode, local SQLite store, automation, party mode, companion pages and CDP browser integration as the original Python service.

Not affiliated with Apple.

## Quick start

```bash
# Build the Rust server (Rust 1.85+ recommended; CI uses stable)
cargo build --release

# Run without an Apple account — seeded synthetic fixtures, no Chrome, no network
TONEARM_MOCK=1 ./target/release/tonearm

# Or connect to Chrome at TONEARM_CDP_URL (default http://127.0.0.1:9222)
cargo run --release
```

The server listens on `127.0.0.1:8188` by default. The first-time Apple sign-in is done in a real Chrome profile:

```bash
tonearm login
```

This opens Chrome with the dedicated tonearm profile. Sign in to `music.apple.com` in that window; the command exits once `MusicKit` reports an authorized user token. Keep that Chrome running with a CDP port (`TONEARM_CDP_URL`, default `http://127.0.0.1:9222`) or let tonearm auto-launch Chrome (`TONEARM_AUTO_CHROME=1`).

Mock mode is the safest way to explore the API and run integration tests:

```bash
TONEARM_MOCK=1 TONEARM_STORE=1 TONEARM_PARTY=1 TONEARM_ENABLE_WRITES=1 ./target/release/tonearm
curl http://127.0.0.1:8188/health
curl http://127.0.0.1:8188/api/library/songs?limit=5
curl http://127.0.0.1:8188/api/playback/now-playing
```

## Docker

```bash
docker build -t tonearm .
docker run -d -p 8188:8188 -v tonearm-data:/data tonearm
docker compose up -d
# First-time interactive Chrome sign-in (needs a display)
docker compose exec tonearm tonearm login
```

The image contains the Rust binary, Chromium, PulseAudio, Xvfb and ffmpeg. `HOME=/data` keeps the Chrome profile and SQLite store on the volume.

## API surface

All routes are preserved under `/api` (plus `/health`, `/metrics`, `/party*`, `/demo`, `/ledger`, `/radar`, `/bench`, `/tidbyt*`, `/serial`, `/sites/*`, and the built PWA when `tonearm/web-dist` exists).

- **Library** — `GET /api/library/{songs|albums|artists|playlists|music-videos}`, item + relationship reads, `/search`, `/recently-added`, `/export`, `/diff`, playlist tracks.
- **Catalog** — search, hints, charts, item/relationship reads by storefront, synced TTML lyrics (`?raw=1` for XML).
- **Personal** — recommendations, heavy rotation, recently played, made-for-you mixes.
- **Playback** — now-playing, queue read/whole-list reorder, volume, settings, shuffle/repeat, play song/collection, play next/later, back, transport commands, artwork tile/raw/background, lyrics-now, SSE `/api/stream`, audio `/api/audio/stream.{mp3,ogg,opus,pcm}`.
- **Favorites & writes** — favorites, ratings, library add/remove, playlist CRUD, restore from export, batch sweeps (dedupe, rate, never-played, digest). Mutations are **OFF** unless `TONEARM_ENABLE_WRITES=1`.
- **Local memory** — SQLite play history, stats, stats series, library diff watermarks, scheduler-backed snapshot walks, `/api/audit`. **OFF** unless `TONEARM_STORE=1`; store-backed routes answer `501 store_disabled`.
- **Automation** — outbound webhooks (HMAC signing, bounded retries, parked dead URLs, egress guard), smart playlists, release watcher, Jellyfin/Plex metadata bridge, scheduled exports, sweep digests.
- **Party mode** — invite-only party creation/join, scoped guest keys, catalog-only search, suggestions, votes, guest revoke + invite rotation, party SSE/audio, host-only close. Requires `TONEARM_STORE=1` and `TONEARM_PARTY=1`.
- **Voice** — deterministic command parser at `POST /api/voice/command` with dry-run and execution.
- **Devices & serial** — Tidbyt telemetry/OTA/OpenCode status, serial ops/results/console, WebSocket `/serial-ws`.
- **Batch** — `POST /api/batch` collapses up to 10 reads into one round trip; mutations are rejected by method and streaming paths are denied.
- **Mock mode** — `TONEARM_MOCK=1` swaps the Apple/CDP boundary for a deterministic stateful fixture library. Playback, writes, favorites, playlists, search, lyrics and party flows all work offline.
- **Error envelope** — every non-2xx JSON API response uses `{"error":{"code":"...","hint":"..."}}`.

## Security and auth

- `TONEARM_API_KEY` (or the private `~/.config/tonearm/master-key.txt` fallback) is the master key. Leave it unset for keyless local use.
- Extra scoped keys live in `keys.json` (SHA-256 hashes only) next to the store DB and are managed by the CLI.
- Bearer header or `?api_key=` are accepted. Non-GET requests require a write-scoped key; rate ceilings return `429` + `Retry-After`.
- Non-loopback binding without a key prints a loud warning; `TONEARM_STRICT_BIND=1` makes it fatal.
- All responses get `X-Content-Type-Options`, `Referrer-Policy`, `X-Frame-Options`; HTML gets a strict CSP with `frame-ancestors 'none'`.
- Webhook URLs are checked against loopback/private/link-local/CGNAT targets at creation and delivery unless `TONEARM_WEBHOOKS_ALLOW_PRIVATE=1`.
- Request bodies are never written to the audit log.

### API keys CLI

```bash
tonearm keys add friend --scopes read --rate 60
tonearm keys add owner --scopes read,write
tonearm keys list
tonearm keys revoke friend
```

The raw key is printed once at creation; only its hash is stored. Keys are picked up without restarting the server.

## Configuration (env vars)

All settings are environment variables. Defaults keep writes, audio, store, webhooks, scheduled jobs, watcher and smartlist schedulers **off**.

| Variable | Default | Purpose |
|---|---|---|
| `TONEARM_HOST` / `TONEARM_PORT` | `127.0.0.1` / `8188` | Bind address |
| `TONEARM_API_KEY` | computed from `~/.config/tonearm/master-key.txt` | Master API key; empty = keyless |
| `TONEARM_STRICT_BIND` | `0` | Make non-loopback keyless bind fatal |
| `TONEARM_PROFILE` | `~/.config/tonearm/chrome-profile` | Dedicated Chrome user-data-dir |
| `TONEARM_CDP_URL` | `http://127.0.0.1:9222` | Chrome DevTools endpoint |
| `TONEARM_AUTO_CHROME` / `TONEARM_CHROME_BIN` / `TONEARM_HEADLESS` | `1` / `google-chrome` / `1` | Chrome launch policy |
| `TONEARM_CHROME_EXTRA` | empty | Extra Chrome arguments |
| `TONEARM_ENABLE_WRITES` | `0` | Gate all mutations and restore/sweep execution |
| `TONEARM_FAV_PLAYLIST` | `Favorite Songs` | Auto-synced favorites playlist name |
| `TONEARM_WATCHDOG` / `_INTERVAL` / `_TRIES` | `1` / `60` / `3` | Renderer liveness watchdog |
| `TONEARM_AUDIO` / `_DISPLAY` / `_SINK` / `_BITRATE` | `0` / `:2` / `tonearm_audio` / `160k` | Pulse/Xvfb audio capture |
| `TONEARM_AUDIO_LOUDNORM` / `TONEARM_AUDIO_JOIN_PAD` | `0` / `1` | Loudness normalization and join alignment |
| `TONEARM_STORE` / `TONEARM_STORE_PATH` | `0` / platform data dir | SQLite history + library snapshots |
| `TONEARM_STORE_SYNC_INTERVAL` / `TONEARM_STORE_HISTORY_MAX` | `21600` / `200000` | Snapshot cadence and play-row cap |
| `TONEARM_PARTY` / `TONEARM_PUBLIC_URL` | `0` / empty | Party mode and absolute invite origin |
| `TONEARM_KEYS_FILE` | `keys.json` beside store | Scoped key registry |
| `TONEARM_WEBHOOKS` / `_ATTEMPTS` / `_TIMEOUT` | `0` / `5` / `10` | Webhook delivery worker |
| `TONEARM_WEBHOOK_PARK_AFTER` / `_PARK_S` | `3` / `900` | Dead-letter URL parking |
| `TONEARM_WEBHOOKS_ALLOW_PRIVATE` | `0` | Allow LAN/loopback webhook receivers |
| `TONEARM_WEBHOOKS_FILE` | `webhooks.json` beside store | Hook registry file |
| `TONEARM_DIGEST_INTERVAL` | `0` | Dry-run sweep digest cadence |
| `TONEARM_WATCHER` / `_INTERVAL` / `_MAX_ARTISTS` / `_PLAYLIST` | `0` / `86400` / `100` / empty | New-release watcher |
| `TONEARM_SMARTLIST_INTERVAL` / `_MIN_REFRESH` | `0` / `300` | Smart-playlist scheduler |
| `TONEARM_JELLYFIN_URL` / `_API_KEY` | empty | Jellyfin metadata bridge |
| `TONEARM_PLEX_URL` / `_TOKEN` | empty | Plex metadata bridge |
| `TONEARM_BRIDGE_TIMEOUT` | `15` | Bridge HTTP timeout |
| `TONEARM_MOCK` | `0` | Seeded offline fixtures |
| `TONEARM_EXPORT_INTERVAL` / `_KEEP` / `_DIR` | `0` / `7` / data dir | Scheduled exports |
| `TONEARM_CACHE` / `TONEARM_CACHE_TTL` | `1` / `30` | Read TTL cache and mutation grace window |
| `TONEARM_SSE_CAP` | `3` | Concurrent SSE connections per scoped key |
| `TONEARM_DISCORD*` / `TONEARM_LASTFM*` | `0` / empty | Reserved integration configuration |

## Field notes (the parts the docs won't tell you)

Things learned by driving a real account — encoded in the code so you don't
have to rediscover them:

* **Top-level JS declarations leak.** Chrome keeps `const`/`let` from previous
  `Runtime.evaluate` calls; a redeclaration throws and kills your loop. Always
  IIFE-wrap evals.
* **The favorites endpoint is key-sensitive.** Catalog songs unfavorite via
  `ids[songs]=<catalogId>`, but some library tracks are keyed by their
  *library* id: `ids[library-songs]=i.XXX`. A wrong-key `DELETE` still returns
  `204` — silently doing nothing. Always verify with a fresh read.
* **Library playlists paginate via `next` links**; the web UI's DOM, by
  contrast, is virtualized and will lie to any scraper that trusts what's
  rendered.
* **Playlist track removal and reorder are one call.** `DELETE …/tracks`
  always 400s. Instead, `PUT` the *entire* ordered library-id list: omitted
  tracks are removed, a different order is a reorder. Catalog ids don't work
  here — only `library-songs` ids.
* **Ratings: like or nothing.** `PUT /v1/me/ratings/songs/{id}` with
  `{"value": 1}` = like; `DELETE` clears. A dislike value is *accepted* but
  silently stores as 1 — so tonearm doesn't expose it.
* **A heart IS a rating.** Clearing a rating removes a heart the user set.
  Never clear a rating "to verify"; read the prior value first.
* **MusicKit memoizes `api.music` GETs** — reads right after a mutation can
  be stale, and `_=` cache-busting is rejected. tonearm reads via raw
  token-injected fetches instead.
* **Apple's `next` links drop the `limit` param.** tonearm re-applies the
  original limit on every page.
* **`match=` is a MusicKit-client-only extension** — the raw amp-api rejects
  it (400). Filter locally.
* **Empty playlists 404 on their tracks relationship** ("No related resources
  found") — Apple says 'no tracks' by saying 'not found'.
* **Album adds are half-real.** `POST /v1/me/library?ids[albums]=…` 202s; the
  songs usually materialize, the library-album container row often never does.
  Verify what actually landed.
* **Leaked tabs zombify Chrome.** tonearm reuses a single tab and closes
  sockets with a short timeout on purpose.
* **A stalled renderer stalls evals.** Every eval is hard-bounded, lock
  waiters fast-fail with 502, and SSE clients ride out stalls with backoff.
* **The watchdog heals while you're idle.** Only 3 consecutive failed pings
  count as a dead tab; then it recycles and hot-reconnects. Disable with
  `TONEARM_WATCHDOG=0`.
* **Apple's rate limit is honored.** A 429 on a GET retries up to twice,
  sleeping `min(Retry-After, 5s)`; mutations never auto-retry; only HTTP 200s
  are ever cached.

## Development and tests

The test suite is fully offline: API integration tests use mock mode, browser tests spin up an in-process mock CDP HTTP + WebSocket server, webhook tests use a local receiver, and bridge tests use local Jellyfin/Plex stubs.

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo build --release
```

Run a focused suite with:

```bash
cargo test --test api
cargo test --test cdp
cargo test --test unit
cargo test --test integration_http
```

## Project layout

```
src/
  main.rs / lib.rs        CLI and app wiring
  config.rs               environment configuration and safe defaults
  middleware.rs           auth guard, scope/rate checks, headers, audit hooks
  browser.rs              CDP websocket driver, reconnect, watchdog
  music.rs                Apple amp-api calls, cache, MusicKit playback helpers
  mock_kit.rs             deterministic offline Apple Music fixture engine
  routes/                 REST route modules
  store.rs                SQLite schema, history, diffs, parties, smartlists, audit
  webhooks.rs             signed deliveries, retries, parking, egress guard
  smartlists.rs           local rule evaluation and materialization
  runtime.rs              background writers, schedulers, stream watcher, party steerer
  audio.rs / bridge.rs / watcher.rs / voice.rs / serial.rs
static/                   companion pages served by the server
web/                      PWA source (built to tonearm/web-dist)
clients/ firmware/ plugins/  unchanged client and device code
```

## Known practical differences from the Python service

- The Apple-facing CDP path, browser watchdog, audio capture and real-account flows cannot be exercised against a live account in offline CI. They are covered through protocol-level mocks for CDP, webhooks, Jellyfin/Plex, and the full API via mock mode.
- `tonearm login` opens Chrome for manual sign-in and waits for MusicKit authorization; it does not automate Apple's email/password/code form entry.
- CDP access is serialized by an async mutex. Playback-versus-background priority reordering is not implemented; requests are served in arrival order.
- The audio stream emits join-pad metadata and a real PCM silence pad. Compressed MP3/Ogg/Opus streams do not pre-encode a separate silence block.
- Last.fm scrobbling and Discord Rich Presence flags are parsed but their background bridges are not active yet.
- Server-side development scripts under `scripts/` from the Python era are left in place; they are not used by the Rust build or CI.
