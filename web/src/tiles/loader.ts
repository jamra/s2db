import type { S2dbClient } from '../api/client';
import type { Filter, PointsBatch, Rect, Stats } from '../api/types';
import { cellBounds, fromToken, tokenCenter } from '../s2';
import { lngLatToTile, tileCenterLat, tileToRect, unionRect, zoomToLevel, type TileIndex } from './geometry';
import { LruCache } from './lru';

/**
 * Max count of one dataset in a tile for that dataset to be drawn as points there. Decided
 * per dataset, so a heavy static dataset drawn as density never hides sparse live ones.
 */
export const POINTS_MAX_COUNT = 4000;
/** Minimum tile zoom at which raw points may be shown. */
export const POINTS_MIN_ZOOM = 12;

/**
 * Cell counts of a tile. `clipped`: past the last count level a tile holds every cell
 * overlapping it, so neighbouring tiles share cells and each draws them clipped to itself;
 * otherwise each cell belongs to the one tile holding its centre and is drawn whole.
 */
export type DensityCells = { total: number; tokens: string[]; counts: Uint32Array; clipped: boolean };

/**
 * One tile: S2 cell counts of the datasets too dense to draw as points here (drawn under the
 * points), and the objects of every other shown dataset. Either may be null.
 */
export type TileData = {
  tile: TileIndex;
  level: number;
  /** Objects in the tile: cell counts of the density datasets plus the points. */
  total: number;
  density: DensityCells | null;
  points: PointsBatch | null;
};

/** Pure decision for one dataset (or a set of datasets): points when zoomed in enough and sparse enough. */
export function shouldFetchPoints(z: number, count: number): boolean {
  return z >= POINTS_MIN_ZOOM && count <= POINTS_MAX_COUNT;
}

/** Per-dataset decision for one tile, from each dataset's own count (in the given order). */
export function splitDatasets(z: number, counts: ReadonlyMap<string, number>): { points: string[]; density: string[] } {
  const points: string[] = [];
  const density: string[] = [];
  for (const [name, n] of counts) (shouldFetchPoints(z, n) ? points : density).push(name);
  return { points, density };
}

/**
 * Objects expected inside `rect` from whole-cell counts of cells at least as large as the
 * rect (tiles past the last count level): each cell contributes in proportion to the share
 * of its bounding box that overlaps the rect.
 */
export function overlapEstimate(rect: Rect, cells: readonly { bounds: Rect; count: number }[]): number {
  let n = 0;
  for (const { bounds: b, count } of cells) {
    const w = Math.min(rect.east, b.east) - Math.max(rect.west, b.west);
    const h = Math.min(rect.north, b.north) - Math.max(rect.south, b.south);
    if (w <= 0 || h <= 0) continue;
    n += (count * w * h) / ((b.east - b.west) * (b.north - b.south));
  }
  return n;
}

/**
 * One independently cached slice of a tile query (see `QueryPart`): `key` identifies its
 * filters and data version, so live parts get a new key every refresh while static parts
 * keep theirs and are served from cache.
 */
export type TilePart = { key: string; live?: boolean; datasets?: string[]; groups: Filter[] };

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
  /** Batches never span more than blockSize × blockSize tiles (aligned blocks); default `blockSizeFor(z)`. */
  blockSize?: number;
  cacheSize?: number;
  onStats?: (endpoint: 'aggregate' | 'points', stats: Stats) => void;
};

type Client = Pick<S2dbClient, 'aggregate' | 'points'>;

/** Cells owned by a tile (by centre) and the tile's object count used for the points decision. */
type CellCounts = { tokens: string[]; counts: number[]; total: number };

/** One part's share of a tile: density cells and/or points. */
type PartTile = { cells: CellCounts | null; points: PointsBatch | null };

function sumCells(list: CellCounts[]): CellCounts {
  if (list.length === 1) return list[0]!;
  const m = new Map<string, number>();
  for (const c of list) c.tokens.forEach((t, i) => m.set(t, (m.get(t) ?? 0) + c.counts[i]!));
  return { tokens: [...m.keys()], counts: [...m.values()], total: list.reduce((a, c) => a + c.total, 0) };
}

