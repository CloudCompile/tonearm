"""Voice-control intent mapping (#187).

A voice assistant (Home Assistant Assist, an Alexa skill, a local whisper
box) sends one utterance — "play some ISOxo", "pause", "next", "play the
album Glass Arcade" — and gets back a structured action plus the catalog
result it resolved to. The mapping is deliberately small and deterministic:

  * transport verbs (play / pause / toggle / next / previous / shuffle /
    repeat / volume) map straight onto the playback surface;
  * "play <query>" searches the catalog and picks the best match, with an
    optional type hint ("the album X", "the playlist X", "the artist X");
  * "play <query> by <artist>" narrows the search to that artist;
  * anything else is reported as `unmatched` with the raw text, so the
    caller can ask the user to rephrase instead of guessing.

No LLM, no network beyond the normal catalog search — the same Apple
surface every other route uses, so mock mode and the route harness work
unchanged.
"""
import re

from . import musickit as mk
from .browser import BrowserError

# verbs that need no catalog lookup
TRANSPORT = {
    "pause": "pause",
    "stop": "pause",
    "resume": "play",
    "play": "play",
    "toggle": "toggle",
    "next": "next",
    "skip": "next",
    "skip song": "next",
    "previous": "previous",
    "back": "previous",
    "go back": "previous",
}

_TYPE_WORDS = {
    "song": "songs", "track": "songs", "tune": "songs",
    "album": "albums", "record": "albums", "lp": "albums",
    "artist": "artists", "band": "artists", "singer": "artists",
    "playlist": "playlists", "mix": "playlists",
}

_PLAY_RE = re.compile(
    r"^(?:hey\s+tonearm[,\s]+)?(?:please\s+)?(?:play|put\s+on|listen\s+to|"
    r"start)\s+(?:some\s+|the\s+)?(?P<rest>.+?)\s*$", re.I)
_BY_RE = re.compile(r"^(?P<what>.+?)\s+by\s+(?P<artist>.+?)\s*$", re.I)
_TYPE_RE = re.compile(
    r"^(?P<type>song|track|tune|album|record|lp|artist|band|singer|"
    r"playlist|mix)\s+(?:called\s+|named\s+)?(?P<what>.+?)\s*$", re.I)
_VOLUME_RE = re.compile(
    r"^(?:set\s+)?(?:the\s+)?volume\s+(?:to\s+)?(?P<v>\d{1,3})\s*%?$", re.I)
_SHUFFLE_RE = re.compile(r"^(?:shuffle|shuffle\s+(?P<mode>on|off))$", re.I)
_REPEAT_RE = re.compile(
    r"^(?:repeat|repeat\s+(?P<mode>off|one|all|song|playlist))$", re.I)


def _norm(text):
    return re.sub(r"\s+", " ", (text or "").strip().lower()).rstrip(".!?")


def parse(text):
    """Turn an utterance into an intent dict (pure; no Apple calls).

    Returns one of:
      {"intent": "transport", "command": "play"|"pause"|...}
      {"intent": "shuffle", "mode": "on"|"off"}
      {"intent": "repeat", "mode": 0|1|2}
      {"intent": "volume", "value": 0.0..1.0}
      {"intent": "play_query", "query": ..., "type": "songs"|..., "artist": ...}
      {"intent": "unmatched", "text": ...}
    """
    raw = (text or "").strip()
    t = _norm(raw)
    if not t:
        return {"intent": "unmatched", "text": raw}

    # transport verbs (exact, or "play <something>" handled below)
    if t in TRANSPORT:
        return {"intent": "transport", "command": TRANSPORT[t]}

    m = _SHUFFLE_RE.match(t)
    if m:
        mode = (m.group("mode") or "on").lower()
        return {"intent": "shuffle", "mode": "on" if mode == "on" else "off"}

    m = _REPEAT_RE.match(t)
    if m:
        mode = (m.group("mode") or "all").lower()
        value = {"off": 0, "one": 1, "song": 1, "all": 2,
                 "playlist": 2}.get(mode, 2)
        return {"intent": "repeat", "mode": value}

    m = _VOLUME_RE.match(t)
    if m:
        pct = max(0, min(100, int(m.group("v"))))
        return {"intent": "volume", "value": round(pct / 100.0, 2)}

    m = _PLAY_RE.match(t)
    if m:
        rest = m.group("rest").strip()
        kind = None
        tm = _TYPE_RE.match(rest)
        if tm:
            kind = _TYPE_WORDS[tm.group("type").lower()]
            rest = tm.group("what").strip()
        artist = None
        bm = _BY_RE.match(rest)
        if bm:
            rest, artist = bm.group("what").strip(), bm.group("artist").strip()
        if not rest:
            return {"intent": "unmatched", "text": raw}
        return {"intent": "play_query", "query": rest,
                "type": kind or "songs", "artist": artist}

    return {"intent": "unmatched", "text": raw}


