# tonearm drives your own logged-in Apple Music web-player session over CDP.
# The image bundles the Rust API, Chromium, PulseAudio, Xvfb and ffmpeg.

# ---- stage 1: build the PWA — node exists ONLY here -----------------------
FROM node:22-slim AS webbuild
WORKDIR /src
COPY web/package.json web/package-lock.json* ./
RUN npm ci --no-audit --no-fund 2>/dev/null || npm install --no-audit --no-fund
COPY web/ web/
RUN node web/build.mjs            # -> /src/tonearm/web-dist

# ---- stage 2: build the Rust server ---------------------------------------
FROM rust:1-slim-bookworm AS rustbuild
RUN apt-get update \
 && apt-get install -y --no-install-recommends build-essential pkg-config \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src/ src/
COPY static/ static/
RUN cargo build --release --locked

# ---- stage 3: runtime — Chrome + pulse + ffmpeg, NO node or Rust ----------
FROM debian:bookworm-slim

RUN apt-get update \
 && apt-get install -y --no-install-recommends \
      chromium fonts-liberation fonts-noto-color-emoji ca-certificates curl \
      pulseaudio pulseaudio-utils xvfb ffmpeg \
 && rm -rf /var/lib/apt/lists/*

WORKDIR /app
COPY --from=rustbuild /src/target/release/tonearm /usr/local/bin/tonearm
COPY static/ static/
COPY --from=webbuild /src/tonearm/web-dist tonearm/web-dist

# HOME points at the volume so the default Chrome profile
# (~/.config/tonearm/chrome-profile) persists across container upgrades.
ENV HOME=/data \
    TONEARM_CHROME_BIN=/usr/bin/chromium \
    TONEARM_HOST=0.0.0.0 \
    TONEARM_PORT=8188 \
    XDG_RUNTIME_DIR=/tmp/pulse-run
RUN mkdir -p /tmp/pulse-run && chmod 777 /tmp/pulse-run
VOLUME /data
EXPOSE 8188

RUN useradd -u 1000 -m -d /data tonearm && chown -R tonearm /data /app
USER tonearm

HEALTHCHECK --interval=30s --timeout=5s --start-period=30s --retries=3 \
    CMD curl -fsS "http://127.0.0.1:${TONEARM_PORT:-8188}/health" >/dev/null || exit 1

CMD ["tonearm"]
