// Synthetic NYC world for the mock backend: real NTA zones, N vehicles seeded inside them
// (half around a few hotspots, half uniform), moving every tick like the real simulation.
import { readFileSync } from 'node:fs';
import type { Rect, ZonesCollection } from '../src/api/types.ts';
import { leafCellId } from '../src/s2/index.ts';
import { bboxOf, inPolygons, type BBox, type PolygonCoords } from './geo.ts';

type RawFeature = {
  properties: Record<string, unknown>;
  geometry: { type: 'Polygon'; coordinates: PolygonCoords } | { type: 'MultiPolygon'; coordinates: PolygonCoords[] };
};

export type Zone = { id: number; name: string; borough: string; polys: PolygonCoords[]; bbox: BBox };

const GRID = 0.01; // degrees, zone lookup buckets
const FINE = 0.0015; // degrees (~150 m), cached approximate zone lookup for movement

const HOTSPOTS: [number, number, number][] = [
  // lng, lat, sigma (deg)
  [-73.985, 40.758, 0.012], // Midtown
  [-74.008, 40.709, 0.008], // Financial District
  [-73.988, 40.693, 0.01], // Downtown Brooklyn
  [-73.957, 40.718, 0.01], // Williamsburg
  [-73.78, 40.645, 0.012], // JFK
  [-73.874, 40.776, 0.006], // LaGuardia
  [-73.92, 40.745, 0.015], // Long Island City / Astoria
];

export class World {
  readonly zones: Zone[];
  readonly zonesGeoJson: ZonesCollection;
  readonly bounds: Rect;
  readonly n: number;
  readonly lng: Float64Array;
  readonly lat: Float64Array;
  readonly heading: Float32Array;
  readonly speed: Float32Array;
  readonly leaf: BigUint64Array;
  readonly tickMs: number;
  tick = 0;
  private zoneOf: Int32Array;
  private grid = new Map<number, number[]>();
  private fine = new Map<number, number>();
  private rand: () => number;
  private timer: ReturnType<typeof setInterval> | null = null;

  constructor(opts: { zonesPath: string; objects: number; tickMs?: number; seed?: number }) {
    let s = (opts.seed ?? 12345) >>> 0;
    this.rand = () => {
      s = (s + 0x6d2b79f5) >>> 0;
      let t = s;
      t = Math.imul(t ^ (t >>> 15), t | 1);
      t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
      return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
    };
    const raw = JSON.parse(readFileSync(opts.zonesPath, 'utf8')) as { features: RawFeature[] };
    this.zones = raw.features.map((f, id) => {
      const polys = f.geometry.type === 'Polygon' ? [f.geometry.coordinates] : f.geometry.coordinates;
      return {
        id,
        name: String(f.properties.ntaname ?? f.properties.name ?? `zone ${id}`),
        borough: String(f.properties.boroname ?? f.properties.borough ?? ''),
        polys,
        bbox: bboxOf(polys),
      };
    });
    this.zonesGeoJson = {
      type: 'FeatureCollection',
      features: raw.features.map((f, i) => ({
        type: 'Feature',
        properties: { zone_id: i, name: this.zones[i]!.name, borough: this.zones[i]!.borough },
        geometry: f.geometry,
      })),
    };
    const bb = this.zones.reduce<BBox>(
      (a, z) => [Math.min(a[0], z.bbox[0]), Math.min(a[1], z.bbox[1]), Math.max(a[2], z.bbox[2]), Math.max(a[3], z.bbox[3])],
      [Infinity, Infinity, -Infinity, -Infinity],
    );
    this.bounds = { west: bb[0], south: bb[1], east: bb[2], north: bb[3] };
    for (const z of this.zones) {
      for (let gx = Math.floor(z.bbox[0] / GRID); gx <= Math.floor(z.bbox[2] / GRID); gx++)
        for (let gy = Math.floor(z.bbox[1] / GRID); gy <= Math.floor(z.bbox[3] / GRID); gy++) {
          const k = gx * 100000 + gy;
          const list = this.grid.get(k);
          if (list) list.push(z.id);
          else this.grid.set(k, [z.id]);
        }
    }

    this.n = opts.objects;
    this.tickMs = opts.tickMs ?? 1000;
    this.lng = new Float64Array(this.n);
    this.lat = new Float64Array(this.n);
    this.heading = new Float32Array(this.n);
    this.speed = new Float32Array(this.n);
    this.leaf = new BigUint64Array(this.n);
    this.zoneOf = new Int32Array(this.n);
    for (let i = 0; i < this.n; i++) {
      const [lng, lat] = this.spawn(i % 2 === 0);
      this.lng[i] = lng;
      this.lat[i] = lat;
      this.heading[i] = this.rand() * 360;
      this.speed[i] = this.rand() * 20;
      this.leaf[i] = leafCellId(lat, lng);
      this.zoneOf[i] = this.zoneAt(lng, lat);
    }
  }

