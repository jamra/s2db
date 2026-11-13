// Mock implementation of every CONTRACT.md endpoint, as a connect-style middleware.
import type { IncomingMessage, ServerResponse } from 'node:http';
import type { Info, Plan, Rect, Stats } from '../src/api/types.ts';
import { approxCellEdgeDeg, cellCenter, cellLevel, parentAtLevel, rangeMin, toToken } from '../src/s2/index.ts';
import { toArrowStream, type Column } from './arrow.ts';
import { cover, findRange, mergeRanges, type KeyRange } from './coverer.ts';
import { haversineM, inRect } from './geo.ts';
import type { World } from './world.ts';

const KEY_LEVEL = 16;
const COUNT_LEVELS: [number, number] = [2, 16];

export class BadRequest extends Error {}

type Reply =
  | { status: number; kind: 'json'; body: unknown; stats?: Stats; ms?: number }
  | { status: number; kind: 'arrow'; body: Uint8Array; stats: Stats; ms: number };

function num(v: unknown, name: string): number {
  if (typeof v !== 'number' || !Number.isFinite(v)) throw new BadRequest(`${name} must be a finite number`);
  return v;
}

function parseRect(v: unknown): Rect {
  if (typeof v !== 'object' || v === null) throw new BadRequest('rect is required');
  const o = v as Record<string, unknown>;
  const r = {
    west: num(o.west, 'rect.west'),
    south: Math.max(-90, num(o.south, 'rect.south')),
    east: num(o.east, 'rect.east'),
    north: Math.min(90, num(o.north, 'rect.north')),
  };
  if (!(r.south < r.north)) throw new BadRequest('rect.south must be < rect.north');
  return r;
}

function maxCells(body: Record<string, unknown>): number {
  if (body.max_cells === undefined) return 16;
  return Math.max(1, Math.min(256, Math.round(num(body.max_cells, 'max_cells'))));
}

/** Candidate rows: objects within the rect grown by `padDeg` (cheap prefilter). */
function candidates(world: World, r: Rect, padDeg = 0): number[] {
  const midLat = (r.south + r.north) / 2;
  const padLng = padDeg / Math.max(0.2, Math.cos((midLat * Math.PI) / 180));
  const grown: Rect = { west: r.west - padLng, east: r.east + padLng, south: r.south - padDeg, north: r.north + padDeg };
  const out: number[] = [];
  for (let i = 0; i < world.n; i++) if (inRect(world.lng[i]!, world.lat[i]!, grown)) out.push(i);
  return out;
}

type Execution = { ranges: KeyRange[]; scanned: number[]; returned: number[]; rows: number[]; stats: Stats };

/** Run the "engine" plan for a rect: covering → merged ranges → range scans → exact filter. */
function execute(world: World, rect: Rect, mc: number, limit = Infinity): Execution {
  const t0 = performance.now();
  const cells = cover(rect, mc, KEY_LEVEL);
  const ranges = mergeRanges(cells);
  const scanned = new Array<number>(ranges.length).fill(0);
  const returned = new Array<number>(ranges.length).fill(0);
  const pad = approxCellEdgeDeg(cellLevel(cells[0]!)) * 1.5;
  const rows: number[] = [];
  let truncated = false;
  for (const i of candidates(world, rect, pad)) {
    const k = findRange(ranges, world.leaf[i]!);
    if (k < 0) continue;
    scanned[k]!++;
    if (inRect(world.lng[i]!, world.lat[i]!, rect)) {
      if (rows.length >= limit) {
        truncated = true;
        continue;
      }
      returned[k]!++;
      rows.push(i);
    }
  }
  const stats: Stats = {
    covering_cells: cells.length,
    ranges: ranges.length,
    seeks: ranges.length,
    rows_scanned: scanned.reduce((a, b) => a + b, 0),
    rows_returned: rows.length,
    micros: Math.round((performance.now() - t0) * 1000),
    truncated,
  };
  return { ranges, scanned, returned, rows, stats };
}

