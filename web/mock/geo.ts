import type { Rect } from '../src/api/types.ts';

export type Ring = number[][];
export type PolygonCoords = Ring[]; // outer ring + holes
export type BBox = [number, number, number, number]; // w, s, e, n

export const EARTH_RADIUS_M = 6371008.8;

export function inRect(lng: number, lat: number, r: Rect): boolean {
  if (lat < r.south || lat > r.north) return false;
  // west > east: the rect crosses the antimeridian
  return r.west <= r.east ? lng >= r.west && lng <= r.east : lng >= r.west || lng <= r.east;
}

export function haversineM(lng1: number, lat1: number, lng2: number, lat2: number): number {
  const toRad = Math.PI / 180;
  const dLat = (lat2 - lat1) * toRad;
  const dLng = (lng2 - lng1) * toRad;
  const a = Math.sin(dLat / 2) ** 2 + Math.cos(lat1 * toRad) * Math.cos(lat2 * toRad) * Math.sin(dLng / 2) ** 2;
  return 2 * EARTH_RADIUS_M * Math.asin(Math.min(1, Math.sqrt(a)));
}

function inRing(lng: number, lat: number, ring: Ring): boolean {
  let inside = false;
  for (let i = 0, j = ring.length - 1; i < ring.length; j = i++) {
    const [xi, yi] = ring[i] as [number, number];
    const [xj, yj] = ring[j] as [number, number];
    if (yi > lat !== yj > lat && lng < ((xj - xi) * (lat - yi)) / (yj - yi) + xi) inside = !inside;
  }
  return inside;
}

export function inPolygons(lng: number, lat: number, polys: PolygonCoords[]): boolean {
  for (const poly of polys) {
    if (!poly[0] || !inRing(lng, lat, poly[0])) continue;
    let hole = false;
    for (let h = 1; h < poly.length; h++) if (inRing(lng, lat, poly[h]!)) hole = true;
    if (!hole) return true;
  }
  return false;
}

export function bboxOf(polys: PolygonCoords[]): BBox {
  let w = Infinity, s = Infinity, e = -Infinity, n = -Infinity;
  for (const p of polys)
    for (const [x, y] of p[0] as [number, number][]) {
      if (x < w) w = x;
      if (x > e) e = x;
      if (y < s) s = y;
      if (y > n) n = y;
    }
  return [w, s, e, n];
}
