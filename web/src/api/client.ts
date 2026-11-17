import { AGGREGATE_SCHEMA, KNN_SCHEMA, POINTS_SCHEMA, ZONE_COUNTS_SCHEMA, decodeArrow, type Schema, type Decoded } from './arrow';
import type {
  AggregateBatch,
  DatasetInfo,
  Filter,
  Info,
  KnnBatch,
  Plan,
  Planner,
  PointsBatch,
  Rect,
  Stats,
  WithStats,
  ZoneCountsBatch,
  ZonesCollection,
} from './types';

export const ARROW_MIME = 'application/vnd.apache.arrow.stream';

/** Raised for HTTP errors (with the server's {"error"} message) and for network failures. */
export class ApiError extends Error {
  constructor(
    message: string,
    readonly status: number | null,
    readonly endpoint: string,
    /**
     * True when the s2db server could not be reached: a network failure, a gateway error,
     * or a 5xx without the contract's {"error"} body (what the Vite dev proxy sends when
     * nothing listens on :8080).
     */
    readonly unreachable = false,
  ) {
    super(message);
    this.name = 'ApiError';
  }
}

export function parseStats(header: string | null): Stats | null {
  if (!header) return null;
  let raw: unknown;
  try {
    raw = JSON.parse(header);
  } catch {
    throw new Error(`X-Query-Stats is not valid JSON: ${header.slice(0, 120)}`);
  }
  if (typeof raw !== 'object' || raw === null) throw new Error('X-Query-Stats is not an object');
  const o = raw as Record<string, unknown>;
  const num = (k: string): number => {
    const v = o[k];
    if (typeof v !== 'number') throw new Error(`X-Query-Stats.${k} missing or not a number`);
    return v;
  };
  const stats: Stats = {
    covering_cells: num('covering_cells'),
    ranges: num('ranges'),
    seeks: num('seeks'),
    rows_scanned: num('rows_scanned'),
    rows_returned: num('rows_returned'),
    micros: num('micros'),
    truncated: o.truncated === true,
  };
  if (typeof o.candidates === 'number') stats.candidates = o.candidates;
  if (typeof o.exact_tests === 'number') stats.exact_tests = o.exact_tests;
  return stats;
}

export function parseServerTiming(header: string | null): number | null {
  const m = header?.match(/engine;dur=([\d.]+)/);
  return m ? Number(m[1]) : null;
}

export type ClientOptions = { baseUrl?: string; fetch?: typeof fetch };

export class S2dbClient {
  private readonly base: string;
  private readonly doFetch: typeof fetch;

  constructor(opts: ClientOptions = {}) {
    this.base = (opts.baseUrl ?? '').replace(/\/$/, '');
    this.doFetch = opts.fetch ?? ((...args) => fetch(...args));
  }

  private async request(method: 'GET' | 'POST', path: string, body?: unknown, signal?: AbortSignal): Promise<Response> {
    let res: Response;
    try {
      res = await this.doFetch(this.base + path, {
        method,
        headers: body === undefined ? undefined : { 'Content-Type': 'application/json' },
        body: body === undefined ? undefined : JSON.stringify(body),
        signal,
      });
    } catch (err) {
      if ((err as Error).name === 'AbortError') throw err;
      throw new ApiError(`${path}: API unreachable (${(err as Error).message})`, null, path, true);
    }
    if (!res.ok) {
      let msg: string | null = null;
      try {
        const j = (await res.json()) as { error?: unknown };
        if (typeof j.error === 'string') msg = j.error;
      } catch {
        /* non-JSON error body */
      }
      const down = [502, 503, 504].includes(res.status) || (res.status >= 500 && msg === null);
      throw new ApiError(`${path}: HTTP ${res.status} ${msg ?? res.statusText}`, res.status, path, down);
    }
    return res;
  }

  private async json<T>(method: 'GET' | 'POST', path: string, body?: unknown, signal?: AbortSignal): Promise<T> {
    const res = await this.request(method, path, body, signal);
    return (await res.json()) as T;
  }

  private async arrow<S extends Schema>(path: string, body: unknown, schema: S, signal?: AbortSignal): Promise<WithStats<Decoded<S>>> {
    const res = await this.request('POST', path, body, signal);
    const type = res.headers.get('content-type') ?? '';
    if (!type.startsWith(ARROW_MIME)) throw new ApiError(`${path}: expected ${ARROW_MIME}, got "${type}"`, res.status, path);
    const bytes = new Uint8Array(await res.arrayBuffer());
    return {
      data: decodeArrow(path, bytes, schema),
      stats: parseStats(res.headers.get('x-query-stats')),
      serverMs: parseServerTiming(res.headers.get('server-timing')),
    };
  }

  health(signal?: AbortSignal): Promise<{ ok: boolean }> {
    return this.json('GET', '/api/health', undefined, signal);
  }

  info(signal?: AbortSignal): Promise<Info> {
    return this.json('GET', '/api/info', undefined, signal);
  }

  datasets(signal?: AbortSignal): Promise<DatasetInfo[]> {
    return this.json<{ datasets: DatasetInfo[] }>('GET', '/api/datasets', undefined, signal).then((r) => r.datasets);
  }

  points(req: { rect: Rect; limit?: number } & Planner & Filter, signal?: AbortSignal): Promise<WithStats<PointsBatch>> {
    return this.arrow('/api/points', req, POINTS_SCHEMA, signal);
  }

  /** Counts are kept per dataset, so only the `datasets` filter applies here. */
  aggregate(req: { rect: Rect; level: number; datasets?: string[] } & Planner, signal?: AbortSignal): Promise<WithStats<AggregateBatch>> {
    return this.arrow('/api/aggregate', req, AGGREGATE_SCHEMA, signal);
  }

  plan(req: { rect: Rect } & Planner & Filter, signal?: AbortSignal): Promise<Plan> {
    return this.json('POST', '/api/plan', req, signal);
  }

  zones(signal?: AbortSignal): Promise<ZonesCollection> {
    return this.json('GET', '/api/zones', undefined, signal);
  }

  zoneCounts(req: { rect?: Rect } & Planner & Filter, signal?: AbortSignal): Promise<WithStats<ZoneCountsBatch>> {
    return this.arrow('/api/zone-counts', req, ZONE_COUNTS_SCHEMA, signal);
  }

  knn(req: { lng: number; lat: number; k: number; max_distance_m?: number } & Filter, signal?: AbortSignal): Promise<WithStats<KnnBatch>> {
    return this.arrow('/api/knn', req, KNN_SCHEMA, signal);
  }
}
