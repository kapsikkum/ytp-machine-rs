# Stage 1: Build the SvelteKit static frontend embedded into ytp-server.
FROM node:24-slim AS web
WORKDIR /app/web

COPY web/package.json web/package-lock.json ./
RUN npm ci

COPY web/ ./
RUN npm run build

# Stage 2: Compile the ytp-machine server binary with embedded web/build assets.
FROM rust:1-bookworm AS builder
WORKDIR /app

RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config libssl-dev \
    && rm -rf /var/lib/apt/lists/*

COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY --from=web /app/web/build ./web/build

RUN cargo build --release -p ytp-server --locked

# Stage 3: Minimal runtime image with ffmpeg, fonts, and UID 1000 non-root user.
FROM debian:bookworm-slim AS runtime

LABEL org.opencontainers.image.source="https://github.com/kapsikkum/ytp-machine-rs" \
      org.opencontainers.image.licenses="MIT" \
      org.opencontainers.image.title="ytp-machine"

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ffmpeg \
        ca-certificates \
        curl \
        libssl3 \
        fontconfig \
        fonts-dejavu-core \
        util-linux \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd -g 1000 ytp \
    && useradd -u 1000 -g 1000 --no-create-home --shell /usr/sbin/nologin ytp \
    && mkdir -p /data /app/data \
    && chown 1000:1000 /data /app/data

COPY --from=builder /app/target/release/ytp-machine /usr/local/bin/ytp-machine
COPY --chmod=0755 docker/entrypoint.sh /usr/local/bin/ytp-entrypoint.sh

ENV YTP_BIND=0.0.0.0:8765

USER 1000:1000
VOLUME ["/data"]
EXPOSE 8765

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD ["curl", "-fsS", "http://127.0.0.1:8765/api/health"]

ENTRYPOINT ["/usr/local/bin/ytp-entrypoint.sh"]
