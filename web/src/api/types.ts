import type { FeatureCollection, MultiPolygon, Polygon } from 'geojson';

// Types mirroring CONTRACT.md (v2).

export type Rect = { west: number; south: number; east: number; north: number };

export type Planner = { max_cells?: number };

/** Optional row filter. An omitted field does not filter; an empty array matches nothing. */
export type Filter = {
  datasets?: string[];
  kinds?: string[];
  routes?: string[];
  min_attr1?: number;
};

export type DatasetInfo = {
  id: number;
  name: string;
  label: string;
  live: boolean;
  ttl_s: number | null;
  count: number;
  last_update: number | null;
  attrs: [string, string];
};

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
  datasets: number;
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
} & ObjectAttributes;

/** Per-object attribute columns shared by /api/points and /api/knn. */
export type ObjectAttributes = {
  dataset: Uint16Array;
  kind: string[];
  route: string[];
  updated_at: Uint32Array;
  attr1: Float32Array;
  attr2: Float32Array;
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
} & ObjectAttributes;

export type Plan = {
  cells: { token: string; level: number; range: number }[];
  ranges: { first_token: string; last_token: string; scanned: number; returned: number }[];
  stats: Stats;
};

export type ZoneProperties = { zone_id: number; name: string; borough: string };
export type ZonesCollection = FeatureCollection<Polygon | MultiPolygon, ZoneProperties>;

/** A tabular response plus the parsed X-Query-Stats header. */
export type WithStats<T> = { data: T; stats: Stats | null; serverMs: number | null };
