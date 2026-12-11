"""Dev-only endpoints for UI stress testing (break-ui).

Mounted ONLY when `TONEARM_MOCK=1`: a production process never registers this
router, so the surface does not ship. It exists so the worst-case dataset can
enter through the same boundary real data does — the party tables in the store
— instead of hand-editing markup.
"""
from fastapi import APIRouter, HTTPException, Query, Request

from .. import devfixtures
from ..store import StoreDisabled, store

router = APIRouter(prefix="/dev", tags=["dev fixtures (mock mode only)"])


@router.post("/party-fixtures")
def seed_party_fixtures(request: Request,
                        set_name: str = Query("worst", alias="set")):
    """Replace the party tables with one fixture set: demo / worst / empty /
    one / many. The caller becomes the fixture party's host so the same key
    can open it with GET /api/party/active."""
    identity = getattr(request.state, "identity", None)
    host_key_id = "master" if identity is None else identity.key_id
    try:
        return devfixtures.seed(store, set_name, host_key_id)
    except StoreDisabled as e:
        raise HTTPException(501, f"fixtures need the local store: {e}")
    except ValueError as e:
        raise HTTPException(400, str(e))


@router.get("/party-fixtures")
def list_party_fixtures():
    return {"sets": list(devfixtures.FIXTURE_SETS)}
