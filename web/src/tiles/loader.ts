import type { S2dbClient } from '../api/client';
import type { Filter, PointsBatch, Rect, Stats } from '../api/types';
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

/**
 * One independently cached slice of a tile query (see `QueryPart`): `key` identifies its
 * filters and data version, so live parts get a new key every refresh while static parts
 * keep theirs and are served from cache.
 */
export type TilePart = { key: string; datasets?: string[]; groups: Filter[] };

export type TileQuery = { maxCells: number; parts: TilePart[] };

export function tileKey(t: TileIndex, q: TileQuery): string {
  return `${t.z}/${t.x}/${t.y}:mc${q.maxCells}${q.parts.map((p) => `|${p.key}`).join('')}`;
}

function partKey(t: TileIndex, maxCells: number, part: TilePart): string {
  return `${t.z}/${t.x}/${t.y}:mc${maxCells}|${part.key}`;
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

type CellCounts = { tokens: string[]; counts: number[] };

function abortError(): Error {
  return new DOMException('Tile request aborted', 'AbortError');
}

/**
 * Loads density/points tiles. Requests issued close together (as TileLayer does for a
 * viewport) are grouped by aligned tile blocks into one /api/aggregate (and, where needed,
 * one /api/points) call over the union rect, then split back per tile: S2 cells by their
 * centre (so a cell straddling two tiles is drawn exactly once), points by position.
 *
 * A query has one or more parts (live and static datasets). Each part's per-tile cells and
 * points are cached under the part's key, so refreshing the live part leaves static data
 * cached; the parts are merged into one tile.
 */
export class TileLoader {
  private readonly cache: LruCache<string, TileData>;
  private readonly cellCache: LruCache<string, CellCounts>;
  private readonly pointCache: LruCache<string, PointsBatch>;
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
    const size = opts.cacheSize ?? 512;
    this.cache = new LruCache(size);
    this.cellCache = new LruCache(size * 2);
    this.pointCache = new LruCache(size * 2);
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
      const parts = p.query.parts.map((x) => x.key).join('|');
      const k = `${p.tile.z}:${p.level}:${Math.floor(p.tile.x / b)}:${Math.floor(p.tile.y / b)}:${p.query.maxCells}:${parts}`;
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
    const { maxCells, parts } = first.query;

    // Cells per part, from cache where possible, then summed per tile.
    const cellsByPart = await Promise.all(parts.map((part) => this.partCells(group, part, z, level, maxCells)));
    const out = new Map<string, TileData>();
    const wantPoints: Pending[] = [];
    for (const p of group) {
      const merged = new Map<string, number>();
      for (const byTile of cellsByPart) {
        const c = byTile.get(p.key)!;
        c.tokens.forEach((t, i) => merged.set(t, (merged.get(t) ?? 0) + c.counts[i]!));
      }
      let total = 0;
      for (const c of merged.values()) total += c;
      if (parts.length && shouldFetchPoints(z, total)) wantPoints.push(p);
      else
        out.set(p.key, {
          kind: 'density',
          tile: p.tile,
          level,
          total,
          tokens: [...merged.keys()],
          counts: Uint32Array.from(merged.values()),
        });
    }
    if (wantPoints.length) {
      const pointsByPart = await Promise.all(parts.map((part) => this.partPoints(wantPoints, part, z, maxCells)));
      for (const p of wantPoints) {
        const batch = concatRows(pointsByPart.map((m) => m.get(p.key)!));
        out.set(p.key, { kind: 'points', tile: p.tile, level, total: batch.length, points: batch });
      }
    }
    return out;
  }

  /** Per-tile S2 cell counts for one part, keyed by the tile's full key. */
  private async partCells(group: Pending[], part: TilePart, z: number, level: number, maxCells: number): Promise<Map<string, CellCounts>> {
    const out = new Map<string, CellCounts>();
    const missing: Pending[] = [];
    for (const p of group) {
      const hit = this.cellCache.get(partKey(p.tile, maxCells, part));
      if (hit) out.set(p.key, hit);
      else missing.push(p);
    }
    if (!missing.length) return out;

    const byXY = new Map<string, Pending>();
    for (const p of missing) byXY.set(`${p.tile.x}/${p.tile.y}`, p);
    const fresh = new Map<string, CellCounts>();
    for (const p of missing) fresh.set(p.key, { tokens: [], counts: [] });

    const rect = unionRect(missing.map((p) => tileToRect(p.tile)));
    this.requests++;
    const agg = await this.client.aggregate({ rect, level, max_cells: maxCells, ...(part.datasets && { datasets: part.datasets }) });
    if (agg.stats) this.opts.onStats?.('aggregate', agg.stats);
    const { token, count } = agg.data;
    for (let i = 0; i < agg.data.length; i++) {
      const [lng, lat] = tokenCenter(token[i]!);
      const t = lngLatToTile(lng, lat, z);
      const owner = byXY.get(`${t.x}/${t.y}`);
      if (!owner) continue; // centre lies in a tile outside this batch; that tile draws it
      const acc = fresh.get(owner.key)!;
      acc.tokens.push(token[i]!);
      acc.counts.push(count[i]!);
    }
    for (const p of missing) {
      const c = fresh.get(p.key)!;
      this.cellCache.set(partKey(p.tile, maxCells, part), c);
      out.set(p.key, c);
    }
    return out;
  }

  /** Per-tile points for one part: one /api/points request per filter group, concatenated. */
  private async partPoints(tiles: Pending[], part: TilePart, z: number, maxCells: number): Promise<Map<string, PointsBatch>> {
    const out = new Map<string, PointsBatch>();
    const missing: Pending[] = [];
    for (const p of tiles) {
      const hit = this.pointCache.get(partKey(p.tile, maxCells, part));
      if (hit) out.set(p.key, hit);
      else missing.push(p);
    }
    if (!missing.length) return out;
    const rect = unionRect(missing.map((p) => tileToRect(p.tile)));
    const perGroup = await Promise.all(part.groups.map((filter) => this.fetchPoints(missing, z, rect, maxCells, filter)));
    for (const p of missing) {
      const batch = concatRows(perGroup.map((m) => m.get(p.key)!));
      this.pointCache.set(partKey(p.tile, maxCells, part), batch);
      out.set(p.key, batch);
    }
    return out;
  }

  private async fetchPoints(tiles: Pending[], z: number, rect: Rect, maxCells: number, filter: Filter): Promise<Map<string, PointsBatch>> {
    this.requests++;
    // Each tile holds ≤ POINTS_MAX_COUNT whole-cell points, so this limit is never hit.
    const limit = Math.min(200_000, tiles.length * POINTS_MAX_COUNT * 2);
    const res = await this.client.points({ rect, limit, max_cells: maxCells, ...filter });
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
    this.cellCache.clear();
    this.pointCache.clear();
  }
}