/** `all` minus `others`, cell by cell (the counts of the one dataset not fetched on its own). */
function subtractCells(all: CellCounts, others: CellCounts[]): CellCounts {
  const m = new Map<string, number>();
  all.tokens.forEach((t, i) => m.set(t, all.counts[i]!));
  for (const c of others) c.tokens.forEach((t, i) => m.set(t, (m.get(t) ?? 0) - c.counts[i]!));
  const tokens: string[] = [];
  const counts: number[] = [];
  for (const [t, n] of m)
    if (n > 0) {
      tokens.push(t);
      counts.push(n);
    }
  return { tokens, counts, total: Math.max(0, all.total - others.reduce((a, c) => a + c.total, 0)) };
}

/** A row filter restricted to some datasets, or null when it keeps none of them. */
function restrictFilter(f: Filter, datasets: readonly string[] | undefined): Filter | null {
  if (!datasets) return f;
  if (!f.datasets) return { ...f, datasets: [...datasets] };
  const ds = f.datasets.filter((d) => datasets.includes(d));
  return ds.length ? { ...f, datasets: ds } : null;
}

/**
 * Batch block size (tiles per side) at tile zoom z: 4 up to z14, then doubling per zoom up to
 * 32, so a block keeps covering ≈ 10 km (a whole street-level viewport is one batch, i.e. one
 * aggregate and one points request per part) without union rects growing at low zoom.
 */
export function blockSizeFor(z: number): number {
  return z <= 14 ? 4 : 4 << Math.min(3, z - 14);
}

function abortError(): Error {
  return new DOMException('Tile request aborted', 'AbortError');
}

/**
 * Loads tiles of density cells and/or points. Requests issued close together (as TileLayer
 * does for a viewport) are grouped by aligned tile blocks into one /api/aggregate (and, where
 * needed, /api/points) call per part over the union rect, then split back per tile: S2 cells
 * by their centre (so a cell straddling two tiles is drawn exactly once), points by position.
 *
 * A query has one or more parts (live and static datasets). Each part's per-tile cells and
 * points are cached under the part's key, so refreshing the live part leaves static data
 * cached; the parts are merged into one tile.
 *
 * Points vs density is decided per dataset: a tile where the part's summed count is small
 * shows all its datasets as points (one aggregate, one points request per filter group).
 * Only where the sum is too large does the part get one aggregate per dataset (minus one,
 * derived by subtraction), so each dataset is drawn as points or density on its own count.
 */
export class TileLoader {
  private readonly cache: LruCache<string, TileData>;
  private readonly cellCache: LruCache<string, CellCounts>;
  private readonly pointCache: LruCache<string, PointsBatch>;
  private readonly inflight = new Map<string, Promise<TileData>>();
  private queue: Pending[] = [];
  private timer: ReturnType<typeof setTimeout> | null = null;
  private readonly windowMs: number;
  private readonly blockSize: number | undefined;
  /** Number of HTTP requests issued, for tests and diagnostics. */
  requests = 0;

  constructor(
    private readonly client: Client,
    private readonly opts: LoaderOptions,
  ) {
    const size = opts.cacheSize ?? 512;
    this.cache = new LruCache(size);
    this.cellCache = new LruCache(size * 4);
    this.pointCache = new LruCache(size * 2);
    this.windowMs = opts.batchWindowMs ?? 8;
    this.blockSize = opts.blockSize;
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
      const b = this.blockSize ?? blockSizeFor(p.tile.z);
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

    const fetched = await Promise.all(parts.map((part) => this.partTiles(group, part, z, level, maxCells)));
    // Static rows first: pictures are drawn in row order, so live vehicles end up on top.
    const byPart = parts.map((part, k) => ({ live: !!part.live, m: fetched[k]! })).sort((a, b) => Number(a.live) - Number(b.live));
    const out = new Map<string, TileData>();
    for (const p of group) {
      const cells: CellCounts[] = [];
      const batches: PointsBatch[] = [];
      for (const { m } of byPart) {
        const t = m.get(p.key)!;
        if (t.cells) cells.push(t.cells);
        if (t.points) batches.push(t.points);
      }
      let density: DensityCells | null = null;
      if (cells.length) {
        const merged = new Map<string, number>();
        for (const c of cells) c.tokens.forEach((t, i) => merged.set(t, (merged.get(t) ?? 0) + c.counts[i]!));
        const total = Math.round(cells.reduce((a, c) => a + c.total, 0));
        density = { total, tokens: [...merged.keys()], counts: Uint32Array.from(merged.values()), clipped: level < z };
      }
      const points = batches.length ? concatRows(batches) : null;
      out.set(p.key, { tile: p.tile, level, total: (density?.total ?? 0) + (points?.length ?? 0), density, points });
    }
    return out;
  }

