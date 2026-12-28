# tonearm — agent working rules

- Rust server lives in `src/`; run `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test --all-targets`, and `cargo build --release`.
- Tests are hermetic and offline: mock Apple Music fixtures, mock CDP HTTP/WS, local webhook/Jellyfin/Plex receivers. Do not require a live Apple account for CI.
- Never commit credentials, keys, cookies, Chrome profiles, or `lastfm.json`.
- `TONEARM_ENABLE_WRITES`, `TONEARM_AUDIO`, `TONEARM_STORE`, `TONEARM_WEBHOOKS`, `TONEARM_WATCHER`, `TONEARM_PARTY`, scheduled exports/digests and smartlist schedulers default OFF. Keep new optional/background features opt-in.
- Feature branch → PR → CI green → review. Do not merge a PR unless asked.
- Companion pages are served from `static/`; the PWA builds into ignored `tonearm/web-dist/` via `node web/build.mjs`.