/** Concatenate batches (no copy for a single batch). */
export function concatRows(batches: PointsBatch[]): PointsBatch {
  if (batches.length === 1) return batches[0]!;
  const rows: [PointsBatch, number][] = [];
  for (const b of batches) for (let i = 0; i < b.length; i++) rows.push([b, i]);
  return copyRows(rows);
}

export function selectRows(b: PointsBatch, rows: number[]): PointsBatch {
  return copyRows(rows.map((r) => [b, r]));
}

function copyRows(rows: [PointsBatch, number][]): PointsBatch {
  const n = rows.length;
  const out: PointsBatch = {
    length: n,
    id: new Uint32Array(n),
    lng: new Float64Array(n),
    lat: new Float64Array(n),
    heading: new Float32Array(n),
    speed: new Float32Array(n),
    dataset: new Uint16Array(n),
    kind: new Array<string>(n),
    route: new Array<string>(n),
    updated_at: new Uint32Array(n),
    attr1: new Float32Array(n),
    attr2: new Float32Array(n),
  };
  for (let i = 0; i < n; i++) {
    const [b, r] = rows[i]!;
    out.id[i] = b.id[r]!;
    out.lng[i] = b.lng[r]!;
    out.lat[i] = b.lat[r]!;
    out.heading[i] = b.heading[r]!;
    out.speed[i] = b.speed[r]!;
    out.dataset[i] = b.dataset[r]!;
    out.kind[i] = b.kind[r]!;
    out.route[i] = b.route[r]!;
    out.updated_at[i] = b.updated_at[r]!;
    out.attr1[i] = b.attr1[r]!;
    out.attr2[i] = b.attr2[r]!;
  }
  return out;
}
