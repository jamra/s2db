import type { DatasetInfo, Info, KnnBatch, Plan, Stats, ZoneCountsBatch, ZonesCollection } from './api/types';
import { emptySelection, type DatasetSelection } from './datasets';

export type LayerToggles = { density: boolean; points: boolean; zones: boolean; plan: boolean };

export type AppState = {
  toggles: LayerToggles;
  maxCells: number;
  live: boolean;
  k: number;
  info: Info | null;
  /** From /api/datasets (ordered by id); null until first loaded. */
  datasets: DatasetInfo[] | null;
  selection: DatasetSelection;
  /** Bumped when an enabled static dataset changes (count or last update), to reload it. */
  staticVersion: number;
  /** Latest error talking to the API (null when healthy). */
  error: { message: string; unreachable: boolean } | null;
  plan: Plan | null;
  zones: ZonesCollection | null;
  zoneCounts: { byZone: Map<number, number>; max: number; stats: Stats | null } | null;
  knn: { origin: [number, number]; result: KnnBatch; stats: Stats | null } | null;
};

export function initialState(): AppState {
  return {
    toggles: { density: true, points: true, zones: false, plan: false },
    maxCells: 16,
    live: true,
    k: 20,
    info: null,
    datasets: null,
    selection: emptySelection(),
    staticVersion: 0,
    error: null,
    plan: null,
    zones: null,
    zoneCounts: null,
    knn: null,
  };
}

/** Zone counts summed over one response per filter group. */
export function zoneCountsFrom(batches: ZoneCountsBatch[], stats: Stats | null): NonNullable<AppState['zoneCounts']> {
  const byZone = new Map<number, number>();
  for (const batch of batches)
    for (let i = 0; i < batch.length; i++) byZone.set(batch.zone_id[i]!, (byZone.get(batch.zone_id[i]!) ?? 0) + batch.count[i]!);
  let max = 0;
  for (const c of byZone.values()) max = Math.max(max, c);
  return { byZone, max, stats };
}

/** The k nearest rows across several kNN responses (one per filter group), by distance. */
export function mergeNearest(batches: KnnBatch[], k: number): KnnBatch {
  if (batches.length === 1) return batches[0]!;
  const rows: [KnnBatch, number][] = [];
  for (const b of batches) for (let i = 0; i < b.length; i++) rows.push([b, i]);
  rows.sort(([a, i], [b, j]) => a.distance_m[i]! - b.distance_m[j]!);
  const top = rows.slice(0, k);
  const col = <T>(f: (b: KnnBatch, i: number) => T) => top.map(([b, i]) => f(b, i));
  return {
    length: top.length,
    id: Uint32Array.from(col((b, i) => b.id[i]!)),
    lng: Float64Array.from(col((b, i) => b.lng[i]!)),
    lat: Float64Array.from(col((b, i) => b.lat[i]!)),
    distance_m: Float64Array.from(col((b, i) => b.distance_m[i]!)),
    dataset: Uint16Array.from(col((b, i) => b.dataset[i]!)),
    kind: col((b, i) => b.kind[i]!),
    route: col((b, i) => b.route[i]!),
    updated_at: Uint32Array.from(col((b, i) => b.updated_at[i]!)),
    attr1: Float32Array.from(col((b, i) => b.attr1[i]!)),
    attr2: Float32Array.from(col((b, i) => b.attr2[i]!)),
  };
}
