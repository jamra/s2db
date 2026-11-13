# s2db API contract (v1)

This file is the single source of truth between the Rust backend (`crates/`) and the
TypeScript frontend (`web/`). Neither side changes it unilaterally; propose changes in
the PR description and the integrator updates this file.

The backend knows nothing about map tiles or zoom levels. It answers questions about
regions, S2 cells and layers. All tile logic (z/x/y → rect, zoom → S2 level,
points-vs-density, batching, caching, refresh) lives in TypeScript.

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
- Errors: HTTP 400 (bad input) or 500, body `{"error": "<message>"}` as JSON.

## Common types

```ts
type Rect = { west: number; south: number; east: number; north: number }; // degrees
// west > east means the rect crosses the antimeridian; the server splits it.
// south < north required, both clamped to [-90, 90].

type Planner = { max_cells?: number }; // region-coverer budget, default 16, clamped 1..256
```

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

## Engine constants (reported by `/api/info`)

- `key_level` = 16: points are keyed by their level-16 cell (≈140 m).
- `count_levels` = [2, 16]: per-cell counts are maintained for every level in this range.

## Endpoints

### `GET /api/health`
`{"ok": true}`

### `GET /api/info`
```ts
{
  version: string;
  key_level: number;              // 16
  count_levels: [number, number]; // [2, 16]
  points: number;                 // live objects
  zones: number;                  // loaded polygons
  bounds: Rect;                   // bbox of the data (NYC)
  sim: { running: boolean; objects: number; tick_ms: number; updates_per_sec: number };
}
```

### `POST /api/points`
Points inside a rect.
Request: `{ rect: Rect, limit?: number /* default 50000, max 200000 */ } & Planner`
Arrow schema:

| column  | type    | meaning                      |
|---------|---------|------------------------------|
| id      | UInt32  | object id                    |
| lng     | Float64 | degrees                      |
| lat     | Float64 | degrees                      |
| heading | Float32 | degrees clockwise from north |
| speed   | Float32 | metres/second                |

Rows are only those exactly inside the rect. Order is unspecified.

### `POST /api/aggregate`
Point counts per S2 cell at one level, for cells intersecting the rect.
Request: `{ rect: Rect, level: number } & Planner`. `level` is clamped to `count_levels`.
Arrow schema: `token: Utf8`, `level: UInt8`, `count: UInt32`. Only cells with
`count > 0` are returned. Counts are whole-cell counts (a cell straddling the rect edge
reports all its points).

### `POST /api/plan`
Debug view of how the engine would execute `/api/points` for this rect. JSON:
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
Request: `{ rect?: Rect } & Planner` (no rect = whole dataset).
Arrow schema: `zone_id: UInt32`, `count: UInt32`. Only zones with `count > 0`.
`X-Query-Stats` includes `candidates` and `exact_tests`.

### `POST /api/knn`
Request: `{ lng: number, lat: number, k: number /* 1..1000 */, max_distance_m?: number }`
Arrow schema: `id: UInt32`, `lng: Float64`, `lat: Float64`, `distance_m: Float64`, sorted
by `distance_m` ascending. Distance is great-circle on a sphere of radius 6371008.8 m.

## Simulation

On start the server loads zones and spawns `--objects N` (default 100000) vehicles at
random positions inside the zones. Every `tick_ms` (default 1000) each vehicle moves by
`speed * dt` along `heading` (speed 0–20 m/s, heading random-walks), bouncing off the data
bounds. Moves go through the same engine write path as any client would (atomic batch:
reverse index, point key, count merges). `--no-sim` disables movement (positions still
seeded). The frontend should refresh live layers every ~2 s.