def _search(term, types, limit=10):
    """Catalog search via the same amp-api surface as /api/catalog/search."""
    import urllib.parse
    data = mk.api_music(
        f"/v1/catalog/us/search?term={urllib.parse.quote(term)}"
        f"&types={types}&limit={limit}")
    out = {}
    for kind, group in (data.get("results", {}) or {}).items():
        out[kind] = [mk.item_row(t) for t in group.get("data", [])]
    return out


def _pick(results, kind, artist=None):
    """Best match for a voice query: prefer exact/prefix name matches, and
    when an artist was spoken ("... by X") prefer rows by that artist."""
    rows = results.get(kind) or []
    if not rows:
        return None
    if artist:
        want = artist.lower()
        by_artist = [r for r in rows
                     if want in str(r.get("artist") or "").lower()
                     or want in str(r.get("name") or "").lower()]
        if by_artist:
            rows = by_artist
    return rows[0]


def resolve(text, execute=True):
    """Parse + resolve an utterance. With execute=True, playback intents are
    performed and the result says what happened; with execute=False it is a
    dry run (what would play) for previews and tests."""
    intent = parse(text)
    kind = intent["intent"]
    out = {"text": text, "intent": kind, "executed": False,
           "action": None, "result": None, "error": None}

    try:
        if kind == "transport":
            out["action"] = {"type": "transport", "command": intent["command"]}
            if execute:
                mk.playback_command(intent["command"])
                out["executed"] = True
            out["result"] = {"command": intent["command"]}
            return out

        if kind == "shuffle":
            out["action"] = {"type": "shuffle", "mode": intent["mode"]}
            if execute:
                mk.set_playback_property("shuffle", intent["mode"])
                out["executed"] = True
            out["result"] = {"shuffle": intent["mode"]}
            return out

        if kind == "repeat":
            out["action"] = {"type": "repeat", "mode": intent["mode"]}
            if execute:
                mk.set_playback_property("repeat", intent["mode"])
                out["executed"] = True
            out["result"] = {"repeat": intent["mode"]}
            return out

        if kind == "volume":
            out["action"] = {"type": "volume", "value": intent["value"]}
            if execute:
                mk.set_playback_property("volume", intent["value"])
                out["executed"] = True
            out["result"] = {"volume": intent["value"]}
            return out

        if kind == "play_query":
            want = intent["type"]
            # search the requested type first, then fall back to songs
            results = _search(intent["query"], want)
            picked = _pick(results, want, intent.get("artist"))
            if picked is None and want != "songs":
                results = _search(intent["query"], "songs")
                picked = _pick(results, "songs", intent.get("artist"))
                if picked is not None:
                    want = "songs"
            if picked is None:
                out["error"] = f"no {want} matched {intent['query']!r}"
                out["result"] = {"query": intent["query"], "type": want,
                                 "matches": []}
                return out
            out["result"] = {"query": intent["query"], "type": want,
                             "matches": results.get(want, [])[:5],
                             "picked": picked}
            if want == "songs":
                pid = picked.get("id")
                if not pid:
                    out["error"] = "matched song has no id"
                    return out
                out["action"] = {"type": "play_song", "id": pid}
                if execute:
                    mk.play_song(pid)
                    out["executed"] = True
            elif want in ("albums", "playlists"):
                # play_collection takes singular kind names
                singular = "album" if want == "albums" else "playlist"
                pid = picked.get("id")
                if not pid:
                    out["error"] = f"matched {singular} has no id"
                    return out
                out["action"] = {"type": "play_collection",
                                 "kind": singular, "id": pid}
                if execute:
                    mk.play_collection(singular, pid)
                    out["executed"] = True
            else:
                # artists: play the top song by that artist
                artist_name = picked.get("name") or intent["query"]
                songs = _search(artist_name, "songs")
                song = _pick(songs, "songs", artist_name)
                if song is None:
                    out["error"] = f"no songs found for artist {artist_name!r}"
                    return out
                out["result"]["picked_song"] = song
                sid = song.get("id")
                if not sid:
                    out["error"] = "matched song has no id"
                    return out
                out["action"] = {"type": "play_song", "id": sid}
                if execute:
                    mk.play_song(sid)
                    out["executed"] = True
            return out

        out["error"] = "could not map utterance to an action"
        return out
    except BrowserError as e:
        out["error"] = str(e)
        return out
