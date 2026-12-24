# Multi-account: spike findings and the two-instance recipe (#48, #121, #122)

**Outcome: tonearm stays one-account per process. Run two instances.**

This is the honest result of the spike (#121), not a punt: the CDP layer's
one-persistent-tab flatness is load-bearing, and every alternative that
keeps two accounts in one process either multiplies the eval paths that
caused the #174 reconnect storm or duplicates the audio pipeline in a way
that buys nothing over a second process.

## What the spike looked at

### 1. Browser-per-account vs tab-per-account

| Option | What it means | Verdict |
|---|---|---|
| **Tab-per-account in one Chrome** | One Chrome, one profile, two `music.apple.com` tabs, route evals by target id | Rejected. One Chrome profile = one Apple session cookie jar; the second tab would share the first account's `musicUserToken`. Even with separate profiles, one Chrome process per profile is a Browser-per-account in disguise, and the CDP layer would need a target-id router on every eval path. |
| **Browser-per-account** | Two `Browser` instances, each with its own profile dir, CDP port, websocket, watchdog, and lock | Works, but it is two tonearm processes' worth of state in one process: two watchdogs, two snapshot walkers, two stream hooks, two audio pipelines, two stores. The only thing shared is the HTTP server — and the routes would need an account selector on every request. |
| **Two instances** | One tonearm process per Apple account, each with its own profile, CDP port, API port, pulse sink, display, store, and keys | **Chosen.** Isolation is the OS process boundary; nothing in the CDP layer changes; each instance keeps its own history/state by construction. |

### 2. Memory reality

Each instance is one Chrome (the music tab is the only page) + one Python
process. We did not benchmark memory in this spike; the structural point
is that two instances cost two Chrome renderers + two Python processes,
which is roughly what two tabs in one Chrome cost, without the
shared-lock coupling. The constraint on a small box is CPU during evals,
not RAM — and each instance with audio on runs its own `parecord |
ffmpeg` pipeline, so size the box for two capture pipelines before
co-locating them.

### 3. Audio sink per account

The audio path is already per-instance by configuration:
`TONEARM_AUDIO_SINK` (pulse null sink), `TONEARM_AUDIO_DISPLAY` (Xvfb
display), and `TONEARM_AUDIO_BITRATE`. Two instances need distinct values
for the first two — that is the whole "per-account sink/pipeline" work.
No code change was needed.

### 4. Why #122 (selector header + per-account plumbing) is not built

#122 was gated on the spike greenlighting in-process multi-account. It did
not: the selector header would sit on top of a routing layer that has to
touch every eval, every SSE stream, every store query, and every audio
route, for a result that is strictly less isolated than two processes.
The two-instance recipe below delivers the same user-visible outcome
(second Apple profile, its own history/state, its own stream) with zero
new failure modes.

## The two-instance recipe

Run a second tonearm with every per-instance knob distinct. Example for a
second account on the same host (first instance keeps the defaults):

```bash
# one-time: sign the second profile in
TONEARM_PROFILE=~/.config/tonearm/chrome-profile-b \
TONEARM_CDP_URL=http://127.0.0.1:9223 \
TONEARM_PORT=8189 \
python3 -m tonearm login

# run it
TONEARM_PROFILE=~/.config/tonearm/chrome-profile-b \
TONEARM_CDP_URL=http://127.0.0.1:9223 \
TONEARM_PORT=8189 \
TONEARM_AUDIO=1 \
TONEARM_AUDIO_DISPLAY=:3 \
TONEARM_AUDIO_SINK=tonearm_audio_b \
TONEARM_STORE=1 \
TONEARM_STORE_PATH=~/.local/share/tonearm-b/store.db \
TONEARM_KEYS_FILE=~/.local/share/tonearm-b/keys.json \
TONEARM_WEBHOOKS_FILE=~/.local/share/tonearm-b/webhooks.json \
TONEARM_API_KEY=<second-master-key> \
python3 -m tonearm
```

| Knob | Instance A | Instance B |
|---|---|---|
| `TONEARM_PROFILE` | `~/.config/tonearm/chrome-profile` | `~/.config/tonearm/chrome-profile-b` |
| `TONEARM_CDP_URL` | `http://127.0.0.1:9222` | `http://127.0.0.1:9223` |
| `TONEARM_PORT` | `8188` | `8189` |
| `TONEARM_AUDIO` | `1` | `1` |
| `TONEARM_AUDIO_DISPLAY` | `:2` | `:3` |
| `TONEARM_AUDIO_SINK` | `tonearm_audio` | `tonearm_audio_b` |
| `TONEARM_STORE` | `1` | `1` |
| `TONEARM_STORE_PATH` | `/data/tonearm.db` | `/data/tonearm-b.db` |
| `TONEARM_KEYS_FILE` | next to store | next to store B |
| `TONEARM_API_KEY` | master A | master B |

Each instance answers its own `/api/playback/*`, `/api/stream`,
`/api/audio/stream.mp3`, `/api/history/*` and `/health`; a client picks an
account by picking a port (or a reverse-proxy path). The webhooks, watcher,
smartlists and party mode all run per instance against that account's own
store.

### What is NOT shared

* Apple session / cookies (separate Chrome profiles).
* Play history, library snapshots, stats, smartlists, party state
  (separate sqlite files).
* Audio sink and capture pipeline (separate pulse sinks + displays).
* API keys and audit log (separate keys files).

### What you give up

* One UI tab per account instead of an in-app switcher.
* Two processes to supervise (systemd template unit works well:
  `tonearm@a.service`, `tonearm@b.service` with an `EnvironmentFile` each).
