"""Dev-only fixture sets for UI stress testing (the break-ui workflow).

Mounted only when `TONEARM_MOCK=1`, and only through `routes/dev.py`: a
production process never imports this. The data enters exactly where real data
does — the party tables in the local store — so the console renders it through
the same code path as a live party.

Every value here is either the length the API itself accepts (party name 80,
guest name 40, catalog id 100, 20 guests + host, 100 suggestions, 10 votes per
guest) or a real-world shape a music library actually produces (CJK, RTL,
emoji, diacritics, a collab credit list, an Apple artwork URL that 404s).
"""
import hashlib
import secrets
import time

FIXTURE_SETS = ("demo", "worst", "empty", "one", "many")
PARTY_ID = "party_breakui"

# guest names: lengths and scripts a real guest list produces, capped at the
# 40 characters POST /api/party/join accepts
WORST_GUESTS = [
    "Aleksandra Wiśniewska-Kowalczyk",
    "Đặng Thị Ngọc Hân",
    "Christopher Alexander Montgomery III",
    "Seán O'Brien-Ó Súilleabháin",
    "Alexandria Konstantinopolous-Wettstein",   # 40 — the column's limit
    "María José de la Cruz y Fernández",
    "نور الهدى عبد الرحمن",
    "王秀英",
    "👩🏽‍💻 Priya",
    "🦊 Fox",
    "BRENDAN O'CONNOR-MCMAHON-SMITH",
    "Jo",
    "J",
    "Sam  Lee",
    "Ana",
    "Tom",
    "Priya",
    "卢卡斯",
    "Mikkel Østergaard",
    "Zoë",
]

DEMO_GUESTS = ["Jo", "Priya", "Sam"]

BROKEN_ARTWORK = "http://127.0.0.1:9/never-loads/{w}x{h}bb.jpg"

# (title, artist, artwork) — the title is what the console renders as the line
WORST_SUGGESTIONS = [
    ("Dancing with the Devil in the Pale Moonlight (feat. Someone, Someone "
     "Else & Another Person) [Extended Club Mix / Radio Edit] (Remastered "
     "2024 Digital Deluxe Edition)", "Artist One, Artist Two, Artist Three, "
     "Artist Four, Artist Five", None),
    ("bartholomew.fitzgerald@northwind-industries-holdings.example.com",
     "bartholomew.fitzgerald@northwind-industries-holdings.example.com",
     BROKEN_ARTWORK),
    ("夜に駆ける", "YOASOBI", None),
    ("أغنية الحب", "فيروز", None),
    ("🦊 Fox", "👩🏽‍💻 Priya", None),
    ("<script>alert(1)</script>", "&amp; <b>bold</b>", None),
    ("Untitled", None, None),
    ("OK", "Jo", None),
]

DEMO_SUGGESTIONS = [
    ("Long Division", "Mock Artist 1", None),
    ("Night Bus", "Mock Artist 2", None),
    ("Deep Focus", "Mock Artist 3", None),
]


def _digest(value):
    return hashlib.sha256(value.encode()).hexdigest()


def reset(store):
    """Drop anything an earlier fixture run left behind."""
    with store._lock:
        conn = store._require_conn()
        conn.execute("DELETE FROM party_votes WHERE suggestion_id IN "
                     "(SELECT id FROM party_suggestions WHERE party_id=?)",
                     (PARTY_ID,))
        conn.execute("DELETE FROM party_suggestions WHERE party_id=?", (PARTY_ID,))
        conn.execute("DELETE FROM party_guests WHERE party_id=?", (PARTY_ID,))
        conn.execute("DELETE FROM parties WHERE id=?", (PARTY_ID,))
        conn.commit()


def seed(store, which="worst", host_key_id="master"):
    """Write one fixture set into the store and return a summary."""
    if which not in FIXTURE_SETS:
        raise ValueError(f"unknown fixture set {which!r}; "
                         f"valid: {list(FIXTURE_SETS)}")
    reset(store)

    name = {
        "demo": "Friday listening party",
        "worst": "Aleksandra's 40th — bring one song each, we start at eight "
                 "and the queue closes when the pizza does",
        "empty": "Nobody here yet",
        "one": "Party of one",
        "many": "The whole group chat",
    }[which]

    invite = secrets.token_urlsafe(24)
    store.party_create(PARTY_ID, _digest(invite), name[:80], host_key_id)

    guests = {
        "demo": DEMO_GUESTS,
        "worst": WORST_GUESTS,
        "empty": [],
        "one": ["Jo"],
        "many": WORST_GUESTS,
    }[which]
    guest_ids = []
    for i, guest_name in enumerate(guests):
        gid = f"guest_fix{i:02d}"
        store.party_join(PARTY_ID, gid, _digest(secrets.token_urlsafe(16)),
                         guest_name)
        guest_ids.append(gid)

    suggestions = {
        "demo": DEMO_SUGGESTIONS,
        "worst": WORST_SUGGESTIONS,
        "empty": [],
        "one": [("A", "Jo", None)],
        "many": WORST_SUGGESTIONS * 12 + [("Encore", "Tom", None)],
    }[which]

    suggestion_ids = []
    for i, (title, artist, artwork) in enumerate(suggestions):
        if not guest_ids:
            break
        made = store.party_suggest(PARTY_ID, guest_ids[i % len(guest_ids)],
                                   f"catalog{i:03d}", title, artist, artwork)
        if made is None:                      # party closed under us
            break
        suggestion_ids.append(made[0])

    # votes: one song carries every guest's vote (the realistic ceiling), one a
    # single vote, the rest none
    if suggestion_ids and guest_ids:
        for gid in guest_ids:
            store.party_vote(PARTY_ID, suggestion_ids[0], gid)
        if len(suggestion_ids) > 1 and len(guest_ids) > 1:
            store.party_vote(PARTY_ID, suggestion_ids[1], guest_ids[0])

    return {"set": which, "party_id": PARTY_ID, "invite": invite,
            "guests": len(guests), "suggestions": len(suggestion_ids),
            "seeded_at": time.time()}
