import type { Info, KnnBatch, Plan, Stats, ZoneCountsBatch, ZonesCollection } from './api/types';

export type LayerToggles = { density: boolean; points: boolean; zones: boolean; plan: boolean };

export type AppState = {
  toggles: LayerToggles;
  maxCells: number;
  live: boolean;
  k: number;
  info: Info | null;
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
    error: null,
    plan: null,
    zones: null,
    zoneCounts: null,
    knn: null,
  };
}

export function zoneCountsFrom(batch: ZoneCountsBatch, stats: Stats | null): NonNullable<AppState['zoneCounts']> {
  const byZone = new Map<number, number>();
  let max = 0;
  for (let i = 0; i < batch.length; i++) {
    byZone.set(batch.zone_id[i]!, batch.count[i]!);
    max = Math.max(max, batch.count[i]!);
  }
  return { byZone, max, stats };
}
