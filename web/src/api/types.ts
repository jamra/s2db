import type { FeatureCollection, MultiPolygon, Polygon } from 'geojson';

// Types mirroring CONTRACT.md (v1).

export type Rect = { west: number; south: number; east: number; north: number };

export type Planner = { max_cells?: number };

export type Stats = {
  covering_cells: number;
  ranges: number;
  seeks: number;
  rows_scanned: number;
  rows_returned: number;
  micros: number;
  truncated: boolean;
  candidates?: number;
  exact_tests?: number;
};

export type Info = {
  version: string;
  key_level: number;
  count_levels: [number, number];
  points: number;
  zones: number;
  bounds: Rect;
  sim: { running: boolean; objects: number; tick_ms: number; updates_per_sec: number };
};

/** Column-oriented result: one typed array per numeric column. */
export type PointsBatch = {
  length: number;
  id: Uint32Array;
  lng: Float64Array;
  lat: Float64Array;
  heading: Float32Array;
  speed: Float32Array;
};

export type AggregateBatch = {
  length: number;
  token: string[];
  level: Uint8Array;
  count: Uint32Array;
};

export type ZoneCountsBatch = {
  length: number;
  zone_id: Uint32Array;
  count: Uint32Array;
};

export type KnnBatch = {
  length: number;
  id: Uint32Array;
  lng: Float64Array;
  lat: Float64Array;
  distance_m: Float64Array;
};

export type Plan = {
  cells: { token: string; level: number; range: number }[];
  ranges: { first_token: string; last_token: string; scanned: number; returned: number }[];
  stats: Stats;
};

export type ZoneProperties = { zone_id: number; name: string; borough: string };
export type ZonesCollection = FeatureCollection<Polygon | MultiPolygon, ZoneProperties>;

/** A tabular response plus the parsed X-Query-Stats header. */
export type WithStats<T> = { data: T; stats: Stats | null; serverMs: number | null };
