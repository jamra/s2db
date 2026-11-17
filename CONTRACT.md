# s2db API contract (v2)

This file is the single source of truth between the Rust backend (`crates/`) and the
TypeScript frontend (`web/`). Neither side changes it unilaterally; propose changes in
the PR description and the integrator updates this file.

The backend knows nothing about map tiles or zoom levels. It answers questions about
regions, S2 cells and layers. All tile logic (z/x/y → rect, zoom → S2 level,
points-vs-density, batching, caching, refresh) lives in TypeScript.

v2 adds datasets: every object belongs to one dataset (a data source such as Citi Bike
stations or 311 requests) and carries a few attributes. Objects are written through
`/api/ingest` and removed through `/api/delete` or TTL expiry; reads take an optional
dataset filter.

## Transport

- Server: `s2db-server`, listens on `0.0.0.0:8080` (override with `--addr` / `S2DB_ADDR`).
- All endpoints live under `/api`. Everything else is static files from `web/dist`
  (SPA fallback to `index.html`). In development, Vite (port 5173) proxies `/api` to 8080.
- Requests: `POST` with `Content-Type: application/json` unless marked `GET`.
- Tabular responses: **Apache Arrow IPC stream format**, `Content-Type:
  application/vnd.apache.arrow.stream`, one record batch (may be zero rows, schema still
  present). Constraints so `apache-arrow` (JS, v21) can read them:
  - no IPC body compression (no LZ4/ZSTD),
  - no dictionary encoding,
  - strings are `Utf8` (not `LargeUtf8`, not `Utf8View`),
  - no 64-bit integer columns (JS would see BigInt). S2 cell IDs travel as **tokens**
    (`Utf8`, e.g. `"89c25"`), standard S2 token format (hex of the u64 with trailing zeros
    stripped).
  - columns are non-nullable.
- JSON responses: `Content-Type: application/json`.
- Every query response carries `X-Query-Stats` (single-line JSON, see *Stats*) and
  `Server-Timing: engine;dur=<ms>`.
- Errors: HTTP 400 (bad input), 404 (unknown object) or 500, body `{"error": "<message>"}` as JSON.

## Common types

```ts
type Rect = { west: number; south: number; east: number; north: number }; // degrees
// west > east means the rect crosses the antimeridian; the server splits it.
// south < north required, both clamped to [-90, 90].

type Planner = { max_cells?: number }; // region-coverer budget, default 16, clamped 1..256

// Optional row filter. An omitted field does not filter; an empty array matches nothing.
// Unknown names are not errors, they just match nothing.
type Filter = {
  datasets?: string[];  // dataset names (see /api/datasets)
  kinds?: string[];     // exact `kind` values
  routes?: string[];    // exact `route` values
  min_attr1?: number;   // keep rows with attr1 >= this (e.g. Citi Bike bikes available)
};
```

Which endpoints take which filter fields:

| endpoint            | datasets | kinds, routes, min_attr1 |
|---------------------|----------|--------------------------|
| `/api/points`       | yes      | yes                      |
| `/api/plan`         | yes      | yes                      |
| `/api/knn`          | yes      | yes                      |
| `/api/zone-counts`  | yes      | yes                      |
| `/api/aggregate`    | yes      | no (400): counts are kept per dataset, not per kind |

### Stats (`X-Query-Stats` header, and `stats` field of `/api/plan`)

```ts
type Stats = {
  covering_cells: number; // cells produced by the coverer
  ranges: number;         // key ranges after merging adjacent/nearby cells
  seeks: number;          // iterator seeks issued against RocksDB
  rows_scanned: number;   // keys read from the store
  rows_returned: number;  // rows in the response
  micros: number;         // engine time in microseconds
  truncated: boolean;     // true if `limit` cut the result
  candidates?: number;    // join: candidate pairs from the cell join
  exact_tests?: number;   // join: exact point-in-polygon tests performed
};
```

