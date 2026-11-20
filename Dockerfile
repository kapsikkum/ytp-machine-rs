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

COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY --from=web /app/web/build ./web/build

RUN cargo build --release -p ytp-server --locked

# Stage 3: Minimal runtime image with ffmpeg and a non-root user.
FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ffmpeg ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --user-group --no-create-home ytp \
    && mkdir -p /data \
    && chown ytp:ytp /data

COPY --from=builder /app/target/release/ytp-machine /usr/local/bin/ytp-machine

USER ytp
VOLUME ["/data"]
EXPOSE 8765

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD ["curl", "-fsS", "http://127.0.0.1:8765/api/health"]

ENTRYPOINT ["ytp-machine", "--data-dir", "/data", "serve", "--bind", "0.0.0.0:8765"]
