# Changelog

All notable changes to tonearm are documented here. Format:
[keep-a-changelog](https://keepachangelog.com/en/1.1.0/); versions follow
[SemVer](https://semver.org/) until 1.0 (then the [freeze
policy](docs/deprecation.md) governs breaking changes).

Release notes for each version are drafted by `scripts/release_notes.py`
(merged PRs since the previous tag) and edited by hand before publishing.

## [Unreleased]

### Security
- **Webhook egress guard**: a hook URL that resolves to loopback, link-local,
  RFC1918/CGNAT, multicast or a reserved address is refused at creation *and*
  at every delivery, and redirects are re-checked hop by hop — the hook list
  can no longer be used to POST into the machine (Chrome CDP on 9222, cloud
  metadata, the LAN). Home-lab receivers opt in with
  `TONEARM_WEBHOOKS_ALLOW_PRIVATE=1` (`tonearm/webhooks.py`).
- **Invite links no longer follow the Host header**: `POST /api/party` and
  rotate-invite build `invite_url`/`invite_path` from `TONEARM_PUBLIC_URL`,
  the relative path, or nothing — a forwarded foreign Host can no longer aim
  a shared invite at another domain (`tonearm/routes/party.py`).
- **A removed party guest stays removed**: revoking a guest rotates the
  invite (existing guests keep their keys) and the response carries the new
  one, so the old link cannot be replayed to rejoin
  (`DELETE /api/party/{id}/guests/{id}`).
- **No API keys in the tree**: the Tidbyt firmware now reads
  `!secret tonearm_key` (see `firmware/tidbyt-nowplaying/README.md`) and
  `serial.html` asks for the key once and keeps it in `localStorage` instead
  of shipping a default.
- **Access log redaction**: `?api_key=` values are rewritten to
  `api_key=[REDACTED]` before uvicorn's access log formats the line.
- **Response hardening**: `X-Content-Type-Options: nosniff`,
  `Referrer-Policy: no-referrer`, `X-Frame-Options: DENY` and a
  `frame-ancestors 'none'` CSP on every HTML surface.
- **Validated library resources**: `{resource}` is checked in all three
  library handlers, so `../me` cannot walk out of `/v1/me/library/`; the
  demo's queue and lyric renderers escape before `innerHTML`; a failed
  firmware-file fetch answers 502 instead of a bare 500.

