import { afterEach, describe, expect, it, vi } from 'vitest';
import type { S2dbClient } from '../api/client';
import type { AggregateBatch, Filter, PointsBatch, Rect, WithStats } from '../api/types';
import { cellIdFromLatLng, toToken } from '../s2';
import { lngLatToTile, mapZoomToTileZ, tileToRect, unionRect, viewportRect, zoomToLevel } from './geometry';
import { TileLoader, concatRows, shouldFetchPoints, tileKey, type TileQuery } from './loader';
import { LruCache } from './lru';
import { RefreshClock } from './refresh';
import { keepContentRefinement, type RefinableTile } from './refinement';

describe('tileToRect', () => {
  it('covers the world at z0', () => {
    const r = tileToRect({ z: 0, x: 0, y: 0 });
    expect(r.west).toBe(-180);
    expect(r.east).toBe(180);
    expect(r.north).toBeCloseTo(85.0511287798, 8);
    expect(r.south).toBeCloseTo(-85.0511287798, 8);
  });

  it('splits z1 at the equator and prime meridian', () => {
    const r = tileToRect({ z: 1, x: 1, y: 1 });
    expect(r).toEqual({ west: 0, east: 180, north: 0, south: expect.closeTo(-85.0511287798, 8) });
  });

  it('matches a known NYC tile', () => {
    // z12 tile containing Times Square is 1206/1539
    const r = tileToRect({ z: 12, x: 1206, y: 1539 });
    expect(r.west).toBeCloseTo(-74.0039, 3);
    expect(r.east).toBeCloseTo(-73.9160, 3);
    expect(r.north).toBeCloseTo(40.7807, 3);
    expect(r.south).toBeCloseTo(40.7140, 3);
    expect(lngLatToTile(-73.9855, 40.758, 12)).toEqual({ x: 1206, y: 1539 });
  });

  it('round-trips through lngLatToTile', () => {
    for (const [z, x, y] of [
      [3, 2, 3],
      [10, 301, 385],
      [16, 19300, 24630],
    ] as const) {
      const r = tileToRect({ z, x, y });
      expect(lngLatToTile((r.west + r.east) / 2, (r.north + r.south) / 2, z)).toEqual({ x, y });
    }
  });

  it('unions rects', () => {
    const u = unionRect([tileToRect({ z: 2, x: 1, y: 1 }), tileToRect({ z: 2, x: 2, y: 1 })]);
    expect(u.west).toBe(-90);
    expect(u.east).toBe(90);
  });
});

describe('zoomToLevel', () => {
  const levels = [2, 16] as const;
  it('is about z + 3', () => {
    expect(zoomToLevel(10, 40.7, levels)).toBe(13);
    expect(zoomToLevel(10.4, 40.7, levels)).toBe(13);
  });
  it('adds one above ~50° latitude', () => {
    expect(zoomToLevel(10, 51, levels)).toBe(14);
    expect(zoomToLevel(10, -60, levels)).toBe(14);
  });
  it('clamps to count_levels', () => {
    expect(zoomToLevel(0, 0, levels)).toBe(3);
    expect(zoomToLevel(0, 0, [5, 16])).toBe(5);
    expect(zoomToLevel(15, 40, levels)).toBe(16);
    expect(zoomToLevel(20, 60, levels)).toBe(16);
  });
});

describe('shouldFetchPoints', () => {
  it('needs z ≥ 12 and a sum ≤ 4000', () => {
    expect(shouldFetchPoints(12, 4000)).toBe(true);
    expect(shouldFetchPoints(12, 4001)).toBe(false);
    expect(shouldFetchPoints(11, 10)).toBe(false);
    expect(shouldFetchPoints(16, 0)).toBe(true);
  });
});

describe('LruCache', () => {
  it('evicts the least recently used entry', () => {
    const c = new LruCache<string, number>(2);
    c.set('a', 1);
    c.set('b', 2);
    expect(c.get('a')).toBe(1); // a is now most recent
    c.set('c', 3);
    expect(c.has('b')).toBe(false);
    expect(c.get('a')).toBe(1);
    expect(c.get('c')).toBe(3);
    expect(c.size).toBe(2);
  });
});

describe('RefreshClock', () => {
  afterEach(() => vi.useRealTimers());
  it('bumps the version every 2 s only while live', () => {
    vi.useFakeTimers();
    const clock = new RefreshClock();
    const seen: number[] = [];
    clock.onChange((v) => seen.push(v));
    vi.advanceTimersByTime(5000);
    expect(clock.version).toBe(0);
    clock.setLive(true);
    vi.advanceTimersByTime(4100);
    expect(clock.version).toBe(2);
    clock.setLive(false);
    vi.advanceTimersByTime(10000);
    expect(seen).toEqual([1, 2]);
  });
});