export function handle(world: World, method: string, path: string, body: Record<string, unknown>): Reply {
  const t0 = performance.now();
  const elapsed = () => performance.now() - t0;
  switch (`${method} ${path}`) {
    case 'GET /api/health':
      return { status: 200, kind: 'json', body: { ok: true } };

    case 'GET /api/info': {
      const info: Info = {
        version: 'mock-0.1.0',
        key_level: KEY_LEVEL,
        count_levels: COUNT_LEVELS,
        points: world.n,
        zones: world.zones.length,
        bounds: world.bounds,
        sim: {
          running: world.running,
          objects: world.n,
          tick_ms: world.tickMs,
          updates_per_sec: world.running ? Math.round((world.n * 1000) / world.tickMs) : 0,
        },
      };
      return { status: 200, kind: 'json', body: info };
    }

    case 'GET /api/zones':
      return { status: 200, kind: 'json', body: world.zonesGeoJson };

    case 'POST /api/points': {
      const rect = parseRect(body.rect);
      const limit = body.limit === undefined ? 50_000 : Math.max(0, Math.min(200_000, Math.round(num(body.limit, 'limit'))));
      const ex = execute(world, rect, maxCells(body), limit);
      const rows = ex.rows;
      const cols: Column[] = [
        { name: 'id', type: 'UInt32', values: Uint32Array.from(rows) },
        { name: 'lng', type: 'Float64', values: Float64Array.from(rows, (i) => world.lng[i]!) },
        { name: 'lat', type: 'Float64', values: Float64Array.from(rows, (i) => world.lat[i]!) },
        { name: 'heading', type: 'Float32', values: Float32Array.from(rows, (i) => world.heading[i]!) },
        { name: 'speed', type: 'Float32', values: Float32Array.from(rows, (i) => world.speed[i]!) },
      ];
      return { status: 200, kind: 'arrow', body: toArrowStream(cols), stats: ex.stats, ms: elapsed() };
    }

    case 'POST /api/aggregate': {
      const rect = parseRect(body.rect);
      const level = Math.max(COUNT_LEVELS[0], Math.min(COUNT_LEVELS[1], Math.round(num(body.level, 'level'))));
      const mc = maxCells(body);
      const edge = approxCellEdgeDeg(level);
      // Whole-cell counts for every cell intersecting the rect: look a cell beyond the edge.
      const counts = new Map<bigint, number>();
      for (const i of candidates(world, rect, edge * 1.5)) {
        const c = parentAtLevel(world.leaf[i]!, level);
        counts.set(c, (counts.get(c) ?? 0) + 1);
      }
      const covering = cover(rect, mc, level);
      const ranges = mergeRanges(covering);
      const tokens: string[] = [];
      const values: number[] = [];
      const midLat = (rect.south + rect.north) / 2;
      const padLng = (edge * 0.75) / Math.max(0.2, Math.cos((midLat * Math.PI) / 180));
      const near: Rect = { west: rect.west - padLng, east: rect.east + padLng, south: rect.south - edge * 0.75, north: rect.north + edge * 0.75 };
      for (const [cell, count] of counts) {
        // Approximate "cell intersects rect" by its centre being within ~half a cell of it, and
        // keep only cells inside the coverer's ranges (the ones the engine would scan).
        const [clng, clat] = cellCenter(cell);
        if (!inRect(clng, clat, near)) continue;
        if (findRange(ranges, rangeMin(cell)) < 0) continue;
        tokens.push(toToken(cell));
        values.push(count);
      }
      const cols: Column[] = [
        { name: 'token', type: 'Utf8', values: tokens },
        { name: 'level', type: 'UInt8', values: new Uint8Array(tokens.length).fill(level) },
        { name: 'count', type: 'UInt32', values: Uint32Array.from(values) },
      ];
      const stats: Stats = {
        covering_cells: covering.length,
        ranges: ranges.length,
        seeks: ranges.length,
        rows_scanned: counts.size,
        rows_returned: tokens.length,
        micros: Math.round(elapsed() * 1000),
        truncated: false,
      };
      return { status: 200, kind: 'arrow', body: toArrowStream(cols), stats, ms: elapsed() };
    }

    case 'POST /api/plan': {
      const rect = parseRect(body.rect);
      const ex = execute(world, rect, maxCells(body));
      const plan: Plan = {
        cells: ex.ranges.flatMap((r, range) => r.cells.map((c) => ({ token: toToken(c), level: cellLevel(c), range }))),
        ranges: ex.ranges.map((r, k) => ({
          first_token: toToken(r.cells[0]!),
          last_token: toToken(r.cells[r.cells.length - 1]!),
          scanned: ex.scanned[k]!,
          returned: ex.returned[k]!,
        })),
        stats: ex.stats,
      };
      return { status: 200, kind: 'json', body: plan, stats: ex.stats, ms: elapsed() };
    }

    case 'POST /api/zone-counts': {
      const rect = body.rect === undefined ? null : parseRect(body.rect);
      const mc = maxCells(body);
      const zoneOf = world.zoneIndex();
      const counts = new Map<number, number>();
      let candidatesN = 0;
      let exact = 0;
      for (let i = 0; i < world.n; i++) {
        const lng = world.lng[i]!;
        const lat = world.lat[i]!;
        if (rect && !inRect(lng, lat, rect)) continue;
        const cands = world.candidates(lng, lat).length;
        candidatesN += cands;
        exact += Math.min(cands, 2);
        const z = zoneOf[i]!;
        if (z >= 0) counts.set(z, (counts.get(z) ?? 0) + 1);
      }
      const ids = [...counts.keys()].sort((a, b) => a - b);
      const cols: Column[] = [
        { name: 'zone_id', type: 'UInt32', values: Uint32Array.from(ids) },
        { name: 'count', type: 'UInt32', values: Uint32Array.from(ids, (z) => counts.get(z)!) },
      ];
      const covering = rect ? cover(rect, mc, KEY_LEVEL) : [];
      const stats: Stats = {
        covering_cells: covering.length,
        ranges: mergeRanges(covering).length,
        seeks: mergeRanges(covering).length,
        rows_scanned: candidatesN,
        rows_returned: ids.length,
        micros: Math.round(elapsed() * 1000),
        truncated: false,
        candidates: candidatesN,
        exact_tests: exact,
      };
      return { status: 200, kind: 'arrow', body: toArrowStream(cols), stats, ms: elapsed() };
    }

    case 'POST /api/knn': {
      const lng = num(body.lng, 'lng');
      const lat = num(body.lat, 'lat');
      const k = Math.round(num(body.k, 'k'));
      if (k < 1 || k > 1000) throw new BadRequest('k must be in 1..1000');
      const maxD = body.max_distance_m === undefined ? Infinity : num(body.max_distance_m, 'max_distance_m');
      const all: [number, number][] = [];
      for (let i = 0; i < world.n; i++) {
        const d = haversineM(lng, lat, world.lng[i]!, world.lat[i]!);
        if (d <= maxD) all.push([d, i]);
      }
      all.sort((a, b) => a[0] - b[0]);
      const top = all.slice(0, k);
      const cols: Column[] = [
        { name: 'id', type: 'UInt32', values: Uint32Array.from(top, ([, i]) => i) },
        { name: 'lng', type: 'Float64', values: Float64Array.from(top, ([, i]) => world.lng[i]!) },
        { name: 'lat', type: 'Float64', values: Float64Array.from(top, ([, i]) => world.lat[i]!) },
        { name: 'distance_m', type: 'Float64', values: Float64Array.from(top, ([d]) => d) },
      ];
      const stats: Stats = {
        covering_cells: 0,
        ranges: 0,
        seeks: 0,
        rows_scanned: world.n,
        rows_returned: top.length,
        micros: Math.round(elapsed() * 1000),
        truncated: false,
      };
      return { status: 200, kind: 'arrow', body: toArrowStream(cols), stats, ms: elapsed() };
    }

    default:
      return { status: 404, kind: 'json', body: { error: `no such endpoint: ${method} ${path}` } };
  }
}

