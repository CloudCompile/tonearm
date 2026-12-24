"""Jellyfin / Plex metadata bridge (#185).

The local store's `library` rows carry Apple's metadata; a self-hosted
Jellyfin or Plex server knows the same tracks with richer tags (genres,
duration, file paths). This module is the opt-in, read-only enrichment
path:

  * OFF by default. Nothing here runs unless TONEARM_JELLYFIN_URL or
    TONEARM_PLEX_URL is set (and TONEARM_BRIDGE=1 is not required — the
    URL is the opt-in, matching the webhook/watcher pattern).
  * stdlib only (urllib) — no new dependencies.
  * Matching is by normalized (artist, title) with a normalized
    (album, title) fallback; unmatched rows are reported, never guessed.
  * Enriched fields land in the store's `track_metadata` table (schema
    v5), keyed by library_id. The raw Apple `attributes` blob is never
    modified — enrichment is additive, like every other typed accessor.
  * The reverse direction (tonearm as a metadata source) needs no code:
    /api/playback/now-playing, /api/history/* and the webhook events are
    already the surfaces a Jellyfin/Plex plugin or Home Assistant polls.
"""
import html
import json
import logging
import re
import urllib.parse
import urllib.request

from .config import config

log = logging.getLogger("tonearm.bridge")

# Jellyfin's public API key header (also accepted as ?api_key=)
JELLYFIN_TOKEN_HEADER = "X-Emby-Token"
# Plex's token header
PLEX_TOKEN_HEADER = "X-Plex-Token"


def _norm(s):
    """Case/punctuation-insensitive key for fuzzy title matching."""
    return re.sub(r"[^a-z0-9]+", " ", (s or "").lower()).strip()


def match_key(artist, title):
    return (_norm(artist), _norm(title))


def _get_json(url, headers=None, timeout=15):
    req = urllib.request.Request(url, headers=headers or {})
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return json.loads(r.read().decode("utf-8", "replace"))


def _get_xml(url, headers=None, timeout=15):
    req = urllib.request.Request(url, headers=headers or {})
    with urllib.request.urlopen(req, timeout=timeout) as r:
        return r.read().decode("utf-8", "replace")


# --------------------------------------------------------------- Jellyfin

def jellyfin_items(base_url, api_key, timeout=15, page_size=1000,
                   max_pages=100):
    """All audio items from a Jellyfin server, normalized to bridge rows.

    Pages with StartIndex until the server returns nothing new: a server
    that caps its page size below `page_size` still yields the whole
    library, and a server that ignores StartIndex (or a fake in tests)
    stops on the first repeated id instead of looping."""
    base = base_url.rstrip("/")
    out, seen = [], set()
    for page in range(max_pages):
        q = urllib.parse.urlencode({
            "IncludeItemTypes": "Audio",
            "Recursive": "true",
            "Fields": "Genres,MediaSources,Path,ProviderIds,DateCreated",
            "Limit": str(page_size),
            "StartIndex": str(page * page_size),
        })
        data = _get_json(f"{base}/Items?{q}",
                         {JELLYFIN_TOKEN_HEADER: api_key}, timeout)
        items = data.get("Items") or []
        if not items:
            break
        fresh = 0
        for it in items:
            sid = it.get("Id")
            if sid is not None and sid in seen:
                continue
            if sid is not None:
                seen.add(sid)
            fresh += 1
            out.append({
                "source": "jellyfin",
                "source_id": sid,
                "title": it.get("Name"),
                "artist": (", ".join(it.get("Artists") or [])
                           or it.get("AlbumArtist") or None),
                "album": it.get("Album"),
                "genres": it.get("Genres") or [],
                "duration_ms": (int(it["RunTimeTicks"]) // 10000
                                if it.get("RunTimeTicks") else None),
                "path": it.get("Path"),
                "raw": it,
            })
        if fresh == 0:
            break
    return out


# ------------------------------------------------------------------- Plex