// --- TileLoader against a fake client -------------------------------------------------

type Pt = { lng: number; lat: number; dataset?: string; kind?: string };

function fakeClient(points: Pt[]) {
  const calls: { endpoint: string; rect: Rect; level?: number; filter: Filter }[] = [];
  const inRect = (p: Pt, r: Rect) => p.lng >= r.west && p.lng <= r.east && p.lat >= r.south && p.lat <= r.north;
  const ds = (p: Pt) => p.dataset ?? 'a';
  const matches = (p: Pt, f: Filter) => (!f.datasets || f.datasets.includes(ds(p))) && (!f.kinds || f.kinds.includes(p.kind ?? ''));
  const client: Pick<S2dbClient, 'aggregate' | 'points'> = {
    async aggregate(req): Promise<WithStats<AggregateBatch>> {
      const { rect, level, max_cells: _, ...filter } = req;
      calls.push({ endpoint: 'aggregate', rect, level, filter });
      const counts = new Map<string, number>();
      for (const p of points) {
        if (!inRect(p, req.rect) || !matches(p, filter)) continue;
        const t = toToken(cellIdFromLatLng(p.lat, p.lng, req.level));
        counts.set(t, (counts.get(t) ?? 0) + 1);
      }
      const token = [...counts.keys()];
      return {
        data: {
          length: token.length,
          token,
          level: new Uint8Array(token.length).fill(req.level),
          count: Uint32Array.from(counts.values()),
        },
        stats: null,
        serverMs: null,
      };
    },
    async points(req): Promise<WithStats<PointsBatch>> {
      const { rect, limit: _l, max_cells: _m, ...filter } = req;
      calls.push({ endpoint: 'points', rect, filter });
      const sel = points.filter((p) => inRect(p, req.rect) && matches(p, filter));
      const n = sel.length;
      return {
        data: {
          length: n,
          id: Uint32Array.from(sel.map((_, i) => i)),
          lng: Float64Array.from(sel.map((p) => p.lng)),
          lat: Float64Array.from(sel.map((p) => p.lat)),
          heading: new Float32Array(n),
          speed: new Float32Array(n),
          dataset: Uint16Array.from(sel, (p) => (ds(p) === 'a' ? 1 : 2)),
          kind: sel.map((p) => p.kind ?? ''),
          route: sel.map(() => ''),
          updated_at: new Uint32Array(n),
          attr1: new Float32Array(n),
          attr2: new Float32Array(n),
        },
        stats: null,
        serverMs: null,
      };
    },
  };
  return { client, calls };
}

function scatter(rect: Rect, n: number): Pt[] {
  const out: Pt[] = [];
  let s = 1;
  const r = () => ((s = (s * 16807) % 2147483647) / 2147483647);
  for (let i = 0; i < n; i++) out.push({ lng: rect.west + r() * (rect.east - rect.west), lat: rect.south + r() * (rect.north - rect.south) });
  return out;
}