  /** One part's density cells and points for every tile of a batch, keyed by the tile's full key. */
  private async partTiles(group: Pending[], part: TilePart, z: number, level: number, maxCells: number): Promise<Map<string, PartTile>> {
    const all = await this.partCells(group, part, z, level, maxCells);
    const names = part.datasets;
    const out = new Map<string, PartTile>();
    // Tiles wanting points, by the set of datasets to fetch (batched per set).
    const wantPoints = new Map<string, { datasets: string[] | undefined; tiles: Pending[] }>();
    const addPoints = (p: Pending, datasets: string[] | undefined) => {
      const sig = datasets ? datasets.join(',') : '*';
      const w = wantPoints.get(sig);
      if (w) w.tiles.push(p);
      else wantPoints.set(sig, { datasets, tiles: [p] });
    };
    const split: Pending[] = [];
    for (const p of group) {
      const c = all.get(p.key)!;
      out.set(p.key, { cells: null, points: null });
      if (shouldFetchPoints(z, c.total)) addPoints(p, names);
      else if (z >= POINTS_MIN_ZOOM && names && names.length > 1) split.push(p);
      else out.set(p.key, { cells: c, points: null });
    }

    if (split.length && names) {
      // Counts per dataset; the last one is what is left of the part's sum.
      const fetched = names.slice(0, -1);
      const per = await Promise.all(fetched.map((n) => this.partCells(split, part, z, level, maxCells, n)));
      for (const p of split) {
        const counts = new Map<string, CellCounts>(fetched.map((n, k) => [n, per[k]!.get(p.key)!]));
        counts.set(names.at(-1)!, subtractCells(all.get(p.key)!, [...counts.values()]));
        const ordered = new Map(names.map((n) => [n, counts.get(n)!.total]));
        const { points, density } = splitDatasets(z, ordered);
        if (density.length) out.get(p.key)!.cells = sumCells(density.map((n) => counts.get(n)!));
        if (points.length) addPoints(p, points);
      }
    }

    await Promise.all(
      [...wantPoints.values()].map(async ({ datasets, tiles }) => {
        const m = await this.partPoints(tiles, part, z, maxCells, datasets);
        for (const p of tiles) out.get(p.key)!.points = m.get(p.key)!;
      }),
    );
    return out;
  }

  /**
   * Per-tile S2 cell counts for one part (or one of its datasets), keyed by the tile's full
   * key: the cells whose centre lies in the tile, or past the last count level (cells as
   * large as tiles) every cell overlapping it.
   */
  private async partCells(
    group: Pending[],
    part: TilePart,
    z: number,
    level: number,
    maxCells: number,
    dataset?: string,
  ): Promise<Map<string, CellCounts>> {
    const suffix = dataset === undefined ? '' : `#${dataset}`;
    const out = new Map<string, CellCounts>();
    const missing: Pending[] = [];
    for (const p of group) {
      const hit = this.cellCache.get(partKey(p.tile, maxCells, part) + suffix);
      if (hit) out.set(p.key, hit);
      else missing.push(p);
    }
    if (!missing.length) return out;

    const byXY = new Map<string, Pending>();
    for (const p of missing) byXY.set(`${p.tile.x}/${p.tile.y}`, p);
    const fresh = new Map<string, CellCounts>();
    for (const p of missing) fresh.set(p.key, { tokens: [], counts: [], total: 0 });

    const rect = unionRect(missing.map((p) => tileToRect(p.tile)));
    const datasets = dataset === undefined ? part.datasets : [dataset];
    this.requests++;
    const agg = await this.client.aggregate({ rect, level, max_cells: maxCells, ...(datasets && { datasets }) });
    if (agg.stats) this.opts.onStats?.('aggregate', agg.stats);
    const { token, count } = agg.data;
    if (level < z) {
      // Past z16 the level-16 cells (≈140 m) are as large as tiles (≈230 m at z17 in NYC):
      // a tile gets every cell overlapping it (drawn clipped to the tile, see `clipped`) and
      // its count is the overlapping share of those cells.
      const cells = Array.from({ length: agg.data.length }, (_, i) => ({ token: token[i]!, bounds: cellBounds(fromToken(token[i]!)), count: count[i]! }));
      for (const p of missing) {
        const r = tileToRect(p.tile);
        const acc = fresh.get(p.key)!;
        const near = cells.filter(({ bounds: b }) => b.west < r.east && b.east > r.west && b.south < r.north && b.north > r.south);
        for (const c of near) {
          acc.tokens.push(c.token);
          acc.counts.push(c.count);
        }
        acc.total = overlapEstimate(r, near);
      }
    } else {
      for (let i = 0; i < agg.data.length; i++) {
        const [lng, lat] = tokenCenter(token[i]!);
        const t = lngLatToTile(lng, lat, z);
        const owner = byXY.get(`${t.x}/${t.y}`);
        if (!owner) continue; // centre lies in a tile outside this batch; that tile draws it
        const acc = fresh.get(owner.key)!;
        acc.tokens.push(token[i]!);
        acc.counts.push(count[i]!);
        acc.total += count[i]!;
      }
    }
    for (const p of missing) {
      const c = fresh.get(p.key)!;
      this.cellCache.set(partKey(p.tile, maxCells, part) + suffix, c);
      out.set(p.key, c);
    }
    return out;
  }