### Added
- **CDP eval priorities** (#188): `PriorityLock` in `tonearm/browser.py`
  serves playback evals before user reads and background walks (FIFO within
  a priority, reentrant same-thread) while keeping the single websocket
  serialized. `Browser.call`/`eval` take `priority`; `musickit` playback
  helpers default to PLAYBACK, reads to USER; snapshot/history/exporter/
  watcher/digest/smartlists/webhooks/lastfm walks pass BACKGROUND.
  `/api/debug` recent calls carry `priority`.
- **Voice-control skill** (#187): `POST /api/voice/command` maps one
  utterance ("play some ISOxo", "pause", "play the album X by Y", shuffle/
  repeat/volume) onto catalog search + playback; `execute: false` is a dry
  run; HA Assist / Alexa / local whisper wiring in `docs/ha-recipes.md` §6.
- **Jellyfin/Plex metadata bridge** (#185, opt-in): `TONEARM_JELLYFIN_URL` /
  `TONEARM_PLEX_URL` enable `GET /api/bridge/status`, `POST /api/bridge/sync`
  and `GET /api/bridge/library`; matched rows land in the store's schema v5
  `track_metadata` table (stdlib-only, read-only, unmatched reported).
- **Multi-account spike** (#48, #121, #122): outcome is **run two
  instances** — per-instance profile/CDP/port/sink/store/keys recipe in
  `docs/multi-account.md`; the in-process selector header (#122) was gated
  on the spike greenlighting and is not built.
- **Listening parties** (#49, #123–#125): invite-only party queue on the one
  session. The host creates an invite (`POST /api/party`), guests join at
  `/party/join?invite=…` with party-only keys limited to catalog search,
  suggest, vote and the live stream. The vote leader is slotted with
  `playNext` near the end of a track — it steers the session, never
  interrupts a populated queue, and never opens a second stream. Caps:
  20 guests, 100 queued songs, 10 votes per guest, one guest write per 2s;
  parties/suggestions/votes live in the store, so a restart doesn't kill
  the party. Requires `TONEARM_PARTY=1` **and** `TONEARM_STORE=1`
  (`tonearm/routes/party.py`, `tonearm/sites/party.html`,
  `tests/test_party.py`).
- **Lyrics for devices** — `GET /api/playback/lyrics-now` returns the
  current line ±1 for the Tidbyt display; library tracks that simply have
  no lyrics now resolve quietly instead of 404-spamming the log.
- **Vendored CLI** — `scripts/tonearm-cli` ships the agent-facing client in
  the repo (#213).
- **Device status** — `GET /api/device/tidbyt/status` (renamed from
  `tidbyt-status`) carries the device snapshot incl. SSID for firmware
  0.4.28.

### Changed
- The PWA is now a daily listening workspace (party join, lyrics, library
  views), backed by a network-first service worker plus a build stamp so a
  stale shell cannot survive a deploy.
- `fastapi` exact pin 0.162.7 → 0.163.0 (#216); the OpenAPI contract gate
  confirmed the snapshot is unchanged, so the 1.0 surface still holds.
- Write surface is honest: ratings say when writes are disabled, and
  playlist creation surfaces its latency instead of looking hung (#213).

### Fixed
- `~/.config/tonearm/master-key.txt` (0600) is a real fallback for
  `TONEARM_API_KEY`, so a bare-metal install without an env secret still
  has a master identity; group/other-readable files are ignored with a
  warning (#210).
- Library view sorts by actually-recent-added; lyrics 404s quieted; the
  sidebar playlist list scrolls instead of squashing; the right-rail
  stylesheet block restored.
- CI: the new lyrics route is typed, and party pages/streams are exempt
  from the response-model conformance gate.

## [1.0.0-rc.1] — 2026-11-16 — The Candidate

The freeze candidate: same surface as v0.9.0, pinned and marked 1.0.
Per the roadmap, rc is **fixes only** — the deprecation registry is
empty (nothing announced in v0.8 died), so no route or shape changes
ride this train. From here until 1.0.0 final: bug fixes, docs, and the
live soak; the [freeze policy](docs/deprecation.md) owns the surface
after.

### Changed
- Surface pin `1.0.0-rc.1` — clients see `X-Tonearm-Surface: 1.0` and
  `/health` `surface: 1.0`, the signal that the contract of record is
  now the 1.0 train.

## [0.9.0] — 2026-11-16 — Install & Harness (Tidbyt stable)

Tidbyt Gen 2 support is now stable/released, and the install + offline
regression story lands for bare metal and CI.

### Added
- **Tidbyt Gen 2 firmware & device integration** (`firmware/tidbyt-nowplaying/`, `/api/device/tidbyt/*`): the dead-cloud pixel display becomes a tonearm
  now-playing screen, stream speaker, and gesture remote (1 tap toggle / 2
  taps next / 3 taps smart-back / hold playlist 1 / double hold playlist 2).
  ESPHome pinned 2025.8.0; device authenticates with its own revocable scoped
  key (OTA/log shipping/reporting/cmd polling endpoints).
- **Install script** (`scripts/install.sh`, #132): venv bootstrap, dependency
  install, 0700 Chrome profile dir, Chrome/audio-dep checks; safe to re-run.
- **systemd unit generator** (`scripts/systemd_unit.py`, #133): emits a user
  or system unit with proper detachment/restart policy, `XDG_RUNTIME_DIR`/
  pulse env for audio, non-root defaults, and explicit key/profile handling.
- **Fresh-VM runbook** (`docs/install.md`, #134): timed, documented proof path
  for bare-metal installs.
- **Offline route harness** (`tests/test_route_harness.py`,
  `scripts/harness_routes.py`, #53/#135/#136): fixture-driven regression over
  a mock server via plain urllib (no TestClient, no Chrome/Pulse/X, no Apple),
  runnable in CI/unittest against synthetic fixtures.
- **Live-vs-mock parity procedure** (`docs/harness-parity.md`, #137): manual
  spot-check guide to catch fixture/value/ordering rot the model checks can't.
- **Deploy docs: tunnel era** (`docs/deploy-tunnels.md`, #190): LAN vs
  Tailscale Serve (tailnet) vs Tailscale Funnel (public, SSE-safe) vs
  Cloudflare quick tunnels (pages work, SSE starved — avoid for live UI),
  including key-prompt flow notes.

> **Tag note:** `v0.9.0` points at `a725f58f`, which is not an ancestor of
> `main` — main's copy of the release commit is `3c26479a`, regenerated
> alongside the post-release CI fix (#207). The tagged tree and the shipped
> tree are identical (`git diff v0.9.0 8cc8e764` is empty), so nothing is
> missing from the release; only ancestry disagrees, and the tag stays as
> published rather than being force-moved.

## [0.8.0] — 2026-11-13 — The Freeze

The release where the API surface becomes a contract: documented
deprecation policy, enforced by CI. Docs site live; batch reads; the
catalog goes worldwide.

### Added
- **The freeze** (#50, #126–128): deprecation policy
  ([docs/deprecation.md](docs/deprecation.md)) — one minor cycle of
  `Deprecation:`/`Sunset:` headers, then the route dies; the pinnable
  surface marker (`/health` `surface` + `X-Tonearm-Surface`); the
  OpenAPI contract gate (CI diffs every PR against
  [api/openapi.json](api/openapi.json), breaking changes fail without
  the `api-breaking` label).
- **Batch reads** (#183): `POST /api/batch` — N reads in one round trip
  (a dashboard render was 5 tunnel round trips; now it's 1). Requests
  `{"requests": [{path, params}]}`, answers `[{status, body}]` with
  per-entry failure isolation; reads only, cap 10.
- **Multi-storefront catalog** (#184): `?storefront=` (validated ISO
  alpha-2) on every catalog route — regional charts, search,
  availability; library/me routes stay on the account's home
  storefront. Live-verified us/gb/de.
- **The docs site** (#129–131): mkdocs-material on GitHub Pages,
  deployed on release tags; the API reference generates from the
  OpenAPI snapshot with a route-coverage check; env table + field
  notes generate from this README.
- **CHANGELOG + notes automation** (#138): this file (keep-a-changelog)
  and `scripts/release_notes.py` (drafts from squash-merge history).
- **e2b sandbox template** (`sandbox/`): the full runtime (chrome,
  pulse, ffmpeg, Xvfb) as a 2 vCPU / 4GB sandbox template for safe
  development.

### Fixed
- Audio pipeline teardown: a duplicate `Pipeline.stop()` (smuggled in
  by the #162 rename) defeated the #177 process-group kill —
  parecord/ffmpeg lingered forever after the last stream listener
  left (#200).
- CDP deadlock: the renderer watchdog armed only on a READY MusicKit
  tab, so a renderer that died before first-ready wedged the whole API
  layer forever. The watchdog now arms when the websocket connects;
  CDP recv slices tightened to 5s (deadlines were overshooting ~60s)
  (#201).
- `TONEARM_CHROME_EXTRA` env: extra chrome args for constrained hosts.
- The passthrough route's operationId flip-flopped by hash order
  between processes (the contract gate's first catch, fixed at root).
- `fastapi` pinned exactly — schema output varies by patch version and
  the snapshot must not drift.

## [0.7.0] — 2026-11-13 — Multi-user

### Added
- **Multi-key auth** (#192): scoped keys (`read`/`write`) in a 0600
  hash-only registry, per-key 60s rate ceilings (429 + `Retry-After`),
  per-key SSE connection caps, per-key request metrics, and a
  `python3 -m tonearm keys` CLI. The master key keeps full access.
- **Audit trail** (#193): every authenticated mutation is recorded
  (store table + 1000-ring fallback), `GET /api/audit` master-only,
  bodies never logged.
- **Session truth in `/health`** (#194): `session: ok|expired|unknown` —
  a dead session reads 502 `session_expired` with a "run login" hint
  instead of lying healthy.
- Docker images on ghcr for 0.7.0, generated clients refreshed.

## [0.6.2] — 2026-11-13 — Live-session hardening

### Fixed
- CDP busy-storm: busy-waiters no longer close the shared websocket
  (they retry without touching the socket) (#174).
- Apple 429s map to `rate_limited` with `Retry-After` (#175).
- The release watcher skips stale boots and runs on a 180s time budget
  (#176); pipeline subprocesses die with the server (#177).
- Progress-proof plays: the history writer only records plays that
  actually progressed (#178).

## [0.6.1] / [0.6.0] — 2026-11-12 — Automation

### Added
- Webhooks + scheduled digest emails (#164)
- Multi-key groundwork and generated clients (#165, #166, #168)
- The release watcher, smart playlists, and Home Assistant recipes (#167)

## [0.5.x] — 2026-11-12 — Listening experience

### Added
- Queue management (`PUT /api/playback/queue`), opus/ogg formats,
  loudnorm, playhead-aligned joins (#152)

### Fixed
- The queue-reorder MusicKit dance, live-tested (#159)

## [0.4.0] — 2026-11-12 — Typed API & clients

### Added
- Pydantic response models on every JSON route (CI-enforced), the
  standard error envelope, generated TypeScript/Python clients (#195
  continues this), tarball releases.

## [0.3.0] — 2026-11-12 — Memory (the local store)

### Added
- Local SQLite store: library, plays (history writer), snapshots;
  `TONEARM_STORE=1`.

## [0.2.x] — 2026-11-12 — Bulletproof

### Added
- Read cache with single-flight coalescing, 429 backoff, watchdog,
  SSE live events.

## [0.1.0] — 2026-11-11 — First public release (as ampd)

### Added
- Playback control, library/catalog search, favorites, the demo page,
  audio streaming at `/api/audio/stream.mp3`.

[Unreleased]: https://github.com/CloudCompile/tonearm/compare/v1.0.0-rc.1...HEAD
[1.0.0-rc.1]: https://github.com/CloudCompile/tonearm/compare/v0.9.0...v1.0.0-rc.1
[0.9.0]: https://github.com/CloudCompile/tonearm/compare/v0.8.0...v0.9.0
[0.8.0]: https://github.com/CloudCompile/tonearm/compare/v0.7.0...v0.8.0
[0.7.0]: https://github.com/CloudCompile/tonearm/compare/v0.6.2...v0.7.0
[0.6.2]: https://github.com/CloudCompile/tonearm/compare/v0.6.1...v0.6.2
[0.6.1]: https://github.com/CloudCompile/tonearm/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/CloudCompile/tonearm/compare/v0.5.1...v0.6.0
[0.5.x]: https://github.com/CloudCompile/tonearm/compare/v0.4.0...v0.5.1
[0.4.0]: https://github.com/CloudCompile/tonearm/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/CloudCompile/tonearm/compare/v0.2.1...v0.3.0
[0.2.x]: https://github.com/CloudCompile/tonearm/compare/v0.1.0...v0.2.1
[0.1.0]: https://github.com/CloudCompile/tonearm/releases/tag/v0.1.0
