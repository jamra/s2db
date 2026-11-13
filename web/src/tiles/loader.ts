import type { S2dbClient } from '../api/client';
import type { PointsBatch, Rect, Stats } from '../api/types';
import { tokenCenter } from '../s2';
import { lngLatToTile, tileCenterLat, tileToRect, unionRect, zoomToLevel, type TileIndex } from './geometry';
import { LruCache } from './lru';

/** Max summed count for which a tile switches from density cells to raw points. */
export const POINTS_MAX_COUNT = 4000;
/** Minimum tile zoom at which raw points may be shown. */
export const POINTS_MIN_ZOOM = 12;

export type DensityTile = {
  kind: 'density';
  tile: TileIndex;
  level: number;
  total: number;
  tokens: string[];
  counts: Uint32Array;
};

export type PointsTile = {
  kind: 'points';
  tile: TileIndex;
  level: number;
  total: number;
  points: PointsBatch;
};

export type TileData = DensityTile | PointsTile;

/** Pure decision: show points when the tile is zoomed in enough and sparse enough. */
export function shouldFetchPoints(z: number, total: number): boolean {
  return z >= POINTS_MIN_ZOOM && total <= POINTS_MAX_COUNT;
}

export type TileQuery = { maxCells: number; version: number };

export function tileKey(t: TileIndex, q: TileQuery): string {
  return `${t.z}/${t.x}/${t.y}@v${q.version}:mc${q.maxCells}`;
}

type Pending = {
  tile: TileIndex;
  key: string;
  level: number;
  query: TileQuery;
  resolve: (d: TileData) => void;
  reject: (e: unknown) => void;
};

export type LoaderOptions = {
  countLevels: () => readonly [number, number];
  /** Tiles requested within this window are coalesced into batched requests. */
  batchWindowMs?: number;
  /** Batches never span more than blockSize × blockSize tiles (aligned blocks). */
  blockSize?: number;
  cacheSize?: number;
  onStats?: (endpoint: 'aggregate' | 'points', stats: Stats) => void;
};

type Client = Pick<S2dbClient, 'aggregate' | 'points'>;

function abortError(): Error {
  return new DOMException('Tile request aborted', 'AbortError');
}

/**
 * Loads density/points tiles. Requests issued close together (as TileLayer does for a
 * viewport) are grouped by aligned tile blocks into one /api/aggregate (and, where needed,
 * one /api/points) call over the union rect, then split back per tile: S2 cells by their
 * centre (so a cell straddling two tiles is drawn exactly once), points by position.
 */
export class TileLoader {
  private readonly cache: LruCache<string, TileData>;
  private readonly inflight = new Map<string, Promise<TileData>>();
  private queue: Pending[] = [];
  private timer: ReturnType<typeof setTimeout> | null = null;
  private readonly windowMs: number;
  private readonly blockSize: number;
  /** Number of HTTP requests issued, for tests and diagnostics. */
  requests = 0;

  constructor(
    private readonly client: Client,
    private readonly opts: LoaderOptions,
  ) {
    this.cache = new LruCache(opts.cacheSize ?? 512);
    this.windowMs = opts.batchWindowMs ?? 8;
    this.blockSize = opts.blockSize ?? 4;
  }

  load(tile: TileIndex, query: TileQuery, signal?: AbortSignal): Promise<TileData> {
    const key = tileKey(tile, query);
    const cached = this.cache.get(key);
    if (cached) return Promise.resolve(cached);
    let p = this.inflight.get(key);
    if (!p) {
      p = new Promise<TileData>((resolve, reject) => {
        const level = zoomToLevel(tile.z, tileCenterLat(tile), this.opts.countLevels());
        this.queue.push({ tile, key, level, query, resolve, reject });
        this.timer ??= setTimeout(() => this.flush(), this.windowMs);
      });
      this.inflight.set(key, p);
      const clear = () => this.inflight.delete(key);
      p.then(clear, clear);
    }
    if (!signal) return p;
    // Shared batch requests keep running; only this caller stops waiting.
    return new Promise<TileData>((resolve, reject) => {
      if (signal.aborted) return reject(abortError());
      signal.addEventListener('abort', () => reject(abortError()), { once: true });
      p.then(resolve, reject);
    });
  }

  /** Issue all queued requests now. */
  flush(): Promise<void> {
    if (this.timer) clearTimeout(this.timer);
    this.timer = null;
    const groups = new Map<string, Pending[]>();
    for (const p of this.queue) {
      const b = this.blockSize;
      const k = `${p.tile.z}:${p.level}:${Math.floor(p.tile.x / b)}:${Math.floor(p.tile.y / b)}:${p.query.version}:${p.query.maxCells}`;
      const g = groups.get(k);
      if (g) g.push(p);
      else groups.set(k, [p]);
    }
    this.queue = [];
    return Promise.all([...groups.values()].map((g) => this.runGroup(g))).then(() => undefined);
  }