  /**
   * Per-tile points of some of a part's datasets (all when `datasets` is undefined): one
   * /api/points request per filter group that keeps any of them, concatenated.
   */
  private async partPoints(
    tiles: Pending[],
    part: TilePart,
    z: number,
    maxCells: number,
    datasets: string[] | undefined,
  ): Promise<Map<string, PointsBatch>> {
    const suffix = datasets ? `@${datasets.join(',')}` : '';
    const out = new Map<string, PointsBatch>();
    const missing: Pending[] = [];
    for (const p of tiles) {
      const hit = this.pointCache.get(partKey(p.tile, maxCells, part) + suffix);
      if (hit) out.set(p.key, hit);
      else missing.push(p);
    }
    if (!missing.length) return out;
    const rect = unionRect(missing.map((p) => tileToRect(p.tile)));
    const filters = part.groups.map((g) => restrictFilter(g, datasets)).filter((f): f is Filter => f !== null);
    const perGroup = await Promise.all(filters.map((filter) => this.fetchPoints(missing, z, rect, maxCells, filter)));
    for (const p of missing) {
      const batch = concatRows(perGroup.map((m) => m.get(p.key)!));
      this.pointCache.set(partKey(p.tile, maxCells, part) + suffix, batch);
      out.set(p.key, batch);
    }
    return out;
  }

  private async fetchPoints(tiles: Pending[], z: number, rect: Rect, maxCells: number, filter: Filter): Promise<Map<string, PointsBatch>> {
    this.requests++;
    // Each tile holds ≤ POINTS_MAX_COUNT points per dataset (whole cells; estimated past the
    // last count level), so this limit is not hit in practice.
    const limit = Math.min(200_000, tiles.length * (filter.datasets?.length ?? 1) * POINTS_MAX_COUNT * 2);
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

export type LiveSplit = { still: PointsBatch | null; live: PointsBatch | null };

const liveSplits = new WeakMap<PointsBatch, { liveIds: ReadonlySet<number>; split: LiveSplit }>();

/**
 * A tile's points split into static and live datasets, so the live ones can be drawn over
 * every tile's static rows. A side with every row is the batch itself (no copy); results are
 * cached per batch and live-id set.
 */
export function splitLive(b: PointsBatch, liveIds: ReadonlySet<number>): LiveSplit {
  const hit = liveSplits.get(b);
  if (hit && hit.liveIds === liveIds) return hit.split;
  const still: number[] = [];
  const live: number[] = [];
  for (let i = 0; i < b.length; i++) (liveIds.has(b.dataset[i]!) ? live : still).push(i);
  const side = (rows: number[]) => (rows.length === 0 ? null : rows.length === b.length ? b : selectRows(b, rows));
  const split = { still: side(still), live: side(live) };
  liveSplits.set(b, { liveIds, split });
  return split;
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
