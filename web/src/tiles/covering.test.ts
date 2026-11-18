import { WebMercatorViewport } from '@deck.gl/core';
import { describe, expect, it } from 'vitest';
import { coveringTiles, quadIntersectsBox } from './covering';
import { FAR_RANGE_SCREENS, footprintRect, groundFootprint, lngLatToTile, lngLatToUnit, mapZoomToTileZ, tileToRect, unitToLngLat } from './geometry';

const NYC = { longitude: -73.98, latitude: 40.75 };
const view = (o: { zoom?: number; pitch?: number; bearing?: number; width?: number; height?: number } = {}) =>
  new WebMercatorViewport({ width: 1200, height: 800, ...NYC, zoom: 14, pitch: 0, bearing: 0, ...o });

const tileZ = (zoom: number) => mapZoomToTileZ(zoom);
const unitPerPx = (vp: WebMercatorViewport) => 1 / (512 * 2 ** vp.zoom);

describe('groundFootprint', () => {
  it('is the plain viewport bounds when looking straight down', () => {
    const vp = view();
    const r = footprintRect(vp);
    const [w, s, e, n] = vp.getBounds();
    expect(r.west).toBeCloseTo(w, 6);
    expect(r.south).toBeCloseTo(s, 6);
    expect(r.east).toBeCloseTo(e, 6);
    expect(r.north).toBeCloseTo(n, 6);
  });

  it('is not trimmed straight down however wide the window', () => {
    const vp = view({ width: 2400, height: 500 });
    const [tl, tr] = groundFootprint(vp);
    const [lng] = unitToLngLat(tl);
    expect(lng).toBeCloseTo(vp.unproject([0, 0])[0]!, 6);
    expect(unitToLngLat(tr)[0]).toBeCloseTo(vp.unproject([2400, 0])[0]!, 6);
  });

  it('stays bounded as the camera tips toward the horizon', () => {
    const flatArea = (() => {
      const r = footprintRect(view());
      return (r.east - r.west) * (r.north - r.south);
    })();
    for (const pitch of [30, 45, 60, 70, 75, 80, 85]) {
      const r = footprintRect(view({ pitch }));
      for (const v of Object.values(r)) expect(Number.isFinite(v)).toBe(true);
      const area = (r.east - r.west) * (r.north - r.south);
      // Looking toward the horizon adds ground, but never an unbounded amount.
      expect(area).toBeLessThan(flatArea * 14);
      expect(area).toBeGreaterThan(flatArea * 0.5);
    }
  });

  it('never reaches farther than the far range ahead of the centre', () => {
    const vp = view({ pitch: 75 });
    const centre = lngLatToUnit(vp.longitude, vp.latitude);
    const cap = (FAR_RANGE_SCREENS * vp.height) / (512 * 2 ** vp.zoom);
    for (const p of groundFootprint(vp)) expect(Math.hypot(p[0] - centre[0], p[1] - centre[1])).toBeLessThanOrEqual(cap * 1.0001);
  });

  it('is a convex quad containing the centre, whatever the bearing', () => {
    for (const bearing of [0, 37, 90, 200, -120]) {
      const vp = view({ pitch: 65, bearing });
      const quad = groundFootprint(vp);
      const centre = lngLatToUnit(vp.longitude, vp.latitude);
      const side = quad.map((a, i) => {
        const b = quad[(i + 1) % 4]!;
        return Math.sign((b[0] - a[0]) * (centre[1] - a[1]) - (b[1] - a[1]) * (centre[0] - a[0]));
      });
      expect(new Set(side).size).toBe(1);
    }
  });

  it('keeps the centre pixel at the same ground scale when tilted (so mapZoomToTileZ holds there)', () => {
    const across = (pitch: number) => {
      const vp = view({ pitch, bearing: 0 });
      const a = lngLatToUnit(...(vp.unproject([600, 400]) as [number, number]));
      const b = lngLatToUnit(...(vp.unproject([601, 400]) as [number, number]));
      return Math.hypot(b[0] - a[0], b[1] - a[1]);
    };
    expect(across(60) / across(0)).toBeCloseTo(1, 3);
    expect(across(0)).toBeCloseTo(unitPerPx(view()), 9);
    expect(tileZ(14)).toBe(15);
  });
});

describe('quadIntersectsBox', () => {
  const quad: [number, number][] = [
    [0.2, 0.2],
    [0.8, 0.2],
    [0.5, 0.8],
    [0.5, 0.8],
  ];
  it('rejects boxes in the bounding box corner outside a slanted edge', () => {
    expect(quadIntersectsBox(quad, { x0: 0.75, y0: 0.55, x1: 0.95, y1: 0.95 })).toBe(false);
    expect(quadIntersectsBox(quad, { x0: 0.4, y0: 0.4, x1: 0.6, y1: 0.6 })).toBe(true);
  });
});