Rows rejected by a filter count in `rows_scanned` but not in `rows_returned`.

## Objects and datasets

Every stored object has:

| field        | meaning |
|--------------|---------|
| `id`         | engine-assigned UInt32, unique across datasets, stable for a (dataset, external id) pair |
| `dataset`    | UInt16 dataset id (names and metadata from `/api/datasets`) |
| `lng`, `lat` | degrees |
| `heading`    | degrees clockwise from north (0 when unknown) |
| `speed`      | metres/second (0 when unknown) |
| `kind`       | short category string, e.g. `station`, `bus`, `Noise - Residential` (`""` when none) |
| `route`      | label string: bus route, callsign, vessel or station name, agency (`""` when none) |
| `updated_at` | UInt32 epoch seconds: when the source observed the object (report or event time) |
| `attr1`, `attr2` | Float32 dataset-specific numbers; their meaning is in the dataset's `attrs` (0 when unknown) |

External ids are strings scoped to their dataset: `"72"` in `citibike` and `"72"` in
`nyc311` are different objects with different engine ids. The mapping is persisted, so the
same external id keeps its engine id across restarts and re-ingests (also after a delete).

A dataset is **live** when it has a TTL: objects whose `updated_at` is older than
`now - ttl_s` are deleted by a background sweep (every ~10 s), so vehicles that stop
reporting disappear. Static datasets keep objects until deleted.

Datasets written by the server's own feeders and loaders are listed below. Each source's
PR adds its row (name, live/TTL, what `kind`, `route`, `attr1`, `attr2` mean). Any other
name can be created through `/api/ingest`.

