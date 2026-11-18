# s2db web

Vite + TypeScript (strict) map UI for s2db: MapLibre GL 6 basemap, deck.gl 9.4 data layers
(interleaved `MapboxOverlay`), Arrow IPC responses decoded with apache-arrow 21. The API is
`../CONTRACT.md`; all tile logic lives here.

```sh
npm ci
npm run dev:mock     # http://localhost:5173 with an in-process mock of every /api endpoint
npm run dev          # same, but /api is proxied to s2db-server on http://localhost:8080
npm run build        # → dist/, served by s2db-server at /
npm run preview:mock # serve dist/ against the mock (checks the production bundle)
npm run typecheck && npm test
```

## Layout

| Path | What |
|---|---|
| `src/api/` | Typed client for every endpoint. Arrow streams are decoded into typed arrays and checked against the contract schema (`SchemaError` names every bad column); `X-Query-Stats` and `Server-Timing` are parsed. `ApiError.unreachable` covers network failures and the dev proxy's bare 5xx. |
| `src/tiles/` | Pure, unit-tested tile logic: z/x/y → rect, zoom → S2 level, points-vs-density, batching loader, LRU cache, live refresh clock, TileLayer refinement strategy. |
| `src/layers/` | deck.gl layers: density (S2Layer), points (binary ScatterplotLayer + heading ticks), pictures (`vehicles.ts`: true-scale vehicle icons, Citi Bike markers, bunched-bus rings), zones choropleth, plan, kNN; tooltips; palettes. |
| `src/icons/` | Top-down vehicle drawings (buses, cabs, ships, aircraft, Citi Bike) as SVG path data, the kind → variant mapping and metres → pixels sizing (pure, unit-tested), the shared icon atlas, and the mapping to 3D models. Research, sizes and sources: `docs/vehicle-icons.md`. |
| `public/models/`, `scripts/` | Low-poly glTF models of a cab, buses, ships, planes and a helicopter (checked in), and the script that generates them (`npm run models`); `layers/vehicles.ts` draws them with deck.gl `ScenegraphLayer`s. |
| `src/datasets.ts` | Dataset selection (pure, unit-tested): toggles and kind sub-filters, the per-dataset colour map, and how a selection becomes API filters (`queryParts`). |
| `src/ui/` | Side panel: dataset list (from `/api/datasets`), layer toggles, `max_cells` slider, live toggle, kNN `k`, plan stats, server info, error banner, legends. |
| `src/s2/` | Small S2 port: lat/lng → cell id → token and token → centre, tested against the `s2-geometry` reference. |
| `src/map/` | MapLibre 6 ↔ deck.gl 9.4 compatibility shim (see below); the map camera as a deck viewport (`camera.ts`); the extruded 3D buildings layer built from the basemap's flat `building` footprints and the light that shades it (`buildings.ts`). |
| `mock/` | Dev-only mock backend (Vite plugin, `--mode mock`): real NTA zones, seven fake datasets (`mock/datasets.ts`: Citi Bike, buses, vessels, aircraft, 311, collisions, taxi) with the v2 columns, kinds and filters, hand-placed sample rows for street-level views (`mock/scenes.ts`: Midtown buses and cabs, Upper Bay ships, LGA/JFK aircraft, a Citi Bike cluster; `MOCK_MIDTOWN_TAXI=80000` adds a dense static taxi cluster at Times Square with Citi Bike and buses on top), Arrow IPC built with `tableToIPC(…, 'stream')`, stats headers. |
| `test/` | Contract tests: the real client against the mock over HTTP. |

## Tile logic

- **Rect**: standard Web Mercator inverse of the XYZ tile (`tileToRect`).
- **Tilt**: the map tilts up to 70° (right-drag, Ctrl-drag or two-finger drag; the compass button resets).
  deck.gl would request every tile out to the horizon at full detail, so `tiles/covering.ts`
  picks the tiles itself: it takes the ground footprint of the tilted camera
  (`groundFootprint`, cut off 3 screen heights ahead of the centre instead of running to the
  horizon) and descends a quadtree choosing, for each stretch of ground, the zoom whose tiles
  look as big on screen as a full-detail tile at the centre, i.e. one zoom coarser per doubling
  of depth along the view axis. Untilted, that is exactly the usual tiles at the current zoom.
  The same footprint (`footprintRect`) is the rect for plan and zone-count queries.