describe('coveringTiles', () => {
  it('is exactly the maxZ tiles under the viewport when looking straight down', () => {
    const vp = view();
    const z = tileZ(vp.zoom);
    const got = coveringTiles(vp, { maxZ: z });
    expect(new Set(got.map((t) => t.z))).toEqual(new Set([z]));
    const [w, s, e, n] = vp.getBounds();
    const a = lngLatToTile(w, n, z);
    const b = lngLatToTile(e, s, z);
    expect(got.length).toBe((b.x - a.x + 1) * (b.y - a.y + 1));
  });

  it('loads coarser tiles toward the horizon and keeps the centre at full detail', () => {
    const vp = view({ pitch: 70 });
    const z = tileZ(vp.zoom);
    const got = coveringTiles(vp, { maxZ: z });
    const zs = got.map((t) => t.z);
    expect(Math.max(...zs)).toBe(z);
    expect(Math.min(...zs)).toBeLessThanOrEqual(z - 1);
    const centreTile = lngLatToTile(vp.longitude, vp.latitude, z);
    expect(got).toContainEqual({ z, ...centreTile });
    // Northward (bearing 0) is away from the camera: coarser tiles lie farther north.
    const north = (t: { z: number; x: number; y: number }) => tileToRect(t).south;
    const coarse = got.filter((t) => t.z === Math.min(...zs));
    const fine = got.filter((t) => t.z === z);
    expect(Math.min(...coarse.map(north))).toBeGreaterThan(Math.min(...fine.map(north)));
  });

  it('requests far fewer tiles than loading the whole tilted footprint at full detail', () => {
    for (const pitch of [45, 60, 70, 75, 80]) {
      const vp = view({ pitch });
      const z = tileZ(vp.zoom);
      const r = footprintRect(vp);
      const a = lngLatToTile(r.west, r.north, z);
      const b = lngLatToTile(r.east, r.south, z);
      const naive = (b.x - a.x + 1) * (b.y - a.y + 1);
      const got = coveringTiles(vp, { maxZ: z }).length;
      expect(got).toBeLessThan(naive);
      expect(got).toBeLessThanOrEqual(80);
    }
    // At 75° the saving is large.
    const vp = view({ pitch: 75 });
    const z = tileZ(vp.zoom);
    const r = footprintRect(vp);
    const a = lngLatToTile(r.west, r.north, z);
    const b = lngLatToTile(r.east, r.south, z);
    expect(coveringTiles(vp, { maxZ: z }).length * 2).toBeLessThan((b.x - a.x + 1) * (b.y - a.y + 1));
  });

  it('covers every visible ground point exactly once (no gaps, no overlaps)', () => {
    for (const [pitch, bearing, zoom] of [
      [0, 0, 12],
      [60, 0, 14],
      [70, 45, 13.4],
      [75, 200, 15.2],
    ] as const) {
      const vp = view({ pitch, bearing, zoom });
      const z = tileZ(zoom);
      const tiles = coveringTiles(vp, { maxZ: z });
      const [tl, tr, br, bl] = groundFootprint(vp);
      const n = 12;
      for (let i = 1; i < n; i++) {
        for (let j = 1; j < n; j++) {
          const u = i / n;
          const v = j / n;
          const lerp = (a: number[], b: number[], t: number) => [a[0]! + (b[0]! - a[0]!) * t, a[1]! + (b[1]! - a[1]!) * t];
          const [ux, uy] = lerp(lerp(tl, tr, u), lerp(bl, br, u), v) as [number, number];
          const hits = tiles.filter((t) => {
            const s = 2 ** t.z;
            return ux >= t.x / s && ux < (t.x + 1) / s && uy >= t.y / s && uy < (t.y + 1) / s;
          });
          expect(hits.length, `pitch ${pitch} bearing ${bearing} at ${ux},${uy}`).toBe(1);
        }
      }
    }
  });

  it('honours the extent and the minimum zoom', () => {
    const vp = view({ pitch: 80, zoom: 15 });
    const z = tileZ(vp.zoom);
    expect(Math.min(...coveringTiles(vp, { maxZ: z, minZ: z - 1 }).map((t) => t.z))).toBeGreaterThanOrEqual(z - 1);
    const extent = { west: -74.0, east: -73.98, south: 40.7, north: 40.8 };
    const tiles = coveringTiles(view({ zoom: 13 }), { maxZ: 14, extent });
    expect(tiles.length).toBeGreaterThan(0);
    for (const t of tiles) {
      const r = tileToRect(t);
      expect(r.east).toBeGreaterThan(extent.west);
      expect(r.west).toBeLessThan(extent.east);
    }
  });
});
