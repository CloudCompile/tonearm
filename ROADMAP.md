# Roadmap

How this list thinks:

* tonearm rides **undocumented surfaces**. Apple can change any of them without
  notice — items touching them carry a *verify live* gate before build.
* **Effort**: S (< day) · M (days) · L (a week+). **Priority**: P0 (next
  phase) · P1 (soon) · P2 (when it's fun).
* Nothing here circumvents DRM or exceeds the logged-in session's
  entitlements — see [Non-goals](#non-goals).

Shipped in v0.1: full read surface (library/catalog/personal/favorites,
lyrics, hints, export), playback with queue + settings round-trips, SSE
state streaming, live audio streaming, write ops (favorites, ratings,
library, playlist lifecycle), net-zero-tested sweeps, Docker + deploy
guides, live test suite, CI.

---

## v0.2 — Bulletproof

*Reliability and operations. The server must survive Apple's flakiness and
its own renderer.*

- [x] **Renderer watchdog** — proactively ping the tab; on stall, recycle it
      and hot-recover instead of waiting for the next call to fail `M P0`
- [x] **Read cache + request coalescing** — TTL cache for library/catalog
      GETs, identical in-flight reads collapse into one CDP eval, mutations
      bust by key `M P0`
- [x] **Docker HEALTHCHECK** wired to `/health` + restart-policy guidance in
      the deploy guides `S P0`
- [x] **Non-localhost warning** — refuse (or warn loudly) when binding
      0.0.0.0 without `TONEARM_API_KEY` `S P0`
- [x] **Prometheus `/metrics`** — eval latency histogram, renderer-stall
      counter, Apple 4xx/5xx rates, stream listeners, queue depth `S P1`
- [x] **ARM64 images** — buildx multi-arch for RPi / Apple Silicon `S P1`
- [x] **`/api/debug` surface** — last-N CDP calls with durations, current
      tab URL, renderer health snapshot `S P1`
- [x] **Apple 429/backoff handling** in the in-page fetch layer `M P1`

## v0.3 — Memory

*Persistence. Apple's API forgets; tonearm shouldn't.*

- [x] **Backup/restore** — recreate playlists from `/api/library/export`
      (the missing half; export is already a complete restore reference) `M P0`
- [x] **Local SQLite store (opt-in)** — durable play history (poll
      now-playing), library snapshot, sync state `L P0`
- [x] **Incremental library sync + `GET /api/library/diff?since=`** —
      return only rows changed since a timestamp `M P1`
- [x] **Recently-played archive** — Apple only ever returns ~20 items;
      keep everything from here on `S P1`
- [x] **Scheduled exports** — cron inside the container, retention policy `S P1`
- [x] **Listening stats** — top artists/tracks/plays per day/week/all-time
      from the local store `M P2`

## v0.4 — Typed API & clients

*The OpenAPI page currently lies by omission (untyped dicts). Make it truth.*

- [x] **Pydantic response models for every route** — real schema, real
      validation `L P0`
- [x] **Generated clients** — TypeScript + Python, published from CI `M P1`
- [x] **Standard error envelope** — `{error: {code, hint}}` everywhere, with
      a table in the README `S P1`
- [x] **Mock server mode** — seeded synthetic fixtures so UI devs never need
      an Apple account `M P1`

## v0.5 — Listening experience

*For the UI at home.* **Shipped in v0.5.0.**

- [x] **Proper web UI (PWA)** — library browse, search, queue drag, synced
      lyrics; the demo was a proof, this is a product `L P0`
- [x] **Synced-lyrics contract** — pair `/catalog/songs/{id}/lyrics` lines
      with the SSE playhead; publish the client recipe `S P0`
- [x] **Audio options** — opus/ogg in addition to mp3, bitrate profiles,
      loudness normalization `M P1`
- [x] **OBS overlay endpoint** — now-playing as JSON/text for streamers `S P2`
- [x] **Per-listener join offset** — audio clients start at the current
      playhead instead of wherever the encoder ring is `M P2`
- [x] **Discord Rich Presence bridge** — now-playing as activity status `M P2`
- [x] **Last.fm scrobble bridge** — opt-in, from the local history store `M P2`

## v0.6 — Automation

*Apple has no webhooks. tonearm can be the webhook.* **Shipped in v0.6.0.**

- [x] **Outbound webhooks** — POST events (track change, heart, playlist
      mutation, stall-recovered) to user-configured URLs, with retries `M P0`
      `tonearm/webhooks.py` · `/api/webhooks` · `TONEARM_WEBHOOKS=1`.
      At-least-once delivery, backoff 2s/10s/30s/120s/600s, non-retryable 4xx
      dead-letter, optional HMAC-SHA256 signing (`X-Tonearm-Signature`).
      Producers ride existing state only: the stream-hook buffer, write
      routes, the watchdog, the snapshot walk — zero new eval kinds.
- [x] **Scheduled sweep digests** — dry-run dedupe/never-played reports to a
      webhook on a schedule `S P1` — `tonearm/digest.py` ·
      `TONEARM_DIGEST_INTERVAL` (needs webhooks); on-demand twin at
      `GET /api/write/sweeps/digest`. One walk feeds both reports.
- [x] **New-release watcher** — poll library artists, notify + optionally
      auto-add to a playlist `M P1` — `tonearm/watcher.py` ·
      `/api/watcher` · `TONEARM_WATCHER=1` (daily,
      `TONEARM_WATCHER_INTERVAL`). Bounded passes, stall-gated,
      single-flight; per-artist mapping + last-seen-release state in the
      store (v2 migration); the first pass is a silent baseline;
      auto-add (#108) rides `TONEARM_WATCHER_PLAYLIST` + the writes gate.
      *Still gated on live verification:* the library→catalog artist
      mapping is implemented as strict name search (the one documented
      surface) but remains UNVERIFIED against a real Apple account —
      run a manual `POST /api/watcher/refresh` and check mapped/unmapped
      on `GET /api/watcher` after a live login before trusting it.
- [x] **Smart-playlist engine** — rule sets ("added after X, artist in Y")
      materialized as live playlists `L P2` — `tonearm/smartlists.py` ·
      `/api/smartlists` · `TONEARM_SMARTLIST_INTERVAL`. Evaluation is
      local-only (store rows + play archive, both id spaces); rules
      validated at create (400 on junk, never a silent empty list);
      materialization = find-or-create + ONE full-list PUT
      (`TONEARM_ENABLE_WRITES` gated, per-list refresh floor).
- [x] **Home Assistant recipes** — media_player-style integration examples
      `S P2` — `docs/ha-recipes.md` (webhook-triggered automations both
      directions + rest_command transport + a polled now-playing sensor).

## v0.7 — Multi-user

*Carefully. One Apple session is one stream — by design, not by accident.*
**Shipped in v0.7.0.**

- [x] **Multi-key auth with scopes** — `read` keys for friends' UIs, `write`
      keys for yours; per-key rate ceilings `M P0`
      (#46, #114–#119: keys file + hashing, scope enforcement, ceilings,
      key CLI, SSE caps, metrics/tests)
- [x] **Per-key audit log** — who did what, exportable `S P1` (#47, #120)
- [x] **Session-expiry UX** — `/health` carries `session: ok | expired`
      (a dead session must say "run `python -m tonearm login`", not
      403 everywhere) `S P1` (#189, found live)

*Party mode and multi-account were planned here and didn't make 0.7.0:
party shipped after rc (below, in 1.0.0), multi-account is parked in
[Moonshots](#moonshots--unscheduled).*

## v0.8.0 — Freeze & Docs

*The schema becomes a contract of record, and the docs stop living in a
chat log. Surface additions land HERE or wait for 1.x.*

- [x] **API freeze** — deprecation policy (one minor cycle, Sunset
      header) `S P0` (#50, #126) · Sunset middleware + surface version
      marker `S P1` (#127) · OpenAPI diff gate in CI `M P1` (#128)
- [x] **Docs site** — mkdocs on GitHub Pages, endpoint reference generated
      from the typed schemas `M P1` (#51, #129–#131: skeleton, generated
      reference + route-coverage check, field notes migrated in)
- [x] **CHANGELOG.md + release-notes automation** `S P1` (#138)
- [x] **Batch endpoint** — one POST answering N GETs (Ledger today = 5
      round-trips) `S P2` (#183 — reads only, rides the read cache)
- [x] **Multi-storefront** — region as a validated param; the hardcoded
      `us` retires `M P2` (#184, verify live with a non-us storefront)

## v0.9.0 — Install & Harness

*Works on a fresh VM, tested without an Apple account in CI.*

- [x] **Install script + systemd generator** — bare-metal in one command
      `S P1` (#52, #132–#134: script, unit generator, the fresh-VM
      runbook test — the actual proof)
- [x] **Recorded-fixture offline harness in CI** — the live suite stays
      manual; CI gains fixture-driven regression coverage `M P1`
      (#53, #135–#137: runner, corpus + conformance diff, live-vs-mock
      parity checks)
- [x] **Deploy docs: the tunnel era** — funnel vs quick tunnel vs LAN
      (quick tunnels starve SSE; funnels don't — found live) `S P1` (#190)
- [x] **ESP32 now-playing display recipe** — shipped as the Tidbyt Gen 2
      firmware integration (v0.9.0) `S P2` (#186)

**Shipped in v0.9.0** — the install/harness umbrellas (#52, #53) closed on
their sub-issues (#132–#137); the two P2s (#185, #187) moved to Moonshots.

## v1.0.0 — rc & soak

*Feature freeze is the feature.*

- [x] **`v1.0.0-rc.1`** — fixes only; the deprecation cycles from v0.8
      run; the live install soaks it for real (this box); docs get their
      final pass `S P0`
- [x] **`v1.0.0`** — when the surface is stable, documented, backed up,
      and observable. The freeze policy owns everything after.
- [x] **Party mode** — shared queue with voting on the one session; landed
      on `main` after `v1.0.0-rc.1`, so it ships in 1.0.0. Invite-only
      guests with party-only keys, catalog-only suggestions, votes, the
      vote leader slotted by `playNext` near track end, caps and
      store-backed state `L P2` (#49, #123–#125)
- [x] **CDP eval priorities** — playback evals never queue behind a
      background walk `M P2` (#188 — `PriorityLock` in `tonearm/browser.py`:
      playback > user reads/writes > background walks, FIFO within a
      priority, reentrant same-thread; the websocket stays serialized, only
      the waiters are reordered. `Browser.call`/`eval` take `priority`;
      `musickit` playback helpers default to PLAYBACK, reads to USER;
      snapshot/history/exporter/watcher/digest/smartlists/webhooks/lastfm
      walks pass BACKGROUND. `/api/debug` recent calls carry `priority`.)

*(Moonshots graduated: batch endpoint, multi-storefront, the bridges and
recipes — all scheduled above. New moonshots land here when they show up.)*

## Moonshots — unscheduled

*No agreed design, no release target. A spike earns a versioned milestone.*
GitHub milestone: `Moonshots — unscheduled`.

- [x] **Jellyfin/Plex metadata bridge** — enrich the store's rows with
      Jellyfin/Plex metadata, or expose tonearm's now-playing/history to
      them as a metadata source `L P2` (#185 — `tonearm/bridge.py`,
      `/api/bridge/*`, store schema v5 `track_metadata`, opt-in
      `TONEARM_JELLYFIN_URL` / `TONEARM_PLEX_URL`; findings + matching
      rules in `docs/bridge.md`)
- [x] **Multi-account support** — a second Apple profile. Transferred from
      v0.7: the CDP layer's one-persistent-tab flatness is load-bearing,
      each account needs its own sink + pipeline `L P2` (#48, #121–#122 —
      spike outcome: **run two instances**; per-instance profile/CDP/port/
      sink/store/keys recipe in `docs/multi-account.md`. #122's in-process
      selector header was gated on the spike greenlighting and is not
      built.)
- [x] **Voice-control skill** — "play some ISOxo" via a voice assistant.
      `M P2` (#187 — `POST /api/voice/command` maps transport verbs,
      shuffle/repeat/volume and "play <query>" (album/playlist/artist/by
      artist) onto catalog search + playback; `tonearm/voice.py` is the
      deterministic parser, `execute: false` is a dry run; HA Assist /
      Alexa / local whisper wiring in `docs/ha-recipes.md` §6)

## Non-goals

* **DRM circumvention or downloading.** The audio stream is a live pipe of
  the user's own entitled session — not a downloader, and never will be.
* **Multi-stream sharing.** One Apple session = one audible stream. That's a
  ToS-respecting property, not a limitation.
* **Scraping beyond the session's entitlements** or impersonating official
  Apple clients.
* **Being a product.** tonearm is a personal tool that happens to be public.