| name      | live | kind | route | attr1 | attr2 |
|-----------|------|------|-------|-------|-------|
| `sim`     | yes, but no TTL sweep (the simulator owns it) | `vehicle` | — | — | — |
| `example` | yes, TTL 60 s (demo feeder, off unless named in `--feeds`) | `demo` | — | tick number | — |
| `citibike` | yes, TTL 24 h (stations that leave the feed are deleted at once) | `station_has_bikes`, `station_empty`, `station_full`, `station_offline`, `ebike` (dockless) | station name | bikes available | docks available |
| `mta_bus` | yes, TTL 180 s (MTA Bus Time GTFS-RT, polled every 30 s; needs `MTA_BUSTIME_API_KEY`) | `local`, `sbs`, `express`, `shuttle` (from the route id), `bus` when no route | GTFS route id, e.g. `M15`, `M14D+`, `BXM7` (`""` when not on a trip) | bunched: 1 when another bus on the same route and direction is within 200 m, else 0 | — |
| `ais`     | yes, TTL 900 s | vessel type: `cargo`, `tanker`, `passenger`, `tug`, `pleasure`, `other` (`""` until the vessel's static data arrives) | vessel name (`""` when unknown) | — | — |
| `taxi`    | no (historical, loader `taxi`); `updated_at` = pickup time (UTC, 2009–2010) | payment: `cash`, `credit`, `no_charge`, `dispute`, `unknown` | vendor: `CMT`, `VTS`, `DDS` | trip distance (mi) | total amount (USD) |
| `aircraft` | yes, TTL 120 s (OpenSky ADS-B, NYC area incl. JFK/LGA/EWR) | ADS-B emitter category: `light`, `small`, `large`, `high_vortex`, `heavy`, `high_performance`, `rotorcraft`, `glider`, `lighter_than_air`, `uav`, `ground_vehicle` (airport surface vehicles), `unknown` (no information, or not an aircraft shape; most common) | callsign (trimmed, `""` when none) | altitude, metres (barometric, else geometric) | on ground: 1, airborne: 0 |

## Engine constants (reported by `/api/info`)

- `key_level` = 16: points are keyed by their level-16 cell (≈140 m).
- `count_levels` = [2, 16]: per-cell counts are maintained for every level in this range,
  per dataset.

## Endpoints

### `GET /api/health`
`{"ok": true}`

### `GET /api/info`
```ts
{
  version: string;
  key_level: number;              // 16
  count_levels: [number, number]; // [2, 16]
  points: number;                 // live objects, all datasets
  datasets: number;               // registered datasets
  zones: number;                  // loaded polygons
  bounds: Rect;                   // bbox of the data (NYC)
  sim: { running: boolean; objects: number; tick_ms: number; updates_per_sec: number };
}
```
`sim.running` is false and `sim.objects` 0 unless the server runs with `--sim`.

### `GET /api/datasets`
```ts
type DatasetInfo = {
  id: number;                 // the `dataset` column value
  name: string;               // [a-z0-9][a-z0-9_-]{0,31}
  label: string;              // display name ("" if never set)
  live: boolean;              // true when ttl_s is set
  ttl_s: number | null;       // seconds
  count: number;              // live objects
  last_update: number | null; // max updated_at in epoch seconds, null when empty
  attrs: [string, string];    // labels of attr1 / attr2 ("" when unused)
};
// Response: { datasets: DatasetInfo[] } ordered by id.
```

### `POST /api/ingest`
Batch upsert into one dataset. Creates the dataset on first use.
```ts
{
  dataset: string;           // name, created if unknown
  label?: string;            // updates dataset metadata when given
  ttl_s?: number | null;     // > 0 makes the dataset live; null makes it static; omitted keeps it
  attrs?: [string, string];  // updates attr labels when given
  rows: {
    id: string;              // external id, 1..128 bytes, unique within the dataset
    lng: number; lat: number;
    heading?: number; speed?: number;
    kind?: string; route?: string;   // ≤ 128 bytes each
    ts?: number;             // epoch seconds (default: now); becomes updated_at
    attr1?: number; attr2?: number;
  }[];                       // at most 100000 rows
}
```
Each row is an upsert: a known external id moves (and its attributes are replaced), an
unknown one is inserted. The whole accepted batch is written as one atomic RocksDB
`WriteBatch` (reverse index, point key, per-dataset count merges, TTL index). Rows that
fail validation (missing id, non-finite or out-of-range coordinates, bad `ts`) are skipped
and reported, the rest are written. If a batch has the same id twice, the last row wins.
Response JSON:
```ts
{
  dataset: string; dataset_id: number;
  upserted: number;  // rows written
  inserted: number;  // of which new objects
  rejected: number;
  errors: { index: number; error: string }[]; // first 10 rejected rows
}
```
400 for a bad dataset name, a body over 100000 rows, or a non-array `rows`.

### `POST /api/delete`
```ts
{ dataset: string } & (
  | { ids: string[] }        // delete these external ids
  | { older_than: number }   // delete objects with updated_at < this (epoch seconds)
  | { all: true }            // empty the dataset (it stays registered)
)
```
Exactly one selector. Response JSON `{ deleted: number }`. Unknown ids are ignored.
400 for an unknown dataset or zero / several selectors.

### `GET /api/objects/{id}`
One object by engine id, as JSON:
```ts
{ id: number; dataset: string; ext_id: string; lng: number; lat: number; heading: number;
  speed: number; kind: string; route: string; updated_at: number; attr1: number; attr2: number }
```
404 when no such object.

### `POST /api/points`
Points inside a rect.
Request: `{ rect: Rect, limit?: number /* default 50000, max 200000 */ } & Planner & Filter`
Arrow schema:

| column     | type    | meaning                          |
|------------|---------|----------------------------------|
| id         | UInt32  | object id                        |
| lng        | Float64 | degrees                          |
| lat        | Float64 | degrees                          |
| heading    | Float32 | degrees clockwise from north     |
| speed      | Float32 | metres/second                    |
| dataset    | UInt16  | dataset id                       |
| kind       | Utf8    | category                         |
| route      | Utf8    | label                            |
| updated_at | UInt32  | epoch seconds                    |
| attr1      | Float32 | dataset-specific (see `attrs`)   |
| attr2      | Float32 | dataset-specific (see `attrs`)   |

Rows are only those exactly inside the rect and passing the filter. Order is unspecified.
`limit` applies after the filter.

### `POST /api/aggregate`
Point counts per S2 cell at one level, for cells intersecting the rect.
Request: `{ rect: Rect, level: number, datasets?: string[] } & Planner`. `level` is
clamped to `count_levels`. With `datasets`, counts are summed over those datasets only.
Arrow schema: `token: Utf8`, `level: UInt8`, `count: UInt32`. Only cells with
`count > 0` are returned. Counts are whole-cell counts (a cell straddling the rect edge
reports all its points).

### `POST /api/plan`
Debug view of how the engine would execute `/api/points` for this rect (same request,
including the filter). JSON:
```ts
{
  cells: { token: string; level: number; range: number }[]; // range = index into ranges
  ranges: { first_token: string; last_token: string; scanned: number; returned: number }[];
  stats: Stats;
}
```
The plan is actually executed (so scanned/returned are real), but no rows are sent.

### `GET /api/zones`
GeoJSON `FeatureCollection` of the loaded polygons (NYC Neighborhood Tabulation Areas,
from `data/nyc_nta.geojson`). Each feature's `properties` is exactly
`{ zone_id: number, name: string, borough: string }`. `zone_id` is 0-based in file order.
Static; the frontend may cache it.

### `POST /api/zone-counts`
Points per zone, computed with the S2 cell join (points × zone coverings) plus exact
point-in-polygon tests where a covering cell is not fully inside the zone.
Request: `{ rect?: Rect } & Planner & Filter` (no rect = whole dataset).
Arrow schema: `zone_id: UInt32`, `count: UInt32`. Only zones with `count > 0`.
`X-Query-Stats` includes `candidates` and `exact_tests`.

### `POST /api/knn`
Request: `{ lng: number, lat: number, k: number /* 1..1000 */, max_distance_m?: number } & Filter`
Arrow schema: `id: UInt32`, `lng: Float64`, `lat: Float64`, `distance_m: Float64`,
`dataset: UInt16`, `kind: Utf8`, `route: Utf8`, `updated_at: UInt32`, `attr1: Float32`,
`attr2: Float32`, sorted by `distance_m` ascending. Distance is great-circle on a sphere
of radius 6371008.8 m. With a filter, these are the k nearest *matching* objects (e.g.
`{datasets: ["citibike"], min_attr1: 1}` is "nearest stations with a bike").

## Data sources

The server writes real data through the same path as `/api/ingest`
(`s2db_server::ingest::apply`):

- **Live feeders** run in-process (`crates/server/src/feeds/`, one module per source).
  `--feeds` (env `S2DB_FEEDS`) picks them: `all` (default: every feeder that is on by
  default), `none`, or a comma list of names. A feeder whose required env key is missing
  logs one line and is skipped. Per-dataset TTL and poll interval can be overridden with
  `--feed-ttl name=secs` / `--feed-interval name=secs` (env `S2DB_FEED_TTL`,
  `S2DB_FEED_INTERVAL`, comma lists).
- **Historical bulk loaders** (`crates/server/src/loaders/`): `s2db-server load <source>
  --server http://host:8080` posts batches to a running server's `/api/ingest`.
- **The simulator** (dataset `sim`) only runs with `--sim`.

## Simulation

With `--sim`, the server spawns `--objects N` (default 100000) vehicles at random
positions inside the zones, in dataset `sim`. Every `tick_ms` (default 1000) each vehicle
moves by `speed * dt` along `heading` (speed 0–20 m/s, heading random-walks), bouncing off
the data bounds. Moves go through the same engine write path as any client would (atomic
batch: reverse index, point key, count merges). The frontend should refresh live layers
every ~2 s.