  private async runGroup(group: Pending[]): Promise<void> {
    try {
      const results = await this.fetchGroup(group);
      for (const p of group) {
        const data = results.get(p.key)!;
        this.cache.set(p.key, data);
        p.resolve(data);
      }
    } catch (err) {
      for (const p of group) p.reject(err);
    }
  }

  private async fetchGroup(group: Pending[]): Promise<Map<string, TileData>> {
    const first = group[0]!;
    const { z } = first.tile;
    const { level } = first;
    const maxCells = first.query.maxCells;
    const byXY = new Map<string, Pending>();
    for (const p of group) byXY.set(`${p.tile.x}/${p.tile.y}`, p);

    const rect = unionRect(group.map((p) => tileToRect(p.tile)));
    this.requests++;
    const agg = await this.client.aggregate({ rect, level, max_cells: maxCells });
    if (agg.stats) this.opts.onStats?.('aggregate', agg.stats);

    const perTile = new Map<string, { tokens: string[]; counts: number[]; total: number }>();
    for (const p of group) perTile.set(p.key, { tokens: [], counts: [], total: 0 });
    const { token, count } = agg.data;
    for (let i = 0; i < agg.data.length; i++) {
      const [lng, lat] = tokenCenter(token[i]!);
      const t = lngLatToTile(lng, lat, z);
      const owner = byXY.get(`${t.x}/${t.y}`);
      if (!owner) continue; // centre lies in a tile outside this batch; that tile draws it
      const acc = perTile.get(owner.key)!;
      acc.tokens.push(token[i]!);
      acc.counts.push(count[i]!);
      acc.total += count[i]!;
    }

    const out = new Map<string, TileData>();
    const wantPoints: Pending[] = [];
    for (const p of group) {
      const acc = perTile.get(p.key)!;
      if (shouldFetchPoints(z, acc.total)) wantPoints.push(p);
      else
        out.set(p.key, {
          kind: 'density',
          tile: p.tile,
          level,
          total: acc.total,
          tokens: acc.tokens,
          counts: Uint32Array.from(acc.counts),
        });
    }
    if (wantPoints.length) {
      const pts = await this.fetchPoints(wantPoints, z, unionRect(wantPoints.map((p) => tileToRect(p.tile))), maxCells);
      for (const p of wantPoints) {
        const batch = pts.get(p.key)!;
        out.set(p.key, { kind: 'points', tile: p.tile, level, total: batch.length, points: batch });
      }
    }
    return out;
  }

  private async fetchPoints(tiles: Pending[], z: number, rect: Rect, maxCells: number): Promise<Map<string, PointsBatch>> {
    this.requests++;
    // Each tile holds ≤ POINTS_MAX_COUNT whole-cell points, so this limit is never hit.
    const limit = Math.min(200_000, tiles.length * POINTS_MAX_COUNT * 2);
    const res = await this.client.points({ rect, limit, max_cells: maxCells });
    if (res.stats) this.opts.onStats?.('points', res.stats);
    const byXY = new Map<string, number>();
    tiles.forEach((p, i) => byXY.set(`${p.tile.x}/${p.tile.y}`, i));
    const idx: number[][] = tiles.map(() => []);
    const { lng, lat } = res.data;
    for (let i = 0; i < res.data.length; i++) {
      const t = lngLatToTile(lng[i]!, lat[i]!, z);
      const k = byXY.get(`${t.x}/${t.y}`);
      if (k !== undefined) idx[k]!.push(i);
    }
    const out = new Map<string, PointsBatch>();
    tiles.forEach((p, k) => out.set(p.key, selectRows(res.data, idx[k]!)));
    return out;
  }

  clearCache(): void {
    this.cache.clear();
  }
}

export function selectRows(b: PointsBatch, rows: number[]): PointsBatch {
  const n = rows.length;
  const out: PointsBatch = {
    length: n,
    id: new Uint32Array(n),
    lng: new Float64Array(n),
    lat: new Float64Array(n),
    heading: new Float32Array(n),
    speed: new Float32Array(n),
  };
  for (let i = 0; i < n; i++) {
    const r = rows[i]!;
    out.id[i] = b.id[r]!;
    out.lng[i] = b.lng[r]!;
    out.lat[i] = b.lat[r]!;
    out.heading[i] = b.heading[r]!;
    out.speed[i] = b.speed[r]!;
  }
  return out;
}
