import type { WebMercatorViewport } from '@deck.gl/core';
import type { Rect } from '../api/types';
import { FAR_RANGE_SCREENS, groundFootprint, lngLatToUnit, type TileIndex, type UnitPoint } from './geometry';

const WORLD_PX = 512;

type Box = { x0: number; y0: number; x1: number; y1: number };

/** Separating-axis test of a convex quad against an axis-aligned box. */
export function quadIntersectsBox(quad: readonly UnitPoint[], b: Box): boolean {
  const xs = quad.map((p) => p[0]);
  const ys = quad.map((p) => p[1]);
  if (Math.max(...xs) <= b.x0 || Math.min(...xs) >= b.x1 || Math.max(...ys) <= b.y0 || Math.min(...ys) >= b.y1) return false;
  const corners: UnitPoint[] = [
    [b.x0, b.y0],
    [b.x1, b.y0],
    [b.x1, b.y1],
    [b.x0, b.y1],
  ];
  for (let i = 0; i < quad.length; i++) {
    const a = quad[i]!;
    const c = quad[(i + 1) % quad.length]!;
    const nx = c[1] - a[1];
    const ny = a[0] - c[0];
    if (nx === 0 && ny === 0) continue; // repeated corner
    const q = quad.map((p) => p[0] * nx + p[1] * ny);
    const r = corners.map((p) => p[0] * nx + p[1] * ny);
    if (Math.min(...q) >= Math.max(...r) || Math.max(...q) <= Math.min(...r)) return false;
  }
  return true;
}

export type CoveringOptions = {
  /** Tile zoom (of the tile size in use) wanted at the screen centre, and the finest ever returned. */
  maxZ: number;
  minZ?: number;
  /** Only tiles overlapping this rect. */
  extent?: Rect | null;
  farScreens?: number;
};

/**
 * Tiles covering what a tilted camera sees: the ground footprint (trimmed at the far range,
 * see `groundFootprint`), refined down a quadtree. Tiles are chosen so each looks about as big
 * on screen as a `maxZ` tile at the screen centre, so a tile twice as deep from the camera is
 * one zoom coarser (depth is measured along the view axis, which is what scales things on
 * screen, so an untilted view is never coarsened). That keeps the near ground sharp without
 * requesting the horizon at full detail (deck.gl's own traversal only does that above 60°
 * pitch). Untilted, this is the plain set of `maxZ` tiles under the viewport.
 */
export function coveringTiles(vp: WebMercatorViewport, { maxZ, minZ = 0, extent = null, farScreens = FAR_RANGE_SCREENS }: CoveringOptions): TileIndex[] {
  const quad = groundFootprint(vp, farScreens);
  const centre = lngLatToUnit(vp.longitude, vp.latitude);
  const [cx, cy, cz] = vp.cameraPosition as [number, number, number];
  // deck's common space is 512 wide with y up; the unit square has y down.
  const camera = [cx / WORLD_PX, 1 - cy / WORLD_PX, cz / WORLD_PX] as const;
  const toCentre = [centre[0] - camera[0], centre[1] - camera[1], -camera[2]] as const;
  const refDepth = Math.hypot(...toCentre);
  const forward = toCentre.map((v) => v / refDepth);
  // Nearest depth (distance along the view axis) of a tile; depth is linear, so a corner has it.
  const minDepth = (b: Box) =>
    Math.min(
      ...[
        [b.x0, b.y0],
        [b.x1, b.y0],
        [b.x1, b.y1],
        [b.x0, b.y1],
      ].map(([px, py]) => (px! - camera[0]) * forward[0]! + (py! - camera[1]) * forward[1]! - camera[2] * forward[2]!),
    );
  const bounds: Box | null = extent && {
    x0: lngLatToUnit(extent.west, 0)[0],
    x1: lngLatToUnit(extent.east, 0)[0],
    y0: lngLatToUnit(0, extent.north)[1],
    y1: lngLatToUnit(0, extent.south)[1],
  };
  const out: TileIndex[] = [];
  const visit = (z: number, x: number, y: number): void => {
    const n = 2 ** z;
    const box = { x0: x / n, y0: y / n, x1: (x + 1) / n, y1: (y + 1) / n };
    if (!quadIntersectsBox(quad, box)) return;
    if (bounds && (box.x0 >= bounds.x1 || box.x1 <= bounds.x0 || box.y0 >= bounds.y1 || box.y1 <= bounds.y0)) return;
    if (z < maxZ) {
      const coarser = Math.max(0, Math.floor(Math.log2(Math.max(minDepth(box), 1e-12) / refDepth) + 0.5));
      if (z < Math.max(minZ, maxZ - coarser)) {
        for (let dy = 0; dy < 2; dy++) for (let dx = 0; dx < 2; dx++) visit(z + 1, 2 * x + dx, 2 * y + dy);
        return;
      }
    }
    out.push({ z, x, y });
  };
  visit(0, 0, 0);
  return out;
}
