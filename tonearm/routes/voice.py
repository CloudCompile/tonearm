"""Voice-control skill surface (#187).

POST /api/voice/command  {"text": "play some ISOxo", "execute": true}

One utterance in, one structured action out. The mapping lives in
tonearm/voice.py (pure parse + catalog resolve); this route is the thin
HTTP skin so Home Assistant Assist / an Alexa skill / a local whisper box
all hit the same endpoint. `execute: false` is a dry run: it resolves the
intent and the catalog match without touching playback.
"""
from fastapi import APIRouter, HTTPException

from .. import voice
from ..browser import BrowserError
from ..models import VoiceCommand, VoiceResult

router = APIRouter(prefix="/voice", tags=["voice"])


@router.post("/command", response_model=VoiceResult)
def voice_command(body: VoiceCommand):
    if not (body.text or "").strip():
        raise HTTPException(400, "text is required")
    try:
        return voice.resolve(body.text, execute=body.execute)
    except BrowserError as e:
        raise HTTPException(502, str(e))