describe('TileLoader', () => {
  const q: TileQuery = { maxCells: 16, parts: [{ key: 'L0', groups: [{}] }] };
  const countLevels = () => [2, 16] as const;

  it('batches neighbouring tiles into one aggregate request and splits cells by centre', async () => {
    const tiles = [0, 1].flatMap((dx) => [0, 1].map((dy) => ({ z: 10, x: 300 + dx, y: 384 + dy })));
    const area = unionRect(tiles.map(tileToRect));
    const { client, calls } = fakeClient(scatter(area, 5000));
    const loader = new TileLoader(client, { countLevels });
    const results = await Promise.all(tiles.map((t) => loader.load(t, q)));
    expect(calls).toHaveLength(1);
    expect(calls[0]!.level).toBe(13);
    const totals = results.map((r) => r.total);
    // Edge cells whose centre lies outside the 2×2 block belong to neighbouring tiles.
    const sum = totals.reduce((a, b) => a + b, 0);
    expect(sum).toBeLessThanOrEqual(5000);
    expect(sum).toBeGreaterThan(4800);
    expect(totals.every((t) => t > 1000)).toBe(true);
    const allTokens = results.flatMap((r) => (r.kind === 'density' ? r.tokens : []));
    expect(new Set(allTokens).size).toBe(allTokens.length); // no cell drawn twice
    expect(results.every((r) => r.kind === 'density')).toBe(true);
  });

  it('switches sparse tiles at z ≥ 12 to points', async () => {
    const dense = { z: 13, x: 2412, y: 3078 };
    const sparse = { z: 13, x: 2413, y: 3078 };
    const pts = [...scatter(tileToRect(dense), 6000), ...scatter(tileToRect(sparse), 300)];
    const { client, calls } = fakeClient(pts);
    const loader = new TileLoader(client, { countLevels });
    const [a, b] = await Promise.all([loader.load(dense, q), loader.load(sparse, q)]);
    expect(a.kind).toBe('density');
    expect(b.kind).toBe('points');
    expect(b.kind === 'points' && b.points.length).toBe(300);
    expect(calls.map((c) => c.endpoint)).toEqual(['aggregate', 'points']);
    // The points request only covers the sparse tile.
    expect(calls[1]!.rect).toEqual(tileToRect(sparse));
  });

  it('never shows points below z12', async () => {
    const t = { z: 11, x: 603, y: 769 };
    const { client } = fakeClient(scatter(tileToRect(t), 10));
    const loader = new TileLoader(client, { countLevels });
    expect((await loader.load(t, q)).kind).toBe('density');
  });

  it('caches by tile + data version', async () => {
    const t = { z: 10, x: 301, y: 385 };
    const { client, calls } = fakeClient(scatter(tileToRect(t), 100));
    const loader = new TileLoader(client, { countLevels });
    await loader.load(t, q);
    await loader.load(t, q);
    expect(calls).toHaveLength(1);
    const v1: TileQuery = { ...q, parts: [{ key: 'L1', groups: [{}] }] };
    await loader.load(t, v1);
    expect(calls).toHaveLength(2);
    await loader.load(t, { ...v1, maxCells: 32 });
    expect(calls).toHaveLength(3);
    expect(tileKey(t, q)).toBe('10/301/385:mc16|L0');
  });

  it('refetches only the live part when the clock ticks; static stays cached', async () => {
    const t = { z: 10, x: 301, y: 385 };
    const r = tileToRect(t);
    const [dx, dy] = [(r.east - r.west) / 4, (r.north - r.south) / 4];
    // Inner half of the tile, so no cell centre falls in a neighbouring tile.
    const area = { west: r.west + dx, east: r.east - dx, south: r.south + dy, north: r.north - dy };
    const pts = [...scatter(area, 50).map((p) => ({ ...p, dataset: 'a' })), ...scatter(area, 30).map((p) => ({ ...p, dataset: 'b' }))];
    const { client, calls } = fakeClient(pts);
    const loader = new TileLoader(client, { countLevels });
    const query = (live: number): TileQuery => ({
      maxCells: 16,
      parts: [
        { key: `L${live}`, datasets: ['a'], groups: [{ datasets: ['a'] }] },
        { key: 'S0', datasets: ['b'], groups: [{ datasets: ['b'] }] },
      ],
    });
    const first = await loader.load(t, query(0));
    expect(first.total).toBe(80); // both parts summed into one tile
    expect(calls.map((c) => c.filter.datasets)).toEqual([['a'], ['b']]);
    calls.length = 0;
    await loader.load(t, query(1));
    expect(calls.map((c) => [c.endpoint, c.filter.datasets])).toEqual([['aggregate', ['a']]]);
  });

  it('passes the datasets filter to aggregate and one points request per filter group', async () => {
    const t = { z: 13, x: 2413, y: 3078 };
    const area = tileToRect(t);
    const pts = [
      ...scatter(area, 40).map((p, i) => ({ ...p, dataset: 'a', kind: i % 2 ? 'x' : 'y' })),
      ...scatter(area, 20).map((p) => ({ ...p, dataset: 'b' })),
    ];
    const { client, calls } = fakeClient(pts);
    const loader = new TileLoader(client, { countLevels });
    const res = await loader.load(t, {
      maxCells: 16,
      parts: [{ key: 'S0', datasets: ['a', 'b'], groups: [{ datasets: ['b'] }, { datasets: ['a'], kinds: ['x'] }] }],
    });
    expect(calls.map((c) => [c.endpoint, c.filter])).toEqual([
      ['aggregate', { datasets: ['a', 'b'] }],
      ['points', { datasets: ['b'] }],
      ['points', { datasets: ['a'], kinds: ['x'] }],
    ]);
    expect(res.kind).toBe('points');
    expect(res.kind === 'points' && res.points.length).toBe(40); // 20 of b + 20 of a with kind x
    expect(res.kind === 'points' && Array.from(new Set(res.points.dataset)).sort()).toEqual([1, 2]);
  });

  it('shows an empty tile without requests when no dataset is selected', async () => {
    const { client, calls } = fakeClient(scatter(tileToRect({ z: 10, x: 301, y: 385 }), 10));
    const loader = new TileLoader(client, { countLevels });
    const res = await loader.load({ z: 13, x: 2413, y: 3078 }, { maxCells: 16, parts: [] });
    expect(res).toMatchObject({ kind: 'density', total: 0 });
    expect(calls).toHaveLength(0);
  });

  it('does not batch across aligned blocks', async () => {
    const { client, calls } = fakeClient([]);
    const loader = new TileLoader(client, { countLevels, blockSize: 4 });
    await Promise.all([loader.load({ z: 10, x: 303, y: 384 }, q), loader.load({ z: 10, x: 304, y: 384 }, q)]);
    expect(calls).toHaveLength(2);
  });

  it('rejects an aborted caller without cancelling the shared batch', async () => {
    const t = { z: 10, x: 301, y: 385 };
    const { client, calls } = fakeClient(scatter(tileToRect(t), 10));
    const loader = new TileLoader(client, { countLevels });
    const ac = new AbortController();
    const aborted = loader.load(t, q, ac.signal);
    const other = loader.load(t, q);
    ac.abort();
    await expect(aborted).rejects.toThrow(/aborted/);
    expect((await other).total).toBe(10);
    expect(calls).toHaveLength(1);
  });

  it('propagates request errors to every tile in the batch', async () => {
    const client = {
      aggregate: () => Promise.reject(new Error('boom')),
      points: () => Promise.reject(new Error('unused')),
    };
    const loader = new TileLoader(client, { countLevels });
    const ps = [loader.load({ z: 10, x: 300, y: 384 }, q), loader.load({ z: 10, x: 301, y: 384 }, q)];
    for (const p of ps) await expect(p).rejects.toThrow('boom');
  });
});

