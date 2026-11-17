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
- **Simulator**: `--sim` seeds `--objects N` vehicles into dataset `sim` (re-seeded on every
  start) and moves them every `--tick-ms`.

### NYC Open Data loaders (`nyc311`, `collisions`)

Historical loads from NYC Open Data's Socrata API (`src/loaders/nyc_open_data.rs`): 311
Service Requests (`erm2-nwe9`) and Motor Vehicle Collisions – Crashes (`h9gi-nx95`).

```sh
s2db-server load collisions                    # last 12 months (~85k rows)
s2db-server load nyc311                        # last 12 months (~4M rows)
s2db-server load nyc311 --opt start=2025-01-01 --opt end=2025-07-01
```

- Window: `--opt start=YYYY-MM-DD` (default 12 months before today) and `--opt end=YYYY-MM-DD`
  (exclusive, default tomorrow).
- Pages of `--opt page=N` rows (default 50000) use a keyset cursor on `(date, id)` and fetch only
  the needed columns. The next page is downloaded while the current one is written, so memory
  holds at most two pages.
- Resumable: after each page is written, the cursor is saved to `.s2db-load/<dataset>.json`
  (`--opt checkpoint=path|none`). A rerun with the same start continues from there, and
  `--opt restart=1` starts over. Rows upsert by external id either way, so nothing is duplicated.
- Rows without coordinates, or outside NYC, are skipped and counted in the log. Network errors,
  HTTP 429/5xx and truncated bodies are retried with exponential backoff (6 attempts).
- No key is needed. If `SOCRATA_APP_TOKEN` is set, it is sent as `X-App-Token` for higher rate
  limits (create one at https://data.cityofnewyork.us/profile/edit/developer_settings).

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