function readBody(req: IncomingMessage): Promise<string> {
  return new Promise((resolve, reject) => {
    let data = '';
    req.setEncoding('utf8');
    req.on('data', (chunk: string) => (data += chunk));
    req.on('end', () => resolve(data));
    req.on('error', reject);
  });
}

/** connect/Vite-compatible middleware serving /api/* from the given world. */
export function createMockMiddleware(world: World) {
  return async (req: IncomingMessage, res: ServerResponse, next?: () => void): Promise<void> => {
    const path = (req.url ?? '').split('?')[0]!;
    if (!path.startsWith('/api/')) {
      if (next) next();
      else {
        res.statusCode = 404;
        res.end();
      }
      return;
    }
    const send = (status: number, type: string, payload: string | Uint8Array, stats?: Stats, ms?: number) => {
      res.statusCode = status;
      res.setHeader('Content-Type', type);
      if (stats) res.setHeader('X-Query-Stats', JSON.stringify(stats));
      if (ms !== undefined) res.setHeader('Server-Timing', `engine;dur=${ms.toFixed(2)}`);
      res.end(payload);
    };
    try {
      let body: Record<string, unknown> = {};
      if (req.method === 'POST') {
        const text = await readBody(req);
        try {
          body = text ? (JSON.parse(text) as Record<string, unknown>) : {};
        } catch {
          throw new BadRequest('request body is not valid JSON');
        }
      }
      const r = handle(world, req.method ?? 'GET', path, body);
      if (r.kind === 'arrow') send(r.status, 'application/vnd.apache.arrow.stream', r.body, r.stats, r.ms);
      else send(r.status, 'application/json', JSON.stringify(r.body), r.stats, r.ms);
    } catch (err) {
      const status = err instanceof BadRequest ? 400 : 500;
      send(status, 'application/json', JSON.stringify({ error: (err as Error).message }));
    }
  };
}
