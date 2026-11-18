import type { WebMercatorViewport } from '@deck.gl/core';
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

/**
 * deck.gl picks tiles of `tileSize` px against 512 px Web Mercator tiles. Tilting does not
 * change this for the screen centre (MapLibre keeps the camera-to-centre distance fixed), so
 * it is the zoom of the centre pixel; nearer ground is finer and farther ground coarser
 * (see `coveringTiles`).
 */
export function mapZoomToTileZ(zoom: number, tileSize = 256): number {
  return Math.round(zoom + Math.log2(512 / tileSize));
}

/** Web Mercator unit square: x east and y south, both 0..1 over the world. */
export type UnitPoint = [x: number, y: number];

export function lngLatToUnit(lng: number, lat: number): UnitPoint {
  const rad = (Math.max(-85.0511287798, Math.min(85.0511287798, lat)) * Math.PI) / 180;
  return [(lng + 180) / 360, (1 - Math.log(Math.tan(rad) + 1 / Math.cos(rad)) / Math.PI) / 2];
}

export function unitToLngLat([x, y]: UnitPoint): [lng: number, lat: number] {
  return [x * 360 - 180, (Math.atan(Math.sinh(Math.PI * (1 - 2 * y))) * 180) / Math.PI];
}

/**
 * How far ahead of the centre a tilted view loads data, in screen heights. Above a ~60° pitch
 * the top of the screen reaches the horizon, whose ground distance grows without bound;
 * everything beyond this is haze and not worth a request. Chosen to exceed the top-down
 * half-diagonal for any window up to ~6:1, so an untilted view is never trimmed.
 */
export const FAR_RANGE_SCREENS = 3;

const WORLD_PX = 512;

/**
 * The ground area a (possibly tilted and rotated) camera covers, as a quad in the Web
 * Mercator unit square: top-left, top-right, bottom-right, bottom-left of the screen. The
 * top edge is moved down from the screen top when it would lie beyond the horizon or farther
 * than `farScreens` screen heights from the centre.
 */
export function groundFootprint(vp: WebMercatorViewport, farScreens = FAR_RANGE_SCREENS): [UnitPoint, UnitPoint, UnitPoint, UnitPoint] {
  const { width, height, pitch } = vp;
  const centre = lngLatToUnit(vp.longitude, vp.latitude);
  const unitPx = WORLD_PX * 2 ** vp.zoom; // pixels per unit at the screen centre
  const cap = Math.max(0.5 * Math.hypot(width, height), farScreens * height) / unitPx;
  const ground = (x: number, y: number): UnitPoint => {
    const [lng, lat] = vp.unproject([x, y], { targetZ: 0 }) as [number, number];
    return lngLatToUnit(lng, lat);
  };
  const dist = (p: UnitPoint) => Math.hypot(p[0] - centre[0], p[1] - centre[1]);
  const within = (y: number) => {
    const d = dist(ground(0, y));
    return Number.isFinite(d) && d <= cap;
  };
  // Rays above y_horizon never reach the ground.
  const yHorizon = pitch > 0 ? height / 2 - (vp.altitude * height) / Math.tan((pitch * Math.PI) / 180) : -Infinity;
  let top = Math.max(0, yHorizon);
  if (!within(top)) {
    let lo = top; // too far
    let hi = height; // within
    for (let i = 0; i < 50; i++) {
      const mid = (lo + hi) / 2;
      if (within(mid)) hi = mid;
      else lo = mid;
    }
    top = hi;
  }
  return [ground(0, top), ground(width, top), ground(width, height), ground(0, height)];
}

/** Lng/lat bounding rect of `groundFootprint` (west > east marks an antimeridian crossing). */
export function footprintRect(vp: WebMercatorViewport, farScreens = FAR_RANGE_SCREENS): Rect {
  const lngLat = groundFootprint(vp, farScreens).map(unitToLngLat);
  const lngs = lngLat.map((p) => p[0]);
  const lats = lngLat.map((p) => p[1]);
  return viewportRect(Math.min(...lngs), Math.min(...lats), Math.max(...lngs), Math.max(...lats));
}
