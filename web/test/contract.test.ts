// Contract tests: the real API client against the mock backend over HTTP.
import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { tableFromIPC } from 'apache-arrow';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { AGGREGATE_SCHEMA, SchemaError, decodeArrow } from '../src/api/arrow';
import { ApiError, S2dbClient, parseServerTiming, parseStats } from '../src/api/client';
import type { Rect } from '../src/api/types';
import { pictureData } from '../src/layers/vehicles';
import { cellLevel, fromToken } from '../src/s2';
import { toArrowStream } from '../mock/arrow';
import { ZONES_PATH } from '../mock/plugin';
import { createMockMiddleware } from '../mock/server';
import { World } from '../mock/world';

let server: Server;
let base: string;
let client: S2dbClient;
let world: World;

const MIDTOWN: Rect = { west: -74.0, south: 40.74, east: -73.97, north: 40.77 };

beforeAll(async () => {
  world = new World({ zonesPath: ZONES_PATH, objects: 8000 });
  server = createServer(createMockMiddleware(world));
  await new Promise<void>((r) => server.listen(0, '127.0.0.1', r));
  base = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
  client = new S2dbClient({ baseUrl: base });
});

afterAll(() => new Promise<void>((r) => server.close(() => r())));

async function rawArrow(path: string, body: unknown) {
  const res = await fetch(base + path, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
  expect(res.headers.get('content-type')).toBe('application/vnd.apache.arrow.stream');
  expect(res.headers.get('server-timing')).toMatch(/^engine;dur=[\d.]+$/);
  const table = tableFromIPC(new Uint8Array(await res.arrayBuffer()));
  return table;
}

describe('contract: mock + client', () => {
  it('GET /api/health', async () => {
    expect(await client.health()).toEqual({ ok: true });
  });

  it('GET /api/info', async () => {
    const info = await client.info();
    expect(info.key_level).toBe(16);
    expect(info.count_levels).toEqual([2, 16]);
    expect(info.points).toBe(8000);
    expect(info.datasets).toBe(7);
    expect(info.zones).toBeGreaterThan(200);
    expect(info.bounds.west).toBeLessThan(-74);
    expect(info.bounds.north).toBeGreaterThan(40.9);
    expect(info.sim).toMatchObject({ running: false, objects: 0 });
  });

  it('GET /api/datasets lists every dataset, ordered by id', async () => {
    const list = await client.datasets();
    expect(list.map((d) => d.name)).toEqual(['citibike', 'mta_bus', 'ais', 'aircraft', 'nyc311', 'collisions', 'taxi']);
    expect(list.map((d) => d.id)).toEqual([...list.map((d) => d.id)].sort((a, b) => a - b));
    expect(list.reduce((a, d) => a + d.count, 0)).toBe(8000);
    const bike = list[0]!;
    expect(bike).toMatchObject({ live: true, attrs: ['bikes available', 'docks available'] });
    expect(bike.ttl_s).toBeGreaterThan(0);
    expect(bike.last_update).toBeGreaterThan(Date.now() / 1000 - 3600);
    const s311 = list.find((d) => d.name === 'nyc311')!;
    expect(s311).toMatchObject({ live: false, ttl_s: null });
    for (const d of list) expect(Object.keys(d).sort()).toEqual(['attrs', 'count', 'id', 'label', 'last_update', 'live', 'name', 'ttl_s']);
  });

  it('carries aircraft altitude from the API (attr1, metres) to the height they are drawn at', async () => {
    const datasets = await client.datasets();
    const air = datasets.find((d) => d.name === 'aircraft')!;
    expect(air.attrs[0]).toMatch(/^altitude/);
    const { data } = await client.points({ rect: { west: -74.3, south: 40.4, east: -73.6, north: 41 }, datasets: ['aircraft'] });
    const p = pictureData(data, new Map([[air.id, 'aircraft']]));
    expect(p.vehicles.rows.length).toBe(data.length);
    let flying = 0;
    let parked = 0;
    p.vehicles.rows.forEach((row, k) => {
      const z = p.vehicles.positions[3 * k + 2]!;
      if (data.attr2[row] === 1) {
        parked++;
        expect(z).toBe(0);
      } else {
        flying++;
        expect(z).toBe(Math.max(0, data.attr1[row]!));
      }
    });
    expect(flying).toBeGreaterThan(0);
    expect(parked).toBeGreaterThan(0);
    // Every airborne aircraft above the threshold gets a line down to the ground.
    expect(p.stems.top.length / 3).toBe(Array.from(p.vehicles.positions).filter((_, i) => i % 3 === 2 && _ >= 15).length);
  });

  it('filters points by dataset, kind and min_attr1, and returns the attribute columns', async () => {
    const ids = new Map((await client.datasets()).map((d) => [d.name, d.id]));
    const all = await client.points({ rect: MIDTOWN });
    expect(new Set(all.data.dataset).size).toBeGreaterThan(3);
    const bikes = await client.points({ rect: MIDTOWN, datasets: ['citibike'] });
    expect(bikes.data.length).toBeGreaterThan(0);
    expect(Array.from(new Set(bikes.data.dataset))).toEqual([ids.get('citibike')]);
    // CONTRACT.md's citibike kinds.
    const citibikeKinds = ['station_has_bikes', 'station_empty', 'station_full', 'station_offline', 'ebike'];
    expect(bikes.data.kind.every((k) => citibikeKinds.includes(k))).toBe(true);
    expect(bikes.data.updated_at).toBeInstanceOf(Uint32Array);
    expect(bikes.data.attr1).toBeInstanceOf(Float32Array);
    const withBikes = await client.points({ rect: MIDTOWN, datasets: ['citibike'], min_attr1: 1 });
    expect(withBikes.data.length).toBeLessThan(bikes.data.length);
    expect(Array.from(withBikes.data.attr1).every((a) => a >= 1)).toBe(true);
    const fatal = await client.points({ rect: { west: -74.3, south: 40.4, east: -73.6, north: 41 }, datasets: ['collisions'], kinds: ['fatal', 'injury'] });
    expect(fatal.data.kind.every((k) => k === 'fatal' || k === 'injury')).toBe(true);
    const none = await client.points({ rect: MIDTOWN, datasets: [] });
    expect(none.data.length).toBe(0);
    expect(none.stats!.rows_scanned).toBeGreaterThan(0); // filtered rows still count as scanned
  });

  it('filters aggregate by dataset and rejects attribute filters there', async () => {
    const total = async (datasets?: string[]) => Array.from((await client.aggregate({ rect: MIDTOWN, level: 12, datasets })).data.count).reduce((a, b) => a + b, 0);
    const all = await total();
    const bikes = await total(['citibike']);
    const s311 = await total(['nyc311']);
    expect(bikes).toBeGreaterThan(0);
    expect(bikes + s311).toBeLessThan(all);
    expect(await total([])).toBe(0);
    const err = (await client.aggregate({ rect: MIDTOWN, level: 12, kinds: ['x'] } as never).catch((e: unknown) => e)) as ApiError;
    expect(err.status).toBe(400);
  });

  it('filters zone counts and kNN', async () => {
    const sum = async (f: object) => Array.from((await client.zoneCounts(f)).data.count).reduce((a, b) => a + b, 0);
    expect(await sum({ datasets: ['taxi'] })).toBeLessThan(await sum({}));
    const near = await client.knn({ lng: -73.9855, lat: 40.758, k: 5, datasets: ['citibike'], min_attr1: 1 });
    expect(near.data.length).toBe(5);
    expect(near.data.route.every((r) => r.length > 0)).toBe(true);
    expect(Array.from(near.data.attr1).every((a) => a >= 1)).toBe(true);
  });

  it('POST /api/points returns rows inside the rect with stats', async () => {
    const { data, stats, serverMs } = await client.points({ rect: MIDTOWN, max_cells: 8 });
    expect(data.length).toBeGreaterThan(50);
    expect(data.id).toBeInstanceOf(Uint32Array);
    expect(data.lng).toBeInstanceOf(Float64Array);
    expect(data.heading).toBeInstanceOf(Float32Array);
    for (let i = 0; i < data.length; i++) {
      expect(data.lng[i]).toBeGreaterThanOrEqual(MIDTOWN.west);
      expect(data.lat[i]).toBeLessThanOrEqual(MIDTOWN.north);
    }
    expect(stats).not.toBeNull();
    expect(stats!.rows_returned).toBe(data.length);
    expect(stats!.covering_cells).toBeLessThanOrEqual(8);
    expect(stats!.rows_scanned).toBeGreaterThanOrEqual(data.length);
    expect(serverMs).toBeGreaterThanOrEqual(0);
  });

  it('POST /api/points honours limit and reports truncation', async () => {
    const { data, stats } = await client.points({ rect: MIDTOWN, limit: 10 });
    expect(data.length).toBe(10);
    expect(stats!.truncated).toBe(true);
  });

  it('streams are non-nullable and use the contract types', async () => {
    const t = await rawArrow('/api/points', { rect: MIDTOWN });
    expect(t.schema.fields.map((f) => [f.name, String(f.type), f.nullable])).toEqual([
      ['id', 'Uint32', false],
      ['lng', 'Float64', false],
      ['lat', 'Float64', false],
      ['heading', 'Float32', false],
      ['speed', 'Float32', false],
      ['dataset', 'Uint16', false],
      ['kind', 'Utf8', false],
      ['route', 'Utf8', false],
      ['updated_at', 'Uint32', false],
      ['attr1', 'Float32', false],
      ['attr2', 'Float32', false],
    ]);
    const k = await rawArrow('/api/knn', { lng: -73.98, lat: 40.75, k: 3 });
    expect(k.schema.fields.map((f) => f.name)).toEqual(['id', 'lng', 'lat', 'distance_m', 'dataset', 'kind', 'route', 'updated_at', 'attr1', 'attr2']);
    const z = await rawArrow('/api/aggregate', { rect: MIDTOWN, level: 12 });
    expect(z.schema.fields.map((f) => String(f.type))).toEqual(['Utf8', 'Uint8', 'Uint32']);
  });

  it('POST /api/aggregate returns valid tokens at the requested (clamped) level', async () => {
    const { data, stats } = await client.aggregate({ rect: MIDTOWN, level: 13 });
    expect(data.length).toBeGreaterThan(5);
    for (let i = 0; i < data.length; i++) {
      expect(data.token[i]).toMatch(/^89c2[0-9a-f]*$/);
      expect(cellLevel(fromToken(data.token[i]!))).toBe(13);
      expect(data.level[i]).toBe(13);
      expect(data.count[i]).toBeGreaterThan(0);
    }
    expect(stats).not.toBeNull();
    const clamped = await client.aggregate({ rect: MIDTOWN, level: 25 });
    expect(Array.from(new Set(clamped.data.level))).toEqual([16]);
  });

  it('POST /api/plan', async () => {
    const plan = await client.plan({ rect: MIDTOWN, max_cells: 12 });
    expect(plan.cells.length).toBeGreaterThan(0);
    expect(plan.cells.length).toBeLessThanOrEqual(12);
    expect(plan.ranges.length).toBe(plan.stats.ranges);
    for (const c of plan.cells) {
      expect(c.range).toBeLessThan(plan.ranges.length);
      expect(cellLevel(fromToken(c.token))).toBe(c.level);
    }
    const returned = plan.ranges.reduce((a, r) => a + r.returned, 0);
    expect(returned).toBe(plan.stats.rows_returned);
  });

  it('GET /api/zones', async () => {
    const zones = await client.zones();
    expect(zones.type).toBe('FeatureCollection');
    expect(zones.features[0]!.properties).toEqual({ zone_id: 0, name: 'Greenpoint', borough: 'Brooklyn' });
    expect(Object.keys(zones.features[5]!.properties).sort()).toEqual(['borough', 'name', 'zone_id']);
  });

  it('POST /api/zone-counts includes join stats', async () => {
    const all = await client.zoneCounts({});
    const total = Array.from(all.data.count).reduce((a, b) => a + b, 0);
    expect(total).toBeGreaterThan(7000); // everything but vessels and most aircraft is on land
    expect(all.stats!.candidates).toBeGreaterThan(0);
    expect(all.stats!.exact_tests).toBeGreaterThan(0);
    const some = await client.zoneCounts({ rect: MIDTOWN });
    expect(some.data.length).toBeLessThan(all.data.length);
    expect(Array.from(some.data.count).every((c) => c > 0)).toBe(true);
  });

  it('POST /api/knn is sorted by distance', async () => {
    const { data } = await client.knn({ lng: -73.9855, lat: 40.758, k: 25 });
    expect(data.length).toBe(25);
    for (let i = 1; i < data.length; i++) expect(data.distance_m[i]!).toBeGreaterThanOrEqual(data.distance_m[i - 1]!);
    const near = await client.knn({ lng: -73.9855, lat: 40.758, k: 1000, max_distance_m: 50 });
    expect(Array.from(near.data.distance_m).every((d) => d <= 50)).toBe(true);
  });

  it('surfaces 400 errors with the server message', async () => {
    const err = await client.knn({ lng: 0, lat: 0, k: 0 }).catch((e: unknown) => e);
    expect(err).toBeInstanceOf(ApiError);
    expect((err as ApiError).status).toBe(400);
    expect((err as ApiError).message).toMatch(/k must be in 1\.\.1000/);
    const bad = await client.points({ rect: { west: 0, east: 1, south: 2, north: 1 } }).catch((e: unknown) => e);
    expect((bad as ApiError).message).toMatch(/south must be < rect.north/);
  });

  it('reports an unreachable API distinctly', async () => {
    const dead = new S2dbClient({ baseUrl: 'http://127.0.0.1:1' });
    const err = (await dead.info().catch((e: unknown) => e)) as ApiError;
    expect(err).toBeInstanceOf(ApiError);
    expect(err.unreachable).toBe(true);
  });
});

describe('schema validation and header parsing', () => {
  it('names every mismatched column', () => {
    const bytes = toArrowStream([
      { name: 'token', type: 'Utf8', values: ['89c25'] },
      { name: 'level', type: 'UInt32', values: Uint32Array.of(9) },
    ]);
    expect(() => decodeArrow('/api/aggregate', bytes, AGGREGATE_SCHEMA)).toThrow(SchemaError);
    expect(() => decodeArrow('/api/aggregate', bytes, AGGREGATE_SCHEMA)).toThrow(
      '/api/aggregate: Arrow schema mismatch: column "level" is UInt32, expected UInt8; missing column "count" (UInt32)',
    );
  });

  it('decodes empty batches', () => {
    const bytes = toArrowStream([
      { name: 'token', type: 'Utf8', values: [] },
      { name: 'level', type: 'UInt8', values: new Uint8Array() },
      { name: 'count', type: 'UInt32', values: new Uint32Array() },
    ]);
    const d = decodeArrow('/api/aggregate', bytes, AGGREGATE_SCHEMA);
    expect(d.length).toBe(0);
    expect(d.token).toEqual([]);
    expect(d.count).toBeInstanceOf(Uint32Array);
  });

  it('rejects non-Arrow bodies clearly', () => {
    expect(() => decodeArrow('/api/points', new TextEncoder().encode('{"error":"x"}'), AGGREGATE_SCHEMA)).toThrow(/not a valid Arrow IPC stream/);
  });

  it('parses X-Query-Stats and Server-Timing', () => {
    expect(parseStats(null)).toBeNull();
    const s = parseStats('{"covering_cells":3,"ranges":2,"seeks":2,"rows_scanned":10,"rows_returned":4,"micros":55,"truncated":false,"candidates":7}');
    expect(s).toEqual({ covering_cells: 3, ranges: 2, seeks: 2, rows_scanned: 10, rows_returned: 4, micros: 55, truncated: false, candidates: 7 });
    expect(() => parseStats('{"ranges":2}')).toThrow(/covering_cells/);
    expect(() => parseStats('nope')).toThrow(/not valid JSON/);
    expect(parseServerTiming('engine;dur=1.25')).toBe(1.25);
    expect(parseServerTiming(null)).toBeNull();
  });
});

describe('unreachable detection', () => {
  const stub = (status: number, body: string, type = 'text/plain') =>
    new S2dbClient({ fetch: async () => new Response(body, { status, headers: { 'Content-Type': type } }) });

  it('treats a bare 5xx (dev proxy, backend down) as unreachable', async () => {
    const err = (await stub(500, '').info().catch((e: unknown) => e)) as ApiError;
    expect(err.unreachable).toBe(true);
    expect(((await stub(502, 'Bad Gateway').info().catch((e: unknown) => e)) as ApiError).unreachable).toBe(true);
  });

  it('treats a contract 500 {"error"} as a server error, not unreachable', async () => {
    const err = (await stub(500, '{"error":"rocksdb exploded"}', 'application/json').info().catch((e: unknown) => e)) as ApiError;
    expect(err.unreachable).toBe(false);
    expect(err.message).toMatch(/rocksdb exploded/);
  });
});