describe('viewportRect', () => {
  it('passes a normal viewport through', () => {
    expect(viewportRect(-74.1, 40.6, -73.8, 40.9)).toEqual({ west: -74.1, south: 40.6, east: -73.8, north: 40.9 });
  });
  it('wraps longitudes and marks antimeridian crossings', () => {
    const r = viewportRect(170, -10, 190, 10);
    expect(r.west).toBe(170);
    expect(r.east).toBeCloseTo(-170);
    expect(viewportRect(-380, 0, -350, 1).west).toBeCloseTo(-20);
  });
  it('covers the world when zoomed far out and clamps latitude', () => {
    expect(viewportRect(-500, -100, 500, 100)).toEqual({ west: -180, south: -90, east: 180, north: 90 });
  });
  it('maps map zoom to 256 px tile z', () => {
    expect(mapZoomToTileZ(10)).toBe(11);
    expect(mapZoomToTileZ(10.4, 512)).toBe(10);
  });
});

describe('keepContentRefinement', () => {
  const tile = (o: Partial<RefinableTile> = {}): RefinableTile => ({ isSelected: false, isVisible: true, content: null, ...o });

  it('shows selected tiles with (possibly stale) content and nothing else', () => {
    const parent = tile({ content: 'old-parent' });
    const a = tile({ isSelected: true, content: 'a' });
    const loading = tile({ isSelected: true });
    const stray = tile({ content: 'other zoom' });
    keepContentRefinement([parent, a, loading, stray]);
    expect([parent.isVisible, a.isVisible, loading.isVisible, stray.isVisible]).toEqual([false, true, false, false]);
  });
});

describe('concatRows', () => {
  it('concatenates every column', () => {
    const mk = (id: number, kind: string): PointsBatch => ({
      length: 1,
      id: Uint32Array.of(id),
      lng: Float64Array.of(id),
      lat: Float64Array.of(-id),
      heading: Float32Array.of(1),
      speed: Float32Array.of(2),
      dataset: Uint16Array.of(id),
      kind: [kind],
      route: ['r'],
      updated_at: Uint32Array.of(100 + id),
      attr1: Float32Array.of(id / 2),
      attr2: Float32Array.of(0),
    });
    const b = concatRows([mk(1, 'x'), mk(2, 'y')]);
    expect(b.length).toBe(2);
    expect(Array.from(b.id)).toEqual([1, 2]);
    expect(Array.from(b.dataset)).toEqual([1, 2]);
    expect(b.kind).toEqual(['x', 'y']);
    expect(Array.from(b.updated_at)).toEqual([101, 102]);
    expect(Array.from(b.attr1)).toEqual([0.5, 1]);
  });
});
