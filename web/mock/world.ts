// Synthetic NYC world for the mock backend: real NTA zones and N objects split across fake
// datasets (mock/datasets.ts). Objects of moving datasets (buses, vessels, aircraft) move
// every tick and report a fresh updated_at; Citi Bike stations change their bike counts.
import { readFileSync } from 'node:fs';
import type { Rect, ZonesCollection } from '../src/api/types.ts';
import { leafCellId } from '../src/s2/index.ts';
import { MOCK_DATASETS, pickWeighted, stationKind, type MockDataset, type Placement } from './datasets.ts';
import { along, type SceneObject } from './scenes.ts';
import { bboxOf, inPolygons, type BBox, type PolygonCoords } from './geo.ts';

type RawFeature = {
  properties: Record<string, unknown>;
  geometry: { type: 'Polygon'; coordinates: PolygonCoords } | { type: 'MultiPolygon'; coordinates: PolygonCoords[] };
};

export type Zone = { id: number; name: string; borough: string; polys: PolygonCoords[]; bbox: BBox };

const GRID = 0.01; // degrees, zone lookup buckets
const FINE = 0.0015; // degrees (~150 m), cached approximate zone lookup for movement

/** Water spawn area for vessels: Upper/Lower Bay and the rivers. */
const HARBOR: Rect = { west: -74.07, south: 40.56, east: -73.9, north: 40.8 };
const AIRPORTS: [number, number][] = [
  [-73.78, 40.645], // JFK
  [-73.874, 40.776], // LaGuardia
];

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
  /** Index into `datasets` per object (the `dataset` column holds `datasets[k].id`). */
  readonly ds: Uint16Array;
  readonly kind: string[];
  readonly route: string[];
  readonly updatedAt: Uint32Array;
  readonly attr1: Float32Array;
  readonly attr2: Float32Array;
  readonly datasets: MockDataset[];
  readonly tickMs: number;
  tick = 0;
  private zoneOf: Int32Array;
  private grid = new Map<number, number[]>();
  private fine = new Map<number, number>();
  private rand: () => number;
  private timer: ReturnType<typeof setInterval> | null = null;

  /** Index of the first scene object (hand-placed rows, see mock/scenes.ts); scene objects run to `n`. */
  readonly sceneStart: number;
  private scene: SceneObject[];
  private travelled: Float64Array;

  constructor(opts: { zonesPath: string; objects: number; tickMs?: number; seed?: number; datasets?: MockDataset[]; scene?: SceneObject[] }) {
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

    this.tickMs = opts.tickMs ?? 1000;
    this.datasets = opts.datasets ?? MOCK_DATASETS;
    const dsIndex = new Map(this.datasets.map((d, k) => [d.name, k]));
    this.scene = (opts.scene ?? []).filter((o) => dsIndex.has(o.dataset));
    this.sceneStart = opts.objects;
    this.n = opts.objects + this.scene.length;
    this.travelled = new Float64Array(this.scene.length);
    this.lng = new Float64Array(this.n);
    this.lat = new Float64Array(this.n);
    this.heading = new Float32Array(this.n);
    this.speed = new Float32Array(this.n);
    this.leaf = new BigUint64Array(this.n);
    this.zoneOf = new Int32Array(this.n);
    this.ds = new Uint16Array(this.n);
    this.kind = new Array<string>(this.n);
    this.route = new Array<string>(this.n);
    this.updatedAt = new Uint32Array(this.n);
    this.attr1 = new Float32Array(this.n);
    this.attr2 = new Float32Array(this.n);
    const now = Math.floor(Date.now() / 1000);
    // Objects are split by share; rounding leftovers go to the last dataset.
    const totalShare = this.datasets.reduce((a, d) => a + d.share, 0);
    const random = this.sceneStart;
    let i = 0;
    this.datasets.forEach((d, k) => {
      const end = k === this.datasets.length - 1 ? random : Math.min(random, i + Math.round((random * d.share) / totalShare));
      for (; i < end; i++) {
        const route = d.route(this.rand, i);
        const kind = d.kindOf ? d.kindOf(route) : pickWeighted(d.kinds, this.rand);
        const [a1, a2] = d.attr(this.rand, kind);
        const onGround = d.place === 'air' && a2 === 1;
        const [lng, lat] = this.spawn(d.place, i, onGround);
        this.lng[i] = lng;
        this.lat[i] = lat;
        const moving = d.speed[1] > 0;
        this.heading[i] = !moving ? 0 : d.headings ? d.headings[Math.floor(this.rand() * d.headings.length)]! : this.rand() * 360;
        this.speed[i] = moving ? d.speed[0] + this.rand() * (d.speed[1] - d.speed[0]) : 0;
        if (onGround) this.speed[i] = Math.min(this.speed[i]!, 8);
        this.leaf[i] = leafCellId(lat, lng);
        this.zoneOf[i] = this.zoneAt(lng, lat);
        this.ds[i] = k;
        this.kind[i] = kind;
        this.route[i] = route;
        this.attr1[i] = a1;
        this.attr2[i] = a2;
        this.updatedAt[i] = d.ttl_s === null ? Math.floor((d.epoch ?? now) - this.rand() * d.ageS) : now - Math.floor(this.rand() * 30);
      }
    });
    this.scene.forEach((o, j) => {
      const i = this.sceneStart + j;
      const k = dsIndex.get(o.dataset)!;
      const d = this.datasets[k]!;
      this.lng[i] = o.lng;
      this.lat[i] = o.lat;
      this.heading[i] = o.heading;
      this.speed[i] = o.speed;
      this.leaf[i] = leafCellId(o.lat, o.lng);
      this.zoneOf[i] = this.zoneAt(o.lng, o.lat);
      this.ds[i] = k;
      this.kind[i] = o.kind;
      this.route[i] = o.route;
      this.attr1[i] = o.attr1 ?? 0;
      this.attr2[i] = o.attr2 ?? 0;
      this.updatedAt[i] = d.ttl_s === null ? Math.floor(d.epoch ?? now) : now;
    });
  }

  /** Scene objects drive straight along their heading and restart after `loopM` metres. */
  private stepScene(dtS: number, now: number): void {
    this.scene.forEach((o, j) => {
      const i = this.sceneStart + j;
      if (this.datasets[this.ds[i]!]!.ttl_s !== null) this.updatedAt[i] = now;
      if (o.speed <= 0) return;
      this.travelled[j]! += o.speed * dtS;
      if (this.travelled[j]! > (o.loopM ?? 1000)) this.travelled[j] = 0;
      const [lng, lat] = along(o.lng, o.lat, o.heading, this.travelled[j]!);
      this.lng[i] = lng;
      this.lat[i] = lat;
      this.leaf[i] = leafCellId(lat, lng);
      this.zoneOf[i] = this.zoneAtApprox(lng, lat);
    });
  }

  private gaussian(): number {
    return Math.sqrt(-2 * Math.log(this.rand() || 1e-12)) * Math.cos(2 * Math.PI * this.rand());
  }

  private spawn(place: Placement, i: number, onGround: boolean): [number, number] {
    const b = this.bounds;
    const uniform = (r: Rect): [number, number] => [r.west + this.rand() * (r.east - r.west), r.south + this.rand() * (r.north - r.south)];
    for (;;) {
      let lng: number, lat: number;
      if (place === 'air') {
        if (!onGround) return uniform(b);
        const [ax, ay] = AIRPORTS[i % AIRPORTS.length]!;
        return [ax + this.gaussian() * 0.006, ay + this.gaussian() * 0.004];
      }
      if (place === 'water') {
        [lng, lat] = uniform(HARBOR);
        if (this.zoneAt(lng, lat) < 0) return [lng, lat];
        continue;
      }
      if (place === 'hotspot' && i % 2 === 0) {
        const [hx, hy, sg] = HOTSPOTS[Math.floor(this.rand() * HOTSPOTS.length)]!;
        lng = hx + this.gaussian() * sg * 1.3;
        lat = hy + this.gaussian() * sg;
      } else {
        [lng, lat] = uniform(b);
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
   * Move every object of a moving dataset by speed·dt along its heading (heading
   * random-walks). Like the real simulation it bounces off the data bounds; the mock also
   * turns objects around when a move would take a bus off land or a vessel onto it.
   * Moving objects report a fresh updated_at; a few Citi Bike stations change counts.
   */
  step(dtS: number): void {
    const b = this.bounds;
    const mPerDegLat = 111_320;
    const now = Math.floor(Date.now() / 1000);
    this.stepScene(dtS, now);
    for (let i = 0; i < this.sceneStart; i++) {
      const d = this.datasets[this.ds[i]!]!;
      if (d.name === 'citibike' && this.kind[i]!.startsWith('station_') && this.kind[i] !== 'station_offline' && this.rand() < 0.05) {
        const total = this.attr1[i]! + this.attr2[i]!;
        const bikes = Math.max(0, Math.min(total, this.attr1[i]! + Math.round((this.rand() - 0.5) * 4)));
        this.attr1[i] = bikes;
        this.attr2[i] = total - bikes;
        this.kind[i] = stationKind(bikes, total - bikes);
        this.updatedAt[i] = now;
      }
      if (this.speed[i] === 0) {
        // Anchored vessels and parked aircraft keep reporting; stations only when counts change.
        if (d.ttl_s !== null && d.name !== 'citibike') this.updatedAt[i] = now;
        continue;
      }
      let h = this.heading[i]! + (this.rand() - 0.5) * d.turn;
      const dist = this.speed[i]! * dtS;
      const rad = (h * Math.PI) / 180;
      let lat = this.lat[i]! + (Math.cos(rad) * dist) / mPerDegLat;
      let lng = this.lng[i]! + (Math.sin(rad) * dist) / (mPerDegLat * Math.cos((lat * Math.PI) / 180));
      if (lat < b.south || lat > b.north) {
        h = 180 - h;
        lat = Math.max(b.south, Math.min(b.north, lat));
      }
      if (lng < b.west || lng > b.east) {
        h = -h;
        lng = Math.max(b.west, Math.min(b.east, lng));
      }
      const zone = this.zoneAtApprox(lng, lat);
      const blocked = d.place === 'water' ? zone >= 0 : d.place !== 'air' && zone < 0;
      this.updatedAt[i] = now;
      if (blocked) {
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
