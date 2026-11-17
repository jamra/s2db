# s2db

A prototype spatial engine built on S2 cells and RocksDB, with a TypeScript map UI.

- `crates/engine`: RocksDB-backed S2 index. Keys are `cell_L (u64 BE) ‖ object_id`. A
  region query becomes a covering, then merged key ranges, then range scans, then an exact filter.
  Per-cell counts are kept with a merge operator, and spatial joins run as a sweep over sorted cell intervals.
- `crates/server`: axum HTTP API. It returns Arrow IPC, ingests data (`/api/ingest`), runs
  live feeders in-process (`src/feeds/`), bulk loaders (`s2db-server load`, `src/loaders/`),
  and an optional moving-vehicle simulation (`--sim`).
- `web/`: Vite + TypeScript, with MapLibre GL (basemap) and deck.gl (data layers). All tile logic lives here.
- `CONTRACT.md`: the API contract between the two sides.
- `data/nyc_nta.geojson`: NYC Neighborhood Tabulation Areas (2020), from NYC Open Data, used as zones.

## Run

```sh
(cd web && npm ci && npm run build)
cargo run --release -p s2db-server                 # live feeders whose keys are set
cargo run --release -p s2db-server -- --sim        # plus 100k simulated vehicles
# open http://localhost:8080
```

### Data

Every object belongs to a dataset (see `CONTRACT.md`, *Objects and datasets*).

- **Ingest API**: `POST /api/ingest` upserts rows by `(dataset, external id)`,
  `POST /api/delete` removes them, `GET /api/datasets` lists datasets with counts.
  Datasets with `ttl_s` are live: objects older than the TTL are swept every
  `--expire-every` seconds (default 10).
- **Live feeders** (`crates/server/src/feeds/`): `--feeds all|none|a,b` (env `S2DB_FEEDS`).
  A feeder whose API key env var is missing logs one line and is skipped. Overrides:
  `--feed-ttl name=secs,...`, `--feed-interval name=secs,...` (env `S2DB_FEED_TTL`,
  `S2DB_FEED_INTERVAL`). Keys are read from the environment only, and are redacted from logged
  errors. `--feeds example` runs a demo feeder.
- **Bulk loaders** (`crates/server/src/loaders/`): `s2db-server load --list`, then
  `s2db-server load <source> [--server http://127.0.0.1:8080 | --db ./db] [--limit N]
  [--batch-size N] [--replace] [--opt key=value ...]`. Batches go through `/api/ingest` of a
  running server, or straight into a database the server is not using (`--db`). Re-running a
  load upserts by external id, so nothing is duplicated.
  - `taxi`: NYC TLC yellow taxi pickups (dataset `taxi`, static, no key). Downloads the
    monthly Parquet file from the TLC CDN once into `data/taxi/` (git-ignored; 2010-01 is
    515 MB) and loads the first 1M pickups inside NYC. Options: `--opt month=YYYY-MM`
    (2009-01..2010-12, the only files with pickup coordinates; default 2010-01),
    `--opt rows=N|all` (default 1000000), `--opt file=path.parquet` (no download),
    `--opt cache_dir=dir`, `--opt url=...`. Rows with zero or out-of-NYC coordinates are skipped
    and counted. External ids are `<month>:<row index>`. Example:
    `s2db-server load taxi --opt rows=200000`.
- **Simulator**: `--sim` seeds `--objects N` vehicles into dataset `sim` (re-seeded on every
  start) and moves them every `--tick-ms`.

### Backend notes

- Building needs clang/libclang for `librocksdb-sys` (`apt-get install -y clang libclang-dev`).
  On a small VM, `CARGO_BUILD_JOBS=2` keeps memory in check; the first release build takes ~9 minutes.
- `s2db-server --help` lists the flags: `--addr` (env `S2DB_ADDR`), `--db` (kept across restarts;
  `--fresh` wipes it), `--sim`, `--objects`, `--tick-ms`, `--feeds`, `--feed-ttl`,
  `--feed-interval`, `--expire-every`, `--zones`, `--static-dir`.
- The on-disk format changed with datasets (v2). A database written by an older build is
  refused with a message; start once with `--fresh`.
- `cargo test --workspace` runs the engine's brute-force oracle and index-consistency tests
  (moves, deletes, TTL), an in-process API test that decodes every Arrow response and checks it
  against `CONTRACT.md`, and feeder/loader framework tests (a loader against a real HTTP server).
