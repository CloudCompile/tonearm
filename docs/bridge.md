# Jellyfin / Plex metadata bridge (#185)

The local store's `library` rows carry Apple's metadata. A self-hosted
Jellyfin or Plex server knows the same tracks with richer tags (genres,
bitrate, codec, file path). The bridge is an **opt-in, read-only**
enrichment path in both directions:

1. **Jellyfin/Plex → tonearm**: fetch the server's music library, match
   rows to the store's library by normalized `(artist, title)` (with an
   `(album, title)` fallback), and persist the enriched fields in the
   store's `track_metadata` table (schema v5).
2. **tonearm → Jellyfin/Plex** (or any metadata consumer): no new code —
   `/api/playback/now-playing`, `/api/history/*`, `/api/library/*` and the
   webhook events are already the surfaces a plugin or Home Assistant
   polls. The bridge never writes back to Jellyfin/Plex.

## Configuration

| Variable | Default | Meaning |
|---|---|---|
| `TONEARM_JELLYFIN_URL` | *(unset)* | Jellyfin base URL, e.g. `http://jellyfin:8096` |
| `TONEARM_JELLYFIN_API_KEY` | *(unset)* | Jellyfin API key (sent as `X-Emby-Token`) |
| `TONEARM_PLEX_URL` | *(unset)* | Plex base URL, e.g. `http://plex:32400` |
| `TONEARM_PLEX_TOKEN` | *(unset)* | Plex token (sent as `X-Plex-Token`) |
| `TONEARM_BRIDGE_TIMEOUT` | `15` | per-request timeout, seconds |

Setting either URL is the opt-in; with neither set every bridge route
answers `501 bridge_disabled`. The store must be on (`TONEARM_STORE=1`) —
otherwise the routes answer `501 store_disabled`.

## API

| Route | What it does |
|---|---|
| `GET /api/bridge/status` | configured sources + enriched row count |
| `POST /api/bridge/sync` | fetch from configured servers, match, persist; returns counts + unmatched sample + per-source errors |
| `GET /api/bridge/library?limit=&offset=` | library rows left-joined with bridge metadata |

```bash
curl -X POST http://tonearm:8188/api/bridge/sync \
  -H 'Authorization: Bearer <TONEARM_API_KEY>'
# -> {"sources": ["jellyfin"], "fetched": 412, "library": 390,
#     "matched": 301, "unmatched_count": 89, "errors": []}
```

## Matching rules

* Keys are normalized: lowercase, punctuation collapsed to spaces.
* Primary key `(artist, title)`; fallback `(album, title)` for
  compilations and featured-artist rows.
* Unmatched rows are reported, never guessed. A row that matches is
  upserted into `track_metadata` keyed by `library_id`; the library
  table's raw Apple `attributes` blob is never modified.

## Research spike notes

* **Why enrichment and not a full sync?** Apple's library is the source of
  truth for what is playable in the session; Jellyfin/Plex is a metadata
  source. Copying rows in either direction would create a second identity
  space to reconcile.
* **Why stdlib only?** The bridge is two HTTP GETs and a JSON/XML parse;
  no new dependency is justified for an opt-in feature.
* **Plex XML**: Plex's JSON API needs `Accept: application/json` and a
  different shape per server version; the XML `library/sections` walk is
  the stable surface across versions.
* **Scheduling**: sync is manual (`POST /api/bridge/sync`) for now — a
  periodic sync would be a one-line scheduler once a real server is in
  use; the spike did not want to add a background walk to the eval lock
  without live data.
