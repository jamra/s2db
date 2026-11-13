import type { Rect } from '../api/types';

export type TileIndex = { z: number; x: number; y: number };

/** Web Mercator inverse: latitude of the top edge of tile row y at zoom z. */
export function tileYToLat(y: number, z: number): number {
  const n = Math.PI - (2 * Math.PI * y) / 2 ** z;
  return (Math.atan(Math.sinh(n)) * 180) / Math.PI;
}

export function tileXToLng(x: number, z: number): number {
  return (x / 2 ** z) * 360 - 180;
}

/** Bounding lng/lat rect of an XYZ (slippy map) tile. */
export function tileToRect({ z, x, y }: TileIndex): Rect {
  return {
    west: tileXToLng(x, z),
    east: tileXToLng(x + 1, z),
    north: tileYToLat(y, z),
    south: tileYToLat(y + 1, z),
  };
}

/** Tile containing a lng/lat at zoom z (clamped to the valid tile range). */
export function lngLatToTile(lng: number, lat: number, z: number): { x: number; y: number } {
  const n = 2 ** z;
  const clampedLat = Math.max(-85.0511287798, Math.min(85.0511287798, lat));
  const rad = (clampedLat * Math.PI) / 180;
  const x = Math.floor(((lng + 180) / 360) * n);
  const y = Math.floor(((1 - Math.log(Math.tan(rad) + 1 / Math.cos(rad)) / Math.PI) / 2) * n);
  return { x: Math.max(0, Math.min(n - 1, x)), y: Math.max(0, Math.min(n - 1, y)) };
}

export function unionRect(rects: Rect[]): Rect {
  if (rects.length === 0) throw new Error('unionRect of nothing');
  return rects.reduce((a, b) => ({
    west: Math.min(a.west, b.west),
    south: Math.min(a.south, b.south),
    east: Math.max(a.east, b.east),
    north: Math.max(a.north, b.north),
  }));
}

/** Latitude above which S2 cells look stretched in Web Mercator, so we go one level finer. */
export const HIGH_LAT = 50;

/**
 * Tile zoom → S2 aggregation level: about z + 3 (≈ 8×8 px cells on a 256 px tile at mid
 * latitudes), plus one above ~50° latitude, clamped to the server's count_levels.
 */
export function zoomToLevel(z: number, lat: number, countLevels: readonly [number, number]): number {
  const level = Math.round(z) + 3 + (Math.abs(lat) > HIGH_LAT ? 1 : 0);
  return Math.max(countLevels[0], Math.min(countLevels[1], level));
}

/** Rect of the tile's centre latitude, used to choose the level for that tile. */
export function tileCenterLat(t: TileIndex): number {
  const r = tileToRect(t);
  return (r.north + r.south) / 2;
}

/**
 * Normalise a map viewport (whose longitudes may run past ±180 after panning around the
 * world) into a contract Rect; west > east marks an antimeridian crossing.
 */
export function viewportRect(west: number, south: number, east: number, north: number): Rect {
  const clampLat = (v: number) => Math.max(-90, Math.min(90, v));
  if (east - west >= 360) return { west: -180, south: clampLat(south), east: 180, north: clampLat(north) };
  const wrap = (v: number) => (v >= -180 && v <= 180 ? v : ((((v + 180) % 360) + 360) % 360) - 180);
  return { west: wrap(west), south: clampLat(south), east: wrap(east), north: clampLat(north) };
}

/** deck.gl picks tiles of `tileSize` px against 512 px Web Mercator tiles. */
export function mapZoomToTileZ(zoom: number, tileSize = 256): number {
  return Math.round(zoom + Math.log2(512 / tileSize));
}