def _plex_attr(tag, name, default=None):
    # word boundary so `key` never matches `parentKey`; XML entities decoded
    m = re.search(rf'(?:^|\s){re.escape(name)}="([^"]*)"', tag)
    return html.unescape(m.group(1)) if m else default


def plex_items(base_url, token, timeout=15):
    """All music tracks from a Plex server (XML response), normalized."""
    base = base_url.rstrip("/")
    url = f"{base}/library/sections"
    xml = _get_xml(url, {PLEX_TOKEN_HEADER: token}, timeout)
    out = []
    for sec in re.findall(r"<Directory\b[^>]*>", xml):
        if _plex_attr(sec, "type") != "artist":
            continue
        key = _plex_attr(sec, "key")
        if not key:
            continue
        tracks_xml = _get_xml(
            f"{base}/library/sections/{key}/all?type=10",
            {PLEX_TOKEN_HEADER: token}, timeout)
        for t in re.findall(r"<Track\b[^>]*>", tracks_xml):
            out.append({
                "source": "plex",
                "source_id": _plex_attr(t, "ratingKey"),
                "title": _plex_attr(t, "title"),
                "artist": _plex_attr(t, "grandparentTitle")
                or _plex_attr(t, "originalTitle"),
                "album": _plex_attr(t, "parentTitle"),
                "genres": [],
                "duration_ms": (int(_plex_attr(t, "duration"))
                                if _plex_attr(t, "duration") else None),
                "path": None,
                "raw": {k: html.unescape(v) for k, v in
                        re.findall(r'(\w+)="([^"]*)"', t)},
            })
    return out


# ------------------------------------------------------------- enrichment

def fetch_all():
    """Fetch from every configured source. Returns (rows, errors)."""
    rows, errors = [], []
    if config.jellyfin_url:
        try:
            rows.extend(jellyfin_items(config.jellyfin_url,
                                       config.jellyfin_api_key,
                                       config.bridge_timeout))
        except Exception as e:
            errors.append({"source": "jellyfin", "error": str(e)})
    if config.plex_url:
        try:
            rows.extend(plex_items(config.plex_url, config.plex_token,
                                   config.bridge_timeout))
        except Exception as e:
            errors.append({"source": "plex", "error": str(e)})
    return rows, errors


def enrich(store, rows=None):
    """Match bridge rows against the store's library and persist the
    enriched metadata. Returns a report dict (counts + unmatched)."""
    if rows is None:
        rows, errors = fetch_all()
    else:
        errors = []
    index = {}
    album_index = {}
    for r in rows:
        if not _norm(r.get("title")):
            continue  # a titleless row would match every titleless row
        index.setdefault(match_key(r.get("artist"), r.get("title")),
                         []).append(r)
        album_index.setdefault(match_key(r.get("album"), r.get("title")),
                               []).append(r)
    library = store.library_rows()
    matched, unmatched = 0, []
    for lib in library:
        title = _norm(lib.get("name"))
        hit = index.get(match_key(lib.get("artist"), lib.get("name"))) \
            if title else None
        if not hit and title:
            # fallback: album + title (compilations / featured artists)
            key2 = match_key(lib.get("album"), lib.get("name"))
            hit = album_index.get(key2)
        if not hit:
            unmatched.append({"library_id": lib["library_id"],
                              "name": lib.get("name"),
                              "artist": lib.get("artist")})
            continue
        src = hit[0]
        store.upsert_track_metadata(
            lib["library_id"], source=src["source"],
            source_id=src.get("source_id"), genres=src.get("genres") or [],
            duration_ms=src.get("duration_ms"), path=src.get("path"),
            raw=src.get("raw"))
        matched += 1
    return {"sources": sorted({r["source"] for r in rows}),
            "fetched": len(rows), "library": len(library),
            "matched": matched, "unmatched": unmatched[:100],
            "unmatched_count": len(unmatched), "errors": errors}
