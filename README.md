# s2db

A prototype spatial engine built on S2 cells and RocksDB, with a TypeScript map UI.

- `crates/engine`: RocksDB-backed S2 index. Keys are `cell_L (u64 BE) ‖ object_id`. A
  region query becomes a covering, then merged key ranges, then range scans, then an exact filter.
  Per-cell counts are kept with a merge operator, and spatial joins run as a sweep over sorted cell intervals.
- `crates/server`: axum HTTP API. It returns Arrow IPC and runs a moving-vehicle simulation.
- `web/`: Vite + TypeScript, with MapLibre GL (basemap) and deck.gl (data layers). All tile logic lives here.
- `CONTRACT.md`: the API contract between the two sides.
- `data/nyc_nta.geojson`: NYC Neighborhood Tabulation Areas (2020), from NYC Open Data, used as zones.

## Run

```sh
(cd web && npm ci && npm run build)
cargo run --release -p s2db-server -- --objects 100000
# open http://localhost:8080
```

### Backend notes

- Building needs clang/libclang for `librocksdb-sys` (`apt-get install -y clang libclang-dev`).
  On a small VM, `CARGO_BUILD_JOBS=2` keeps memory in check; the first release build takes ~9 minutes.
- `s2db-server --help` lists the flags: `--addr` (env `S2DB_ADDR`), `--db` (wiped on start unless
  `--keep`), `--objects`, `--tick-ms`, `--no-sim`, `--zones`, `--static-dir`.
- `cargo test --workspace` runs the engine's brute-force oracle tests and an in-process API test that
  decodes every Arrow response and checks it against `CONTRACT.md`.
