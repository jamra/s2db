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
- **`mta_bus`** (live NYC buses, [MTA Bus Time GTFS-RT](https://bustime.mta.info/wiki/Developers/GTFSRt)):
  set `MTA_BUSTIME_API_KEY` (free key from <https://register.developer.obanyc.com/>). Polls
  vehicle positions every 30 s (Bus Time's minimum; `--feed-interval mta_bus=N`), TTL 180 s, and
  backs off exponentially (up to 10 min) while the feed fails. Each bus is keyed by its vehicle id;
  `heading` is the reported bearing, `speed` is 0 (Bus Time sends none), `kind` comes from the route
  id and `attr1` flags bunched buses. The protobuf messages are hand-written `prost` structs, so the
  build needs no `protoc`. `--feeds mta_bus --fresh` runs it alone.
- **Bulk loaders** (`crates/server/src/loaders/`): `s2db-server load --list`, then
  `s2db-server load <source> [--server http://127.0.0.1:8080 | --db ./db] [--limit N]
  [--batch-size N] [--replace] [--opt key=value ...]`. Batches go through `/api/ingest` of a
  running server, or straight into a database the server is not using (`--db`). Re-running a
  load upserts by external id, so nothing is duplicated.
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
