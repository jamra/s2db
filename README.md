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

## Deploy

The `Dockerfile` builds the web app and the server into one image (it serves `web/dist` itself,
so there is a single port, 8080). The database lives on a volume at `/data`.

```sh
cp .env.example .env                 # optional feed keys; feeders without a key are skipped
docker compose up -d --build         # http://localhost:8080
```

- Extra flags go after the image name (`command: ["--sim"]` in compose, `docker run ... s2db --sim`).
- Run one instance only: RocksDB is single-writer.
- `fly.toml` is a starting point for Fly.io (steps in its header comment); any host that runs a
  container with a persistent volume works the same way.
- The server exits cleanly on SIGINT only, so the image, compose file and `fly.toml` set it as the stop signal.
- The Rust build is memory hungry: `docker build --build-arg CARGO_BUILD_JOBS=2 .` on a small builder.
- Not yet built or run in CI or on a Docker host. The `Dockerfile` was written from the repo's
  build steps and `--help`, not exercised.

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

#### Citi Bike (`citibike`)

Live feeder, on by default, no key. It reads the public GBFS feed
(`https://gbfs.citibikenyc.com/gbfs/2.3/gbfs.json`, override with env `S2DB_CITIBIKE_GBFS`):
`station_status` (and `free_bike_status`, for dockless e-bikes when the feed lists any; today
it is empty) every feed `ttl` (60 s) unless `--feed-interval citibike=N` is given, and
`station_information` hourly. About 2,500 stations. External id = `station_id`
(`bike:<bike_id>` for dockless bikes), `route` = station name, `attr1`/`attr2` = bikes/docks
available, `updated_at` = `last_reported` (the snapshot time when that value is a placeholder
or more than 12 h old). `kind` is `station_offline` (not installed or not renting),
`station_empty` (0 bikes), `station_full` (0 docks or not accepting returns),
`station_has_bikes`, or `ebike`. Nearest bike:

```sh
curl -s localhost:8080/api/knn -H 'content-type: application/json' -d '{"lng":-73.9855,"lat":40.758,"k":3,
  "datasets":["citibike"],"kinds":["station_has_bikes","station_full","ebike"]}'
```

Errors back off exponentially (up to 10 min). Stations that leave the feed are deleted; the
24 h TTL only matters when the feeder is not running. Flags: `--feeds citibike` (run only this
source), `--feed-interval citibike=N` (any value other than 60 replaces the feed's own `ttl`),
`--feed-ttl citibike=N`. Each poll is two requests (`station_status` ~1.1 MB, `free_bike_status`
~0.1 KB); `gbfs.json` and `station_information` (~0.8 MB) are refetched hourly. The default
cadence is the feed's own published `ttl`.

#### Ships (AIS): dataset `ais`

Live vessels in NY Harbor and its approaches (lat 40.45–40.95, lng −74.30 to −73.70) from
the [aisstream.io](https://aisstream.io) websocket. It needs a free key from
<https://aisstream.io/apikeys> (sign in with GitHub) in `AISSTREAM_API_KEY`; without one the
feeder logs one line and is skipped. External id is the MMSI; `heading` is TrueHeading,
falling back to course over ground; `speed` is speed over ground in m/s; `kind` is the
vessel-type bucket from its static report; `route` is the vessel name; `updated_at` is the
report time. Reports are coalesced per vessel and written every second. Vessels silent for
15 min expire (`--feed-ttl ais=secs` to change). Dropped connections and upstream errors
reconnect with backoff (1 s, doubling to 2 min). `--feed-interval` has no effect (it's a
stream). `RUST_LOG=s2db_server::feeds::ais=trace` logs raw frames; the subscription, which
holds the key, is never logged. Expect about 100 vessels and 0.3–0.4 messages/s (measured
overnight). aisstream relays only some static reports, so `kind` fills in slowly: after
25 min about 40% of vessels had one (almost all have a name, which also comes with position
reports). Once a minute the feeder logs vessels, frames,
rows written, connects and errors.

#### Aircraft (ADS-B): dataset `aircraft`

Live aircraft over the NYC area including JFK, LGA and EWR (lat 40.4–41.1, lng −74.5 to −73.4)
from the [OpenSky Network](https://opensky-network.org/) REST API (`/api/states/all`). With
`OPENSKY_CLIENT_ID` and `OPENSKY_CLIENT_SECRET` (an API client from your OpenSky account page)
it uses OAuth2 client credentials (token cached, refreshed a minute before expiry, replaced on
a 401) and polls every 15 s; without them it polls anonymously every 60 s. It is on by default
either way. External id is the ICAO24 address; `heading` is true track; `speed` is ground speed
in m/s; `kind` is the ADS-B emitter category (requested with `extended=1`: `light`, `small`,
`large`, `high_vortex`, `heavy`, `high_performance`, `rotorcraft`, `glider`,
`lighter_than_air`, `uav`, `ground_vehicle`, else `unknown`, which is what most aircraft send);
`route` is the trimmed callsign; `updated_at` is the position time (else last contact); `attr1`
is altitude in metres (barometric, else geometric) and `attr2` is 1 on the ground, 0 airborne.
Aircraft unseen for 2 min expire. Each poll costs one API credit (4000/day with credentials,
400 anonymous), so either default interval spends the daily budget early: below 200 remaining
credits (from `X-Rate-Limit-Remaining`) the feeder polls every 5 min, and on HTTP 429 it waits
`X-Rate-Limit-Retry-After-Seconds` (exponential backoff from 60 s when absent; also after
failed polls). `--feed-interval aircraft=22` stays inside 4000/day. Every 20 polls it logs
aircraft and credits left (`RUST_LOG=s2db_server::feeds::opensky=debug` for every poll). Expect
10–25 aircraft overnight.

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
