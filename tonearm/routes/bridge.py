"""Jellyfin / Plex metadata bridge routes (#185).

GET  /api/bridge/status        — configured sources + enriched row count
POST /api/bridge/sync          — fetch from configured servers, match
                                 against the store's library, persist
GET  /api/bridge/library       — library rows joined with bridge metadata

Every route answers 501 honestly when the bridge is not configured
(TONEARM_JELLYFIN_URL / TONEARM_PLEX_URL unset) or the store is off.
"""
from fastapi import APIRouter

from .. import bridge
from ..config import config
from ..errors import ApiError
from ..models import BridgeLibrary, BridgeStatus, BridgeSyncResult
from ..store import StoreDisabled, store

router = APIRouter(prefix="/bridge", tags=["bridge (Jellyfin/Plex)"])


def _require_bridge():
    if not config.bridge_enabled:
        raise ApiError(501, "bridge_disabled",
                       "no Jellyfin/Plex server configured — set "
                       "TONEARM_JELLYFIN_URL or TONEARM_PLEX_URL")


@router.get("/status", response_model=BridgeStatus)
def status():
    _require_bridge()
    try:
        count = store.track_metadata_count()
    except StoreDisabled as e:
        raise ApiError(501, "store_disabled", str(e))
    return {"enabled": True,
            "sources": {"jellyfin": bool(config.jellyfin_url),
                        "plex": bool(config.plex_url)},
            "enriched": count}


@router.post("/sync", response_model=BridgeSyncResult)
def sync():
    _require_bridge()
    try:
        store.library_count()
    except StoreDisabled as e:
        raise ApiError(501, "store_disabled", str(e))
    rows, errors = bridge.fetch_all()
    report = bridge.enrich(store, rows=rows)
    report["errors"] = errors + report.get("errors", [])
    return report


@router.get("/library", response_model=BridgeLibrary)
def library(limit: int = 100, offset: int = 0):
    _require_bridge()
    try:
        items = store.library_with_metadata(limit=max(0, min(limit, 1000)),
                                            offset=max(offset, 0))
        total = store.library_count()
    except StoreDisabled as e:
        raise ApiError(501, "store_disabled", str(e))
    return {"items": items, "count": len(items), "total": total}