- **Level**: `round(z) + 3`, plus 1 above 50° latitude, clamped to `count_levels` from
  `/api/info` (z is the 256 px tile zoom TileLayer requests).
- **Points vs density, per dataset**: every tile first gets `/api/aggregate` per part (live,
  static). At z ≥ 12 a dataset is drawn as points when its *own* count in the tile is ≤ 4000,
  otherwise as density, so a heavy static dataset (e.g. 1M taxi pickups) never hides sparse
  live ones. Where a part's summed count is ≤ 4000 all its datasets are points (one aggregate,
  no split); only tiles over that get one aggregate per dataset of the part, minus one (the
  last is the sum minus the others). A tile can hold both: density cells for the dense
  datasets, drawn by a TileLayer under two more drawing the points: static datasets first,
  then live ones, so a bus or dock is never hidden under a neighbouring tile's taxis (all
  three read the same cached tile, so no extra requests).
- **Past z16**: TileLayer goes up to z19. Counts stop at level 16 (≈140 m cells, as large as a
  z17 tile), so a tile's count is estimated from the share of each level-16 cell overlapping
  it; dense datasets turn into points around z18 (Midtown taxi: ≈ 27 000 per z16 tile).
- **Batching**: tiles requested within ~8 ms (a viewport's worth) are grouped by aligned tile
  blocks (4×4 up to z14, then growing to 32×32 so a block stays ≈ 10 km wide and a
  street-level viewport is one batch) into one aggregate request per part over the union rect
  (and one points request per filter group for the sparse tiles), then split per tile: S2 cells by their centre, so a cell straddling two tiles
  is drawn once; points by position.
- **Cache**: LRU keyed by `z/x/y:mc<max_cells>|<part keys>`, plus per-part caches of each
  tile's cells and points.
- **Datasets**: the panel lists `/api/datasets` (nothing is hard-coded). The selection is split
  into a *live* and a *static* part. `/api/aggregate` gets each part's `datasets` (or one
  dataset, when splitting). Points,
  zone counts and kNN get one request per filter group, because the API applies `kinds` and
  `min_attr1` to every dataset in a request: datasets with an active kind sub-filter (Citi
  Bike "has bikes", collision severity, aircraft on ground) get their own group. Results are
  concatenated (points), summed (zone counts) or merged by distance (kNN). Density counts
  whole datasets, since the API keeps counts per dataset only.
- **Pictures**: at street zoom, objects of known datasets are drawn as top-down pictures at
  true scale in metres (rotated by heading, with a per-variant minimum pixel size) instead of
  dots: see `docs/vehicle-icons.md`. Other datasets keep the dots.
- **Colours**: fixed categorical slots (the 8-colour palette in `layers/palette.ts`),
  preferred per known dataset name, otherwise free slots in id order, then a neutral grey.
  The panel swatches are the legend.
- **Live**: a refresh clock bumps the live part's version every 2 s while live mode is on.
  TileLayer reloads, refetching only the live part (static cells and points come from cache),
  and keeps drawing the old content until the new one arrives. Plan, zone counts and kNN
  refresh on the same clock, but only while a live dataset is shown. Static datasets reload
  only when `/api/datasets` (polled every 2 s) reports a changed count or last update.

## Known workarounds

- deck.gl 9.4's interleaved overlay reads `map.transform`, which MapLibre 6 no longer exposes;
  `src/map/maplibre-compat.ts` rebuilds the two fields it needs from public API.
- MapLibre 6 finds its worker relative to its module URL, which breaks under Vite's
  pre-bundling, so `main.ts` passes the worker URL explicitly (`setWorkerUrl`).
- deck.gl 9.4's `Tileset2D.reloadAll()` leaves dropped placeholder tiles in its render list,
  so the TileLayer uses a strategy that only draws selected tiles (`src/tiles/refinement.ts`).
- The basemap style URL is the single constant `STYLE_URL` in `src/config.ts`; if it cannot be
  fetched the map falls back to a plain background.