  private gaussian(): number {
    return Math.sqrt(-2 * Math.log(this.rand() || 1e-12)) * Math.cos(2 * Math.PI * this.rand());
  }

  private spawn(hotspot: boolean): [number, number] {
    const b = this.bounds;
    for (;;) {
      let lng: number, lat: number;
      if (hotspot) {
        const [hx, hy, sg] = HOTSPOTS[Math.floor(this.rand() * HOTSPOTS.length)]!;
        lng = hx + this.gaussian() * sg * 1.3;
        lat = hy + this.gaussian() * sg;
      } else {
        lng = b.west + this.rand() * (b.east - b.west);
        lat = b.south + this.rand() * (b.north - b.south);
      }
      if (this.zoneAt(lng, lat) >= 0) return [lng, lat];
    }
  }

  /** Zone candidates whose bbox bucket contains the point. */
  candidates(lng: number, lat: number): number[] {
    return this.grid.get(Math.floor(lng / GRID) * 100000 + Math.floor(lat / GRID)) ?? [];
  }

  zoneAt(lng: number, lat: number): number {
    for (const id of this.candidates(lng, lat)) {
      const z = this.zones[id]!;
      if (lng < z.bbox[0] || lng > z.bbox[2] || lat < z.bbox[1] || lat > z.bbox[3]) continue;
      if (inPolygons(lng, lat, z.polys)) return id;
    }
    return -1;
  }

  /**
   * Zone at the centre of the ~150 m grid cell containing the point, cached. Approximate at
   * zone edges, which is fine for moving synthetic traffic (exact tests cost ~20 µs each).
   */
  zoneAtApprox(lng: number, lat: number): number {
    const gx = Math.floor(lng / FINE);
    const gy = Math.floor(lat / FINE);
    const k = gx * 1_000_000 + gy;
    let z = this.fine.get(k);
    if (z === undefined) {
      z = this.zoneAt((gx + 0.5) * FINE, (gy + 0.5) * FINE);
      this.fine.set(k, z);
    }
    return z;
  }

  /** Zone of every object (kept up to date by `step`). */
  zoneIndex(): Int32Array {
    return this.zoneOf;
  }

  /**
   * Move every object by speed·dt along its heading (heading random-walks). Like the real
   * simulation it bounces off the data bounds; the mock additionally turns objects around
   * when a move would leave every zone, so traffic stays on land.
   */
  step(dtS: number): void {
    const b = this.bounds;
    const mPerDegLat = 111_320;
    for (let i = 0; i < this.n; i++) {
      let h = this.heading[i]! + (this.rand() - 0.5) * 30;
      const d = this.speed[i]! * dtS;
      const rad = (h * Math.PI) / 180;
      let lat = this.lat[i]! + (Math.cos(rad) * d) / mPerDegLat;
      let lng = this.lng[i]! + (Math.sin(rad) * d) / (mPerDegLat * Math.cos((lat * Math.PI) / 180));
      if (lat < b.south || lat > b.north) {
        h = 180 - h;
        lat = Math.max(b.south, Math.min(b.north, lat));
      }
      if (lng < b.west || lng > b.east) {
        h = -h;
        lng = Math.max(b.west, Math.min(b.east, lng));
      }
      const zone = this.zoneAtApprox(lng, lat);
      if (zone < 0) {
        // would leave land: stay put and turn around
        this.heading[i] = (((h + 180) % 360) + 360) % 360;
        continue;
      }
      this.heading[i] = ((h % 360) + 360) % 360;
      this.lng[i] = lng;
      this.lat[i] = lat;
      this.leaf[i] = leafCellId(lat, lng);
      this.zoneOf[i] = zone;
    }
    this.tick++;
  }

  start(): void {
    if (this.timer) return;
    this.timer = setInterval(() => this.step(this.tickMs / 1000), this.tickMs);
    this.timer.unref?.();
  }

  stop(): void {
    if (this.timer) clearInterval(this.timer);
    this.timer = null;
  }

  get running(): boolean {
    return this.timer !== null;
  }
}
