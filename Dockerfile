# One image: the Rust server plus the built web app it serves.
#   docker build -t s2db .
#   docker run -p 8080:8080 -v s2db-data:/data --env-file .env s2db

# --- web: Vite build (web/dist) ---
FROM node:22-bookworm-slim AS web
WORKDIR /src/web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
RUN npm run build

# --- server: release build (librocksdb-sys needs clang/libclang) ---
FROM rust:1-bookworm AS server
RUN apt-get update \
 && apt-get install -y --no-install-recommends clang libclang-dev \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
# Lower this on a small builder (the RocksDB C++ build is memory hungry).
ARG CARGO_BUILD_JOBS
ENV CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS}
RUN cargo build --release -p s2db-server

# --- runtime ---
FROM debian:bookworm-slim
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates curl libstdc++6 \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --system --uid 10001 --home-dir /app s2db \
 && mkdir -p /data && chown s2db /data
WORKDIR /app
COPY --from=server /src/target/release/s2db-server /usr/local/bin/s2db-server
COPY --from=web /src/web/dist ./web/dist
COPY data/nyc_nta.geojson ./data/nyc_nta.geojson
USER s2db

# The database lives on a volume and survives restarts; only live feeds write to it.
VOLUME /data
ENV S2DB_ADDR=0.0.0.0:8080
EXPOSE 8080
# The server shuts down cleanly on SIGINT only (not SIGTERM), so make `docker stop` send that.
STOPSIGNAL SIGINT
HEALTHCHECK --interval=30s --timeout=5s --start-period=20s --retries=3 \
  CMD curl -fsS http://127.0.0.1:8080/api/health || exit 1
# Zones and the web app are found relative to /app. Extra flags (e.g. --sim) go after the image name.
ENTRYPOINT ["s2db-server", "--db", "/data/db"]
