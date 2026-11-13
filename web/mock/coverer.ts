// A deliberately simple region coverer for the mock: picks the finest single level whose
// cells covering the rect fit in max_cells (the real engine mixes levels). Good enough to
// produce realistic-looking plans, ranges and stats.
import type { Rect } from '../src/api/types.ts';
import { approxCellEdgeDeg, cellIdFromLatLng, rangeMax, rangeMin } from '../src/s2/index.ts';

const MAX_SAMPLES = 250_000;

function cellsAtLevel(rect: Rect, level: number): Set<bigint> | null {
  const midLat = (rect.south + rect.north) / 2;
  const stepLat = approxCellEdgeDeg(level) / 4;
  const stepLng = stepLat / Math.max(0.2, Math.cos((midLat * Math.PI) / 180));
  const width = rect.east >= rect.west ? rect.east - rect.west : rect.east + 360 - rect.west;
  const nx = Math.ceil(width / stepLng) + 1;
  const ny = Math.ceil((rect.north - rect.south) / stepLat) + 1;
  if (nx * ny > MAX_SAMPLES) return null;
  const out = new Set<bigint>();
  for (let iy = 0; iy < ny; iy++) {
    const lat = Math.min(rect.north, rect.south + iy * stepLat);
    for (let ix = 0; ix < nx; ix++) {
      let lng = Math.min(rect.west + width, rect.west + ix * stepLng);
      if (lng > 180) lng -= 360;
      out.add(cellIdFromLatLng(lat, lng, level));
    }
  }
  return out;
}

export function cover(rect: Rect, maxCells: number, maxLevel = 30): bigint[] {
  let best: Set<bigint> = cellsAtLevel(rect, 0)!;
  for (let level = 1; level <= maxLevel; level++) {
    const cells = cellsAtLevel(rect, level);
    if (!cells || cells.size > maxCells) break;
    best = cells;
  }
  return [...best].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
}

export type KeyRange = { min: bigint; max: bigint; cells: bigint[] };

/** Merge sorted cells whose leaf ranges are contiguous into scan ranges. */
export function mergeRanges(sortedCells: bigint[]): KeyRange[] {
  const out: KeyRange[] = [];
  for (const c of sortedCells) {
    const last = out[out.length - 1];
    if (last && rangeMin(c) <= last.max + 2n) {
      if (rangeMax(c) > last.max) last.max = rangeMax(c);
      last.cells.push(c);
    } else {
      out.push({ min: rangeMin(c), max: rangeMax(c), cells: [c] });
    }
  }
  return out;
}

/** Index of the range containing a leaf id, or -1. */
export function findRange(ranges: KeyRange[], leaf: bigint): number {
  let lo = 0;
  let hi = ranges.length - 1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    const r = ranges[mid]!;
    if (leaf < r.min) hi = mid - 1;
    else if (leaf > r.max) lo = mid + 1;
    else return mid;
  }
  return -1;
}
