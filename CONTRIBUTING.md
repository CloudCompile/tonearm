# Contributing

1. Create a feature branch.
2. Keep behavior compatible with the existing REST contract and safe defaults.
3. Run the full local gate:

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo build --release
```

Tests must stay offline — use `TONEARM_MOCK=1`, the mock CDP server in `tests/cdp.rs`, and local HTTP stubs. Never commit secrets, real Apple cookies, or Chrome profiles.

Open a PR against `main` and make sure CI is green before requesting review.
