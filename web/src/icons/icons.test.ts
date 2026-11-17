import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, join } from 'node:path';
import { describe, expect, it } from 'vitest';
import type { PointsBatch } from '../api/types';
import { pickedRow, pictureData, patchIconShader } from '../layers/vehicles';
import { allIconKeys, cellHeight, drawingForKey, iconKey, packCells } from './atlas';
import { drawing, toSvg } from './shapes';
import {
  ALL_VARIANTS,
  MANHATTAN_GRID_DEG,
  VARIANT_LABELS,
  VEHICLES,
  aircraftVariant,
  busVariant,
  citibikeVariant,
  drawnHeading,
  isVehicle,
  metersPerPixel,
  shipVariant,
  trueScaleZoom,
  variantFor,
  vehiclePixelLength,
  type VehicleVariant,
} from './variants';

describe('kind → variant', () => {
  it('buses: express coaches, SBS artics (a few SBS routes run 40 ft), local artic routes, 40 ft default', () => {
    expect(busVariant('express', 'BXM7')).toBe('bus_coach');
    expect(busVariant('', 'X27')).toBe('bus_coach'); // route prefix alone is enough
    expect(busVariant('express', 'SIM1C')).toBe('bus_coach');
    expect(busVariant('sbs', 'M14D+')).toBe('bus_artic_sbs');
    expect(busVariant('sbs', 'M34+')).toBe('bus_artic_sbs');
    expect(busVariant('sbs', 'S79+')).toBe('bus_sbs');
    expect(busVariant('local', 'M15')).toBe('bus_artic_local');
    expect(busVariant('local', 'BX12')).toBe('bus_artic_local');
    expect(busVariant('local', 'M42')).toBe('bus_local');
    expect(busVariant('shuttle', 'T1')).toBe('bus_local');
    expect(busVariant('bus', '')).toBe('bus_local');
  });

  it('ships: hull by AIS type, the Staten Island Ferry by name, workboat when unknown', () => {
    expect(shipVariant('cargo', 'MSC ANNA')).toBe('ship_container');
    expect(shipVariant('tanker', '')).toBe('ship_tanker');
    expect(shipVariant('tug', 'JRT MORAN')).toBe('ship_tug');
    expect(shipVariant('passenger', 'NYC FERRY SOUNDVIEW')).toBe('ship_ferry');
    expect(shipVariant('passenger', 'Sandy Ground')).toBe('ship_si_ferry');
    expect(shipVariant('passenger', 'SSG MICHAEL H. OLLIS')).toBe('ship_si_ferry');
    expect(shipVariant('', 'SPIRIT OF AMERICA')).toBe('ship_si_ferry'); // before static data arrives
    expect(shipVariant('pleasure', 'SEA BREEZE')).toBe('ship_pleasure');
    expect(shipVariant('other', 'X')).toBe('ship_other');
    expect(shipVariant('', '')).toBe('ship_other');
    expect(shipVariant('submarine', '')).toBe('ship_other');
  });

  it('aircraft: emitter category first (number, DO-260 code or word), else the callsign', () => {
    expect(aircraftVariant('8', 'N407NY')).toBe('air_heli');
    expect(aircraftVariant('A7', '')).toBe('air_heli');
    expect(aircraftVariant('airborne:6', 'DAL1')).toBe('air_wide');
    expect(aircraftVariant('on_ground|A1', 'N1')).toBe('air_light');
    expect(aircraftVariant('rotorcraft', '')).toBe('air_heli');
    expect(aircraftVariant('3', 'JBU1')).toBe('air_regional');
    expect(aircraftVariant('17', '')).toBe('air_ground');
    // No category: guess from the callsign.
    expect(aircraftVariant('airborne', 'JBU1234')).toBe('air_narrow');
    expect(aircraftVariant('airborne', 'RPA4521')).toBe('air_regional');
    expect(aircraftVariant('on_ground', 'BAW117')).toBe('air_wide');
    expect(aircraftVariant('airborne', 'N172SP')).toBe('air_light');
    expect(aircraftVariant('', '')).toBe('air_narrow');
    expect(aircraftVariant('0', 'UAL611')).toBe('air_narrow'); // 0 = no information
    // Too slow to be a fixed-wing aircraft in flight: a helicopter (not when on the ground).
    expect(aircraftVariant('airborne', 'N407NY', 20)).toBe('air_heli');
    expect(aircraftVariant('airborne', 'N407NY', 60)).toBe('air_light');
    expect(aircraftVariant('on_ground', 'JBU1', 8)).toBe('air_narrow');
    expect(variantFor('aircraft', 'airborne', 'N350TC', 300, 0, 15)).toBe('air_heli');
    // Category names in kind (the feeder's planned follow-up); `unknown` falls back.
    expect(aircraftVariant('heavy', 'DAL1')).toBe('air_wide');
    expect(aircraftVariant('high_vortex', '')).toBe('air_narrow');
    expect(aircraftVariant('ground_vehicle', '')).toBe('air_ground');
    expect(aircraftVariant('unknown', 'RPA1')).toBe('air_regional');
    // Category schema (attr2 = on_ground): slow is a helicopter only when airborne, so
    // taxiing jets are not; attr2 is never read as on_ground in the airborne/on_ground schema.
    expect(aircraftVariant('unknown', 'JBU1', 12, 1)).toBe('air_narrow');
    expect(aircraftVariant('unknown', 'N44', 20, 0)).toBe('air_heli');
    expect(variantFor('aircraft', 'unknown', 'N44', -76, 0, 20)).toBe('air_heli'); // negative baro altitude on final
    expect(variantFor('aircraft', 'unknown', 'JBU1', 0, 1, 10)).toBe('air_narrow');
    expect(aircraftVariant('on_ground', 'N44', 20, 0)).toBe('air_light');
    expect(aircraftVariant('airborne', 'N44', 20, -3)).toBe('air_heli'); // attr2 = vertical rate here
  });

  it('Citi Bike: station fill in eighths, never rounding "some" to empty or full; offline and e-bikes', () => {
    expect(citibikeVariant('station_has_bikes', 5, 5)).toBe('station_4');
    expect(citibikeVariant('station_has_bikes', 1, 40)).toBe('station_1');
    expect(citibikeVariant('station_has_bikes', 40, 1)).toBe('station_7');
    expect(citibikeVariant('station_empty', 0, 20)).toBe('station_0');
    expect(citibikeVariant('station_full', 20, 0)).toBe('station_8');
    expect(citibikeVariant('station_offline', 3, 3)).toBe('station_offline');
    expect(citibikeVariant('ebike', 1, 0)).toBe('ebike');
    expect(citibikeVariant('station_has_bikes', 0, 0)).toBe('station_0');
  });

  it('per dataset; datasets without a picture stay dots', () => {
    expect(variantFor('taxi', 'cash', 'VTS', 1, 2)).toBe('taxi');
    expect(variantFor('sim', 'vehicle', '', 0, 0)).toBe('car');
    expect(variantFor('opensky', '', 'UAL1', 0, 0)).toBe('air_narrow');
    expect(variantFor('nyc311', 'Noise', 'NYPD', 0, 0)).toBeNull();
    expect(variantFor('collisions', 'fatal', '', 0, 0)).toBeNull();
  });

  it('draws heading-less taxi pickups along the Manhattan grid; markers never rotate', () => {
    expect(drawnHeading('taxi', 0, 0)).toBe(MANHATTAN_GRID_DEG);
    expect(drawnHeading('taxi', 90, 0)).toBe(90);
    expect(drawnHeading('bus_local', 0, 0)).toBe(0);
    expect(drawnHeading('ship_tug', 245, 3)).toBe(245);
    expect(drawnHeading('station_3', 120, 0)).toBe(0);
  });

  it('airline accents only for airliner silhouettes with a known airline', () => {
    expect(iconKey('air_narrow', 'JBU1234')).toBe('air_narrow@JBU');
    expect(iconKey('air_wide', 'BAW117')).toBe('air_wide@BAW');
    expect(iconKey('air_narrow', 'XYZ1')).toBe('air_narrow');
    expect(iconKey('air_heli', 'DAL1')).toBe('air_heli');
    expect(iconKey('bus_local', 'M15')).toBe('bus_local');
  });
});

describe('metres → pixels', () => {
  const NYC = 40.75;

  it('ground resolution follows Web Mercator (512 px world at z0)', () => {
    expect(metersPerPixel(0, 0)).toBeCloseTo(78_271.5, 0);
    expect(metersPerPixel(17, NYC)).toBeCloseTo(0.4527, 3);
    expect(metersPerPixel(18, NYC)).toBeCloseTo(metersPerPixel(17, NYC) / 2, 9);
  });

  it('true scale at street zoom: a 40 ft bus is ~12.5 m, an artic ~18.3 m, an A320 37.6 m', () => {
    const z = 18;
    const mpp = metersPerPixel(z, NYC);
    expect(vehiclePixelLength('bus_local', z, NYC)).toBeCloseTo(12.5 / mpp, 6);
    expect(vehiclePixelLength('bus_artic_sbs', z, NYC) / vehiclePixelLength('bus_local', z, NYC)).toBeCloseTo(18.3 / 12.5, 6);
    expect(vehiclePixelLength('air_narrow', z, NYC)).toBeCloseTo(37.6 / mpp, 6);
    expect(VEHICLES.air_narrow.width).toBeCloseTo(35.8);
    expect(VEHICLES.bus_local.width).toBeCloseTo(2.6);
  });

  it('never smaller than the minimum when zoomed out, and the minimum ends at trueScaleZoom', () => {
    for (const v of Object.keys(VEHICLES) as VehicleVariant[]) {
      expect(vehiclePixelLength(v, 10, NYC)).toBe(VEHICLES[v].minPx);
      const z = trueScaleZoom(v, NYC);
      expect(VEHICLES[v].length / metersPerPixel(z, NYC)).toBeCloseTo(VEHICLES[v].minPx, 6);
      expect(vehiclePixelLength(v, z + 1, NYC)).toBeCloseTo(2 * VEHICLES[v].minPx, 6);
    }
  });

  it('minimum sizes keep the size order when zoomed out (taxi < bus < artic, small boats < ships)', () => {
    expect(VEHICLES.taxi.minPx).toBeLessThan(VEHICLES.bus_local.minPx);
    expect(VEHICLES.bus_local.minPx).toBeLessThan(VEHICLES.bus_artic_local.minPx);
    expect(VEHICLES.ship_pleasure.minPx).toBeLessThan(VEHICLES.ship_tug.minPx);
    expect(VEHICLES.ship_tug.minPx).toBeLessThan(VEHICLES.ship_container.minPx);
    expect(VEHICLES.air_light.minPx).toBeLessThan(VEHICLES.air_narrow.minPx);
    expect(VEHICLES.air_narrow.minPx).toBeLessThan(VEHICLES.air_wide.minPx);
  });
});

describe('drawings and atlas', () => {
  it('every variant has a label and a drawing the size of the real thing', () => {
    for (const v of ALL_VARIANTS) {
      expect(VARIANT_LABELS[v]).toBeTruthy();
      const d = drawing(v);
      expect(d.shapes.length).toBeGreaterThan(2);
      if (isVehicle(v)) {
        expect(d.width).toBe(VEHICLES[v].width);
        expect(d.height).toBe(VEHICLES[v].length);
      }
      // Path coordinates stay within the box (plus a little for mirrors and strokes).
      const tol = 0.06 * Math.max(d.width, d.height) + 0.4;
      for (const s of d.shapes) {
        expect(s.d).not.toMatch(/NaN|undefined/);
        const nums = s.d.match(/-?\d+(\.\d+)?/g)!.map(Number);
        for (const n of nums) expect(Math.abs(n)).toBeLessThanOrEqual(Math.max(Math.abs(d.x0), Math.abs(d.x0 + d.width), Math.abs(d.y0), Math.abs(d.y0 + d.height)) + tol);
      }
      expect(toSvg(d)).toMatch(/^<svg [^>]*viewBox="[-\d. ]+">.*<\/svg>$/);
      expect(toSvg(d, 20, true)).toContain('rotate(90)');
    }
  });

  it('packs every key into a 2048 px atlas without overlaps', () => {
    const keys = allIconKeys(ALL_VARIANTS);
    expect(keys).toContain('air_narrow@JBU');
    expect(new Set(keys).size).toBe(keys.length);
    const cells = keys.map((key) => {
      const d = drawingForKey(key);
      const height = cellHeight(key);
      return { key, height, width: Math.max(4, Math.round((height * d.width) / d.height)) };
    });
    const { mapping, height } = packCells(cells);
    expect(height).toBeLessThanOrEqual(4096);
    const rects = Object.values(mapping);
    expect(rects.length).toBe(keys.length);
    for (const a of rects) {
      expect(a.x + a.width).toBeLessThanOrEqual(2048);
      for (const b of rects) {
        if (a === b) continue;
        const overlap = a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height;
        expect(overlap).toBe(false);
      }
    }
    expect(cellHeight('ship_container')).toBe(512);
    expect(cellHeight('taxi')).toBe(128);
    expect(cellHeight('station_3')).toBe(96);
  });
});

describe('icon layer', () => {
  it("patches deck.gl's IconLayer shader for a per-instance minimum size", () => {
    const req = createRequire(import.meta.url);
    const dist = dirname(req.resolve('@deck.gl/layers')); // …/@deck.gl/layers/dist
    const vs = readFileSync(join(dist, 'icon-layer/icon-layer-vertex.glsl.js'), 'utf8');
    const patched = patchIconShader(vs);
    expect(patched).toContain('in float instanceMinPixels;');
    expect(patched).toContain('max(icon.sizeMinPixels, instanceMinPixels), icon.sizeMaxPixels');
    expect(() => patchIconShader('void main() {}')).toThrow(/shader changed/);
  });

  const batch = (rows: { ds: number; kind: string; route: string; heading?: number; speed?: number; a1?: number; a2?: number }[]): PointsBatch => ({
    length: rows.length,
    id: Uint32Array.from(rows.map((_, i) => 100 + i)),
    lng: Float64Array.from(rows.map((_, i) => -74 + i * 0.001)),
    lat: Float64Array.from(rows.map(() => 40.7)),
    heading: Float32Array.from(rows.map((r) => r.heading ?? 0)),
    speed: Float32Array.from(rows.map((r) => r.speed ?? 0)),
    dataset: Uint16Array.from(rows.map((r) => r.ds)),
    kind: rows.map((r) => r.kind),
    route: rows.map((r) => r.route),
    updated_at: new Uint32Array(rows.length),
    attr1: Float32Array.from(rows.map((r) => r.a1 ?? 0)),
    attr2: Float32Array.from(rows.map((r) => r.a2 ?? 0)),
  });
  const names = new Map([
    [1, 'mta_bus'],
    [2, 'aircraft'],
    [3, 'ais'],
    [4, 'citibike'],
    [5, 'nyc311'],
    [6, 'taxi'],
  ]);

  it('splits a batch into vehicles (ships, road, aircraft order), markers and dots, mapping picks back to rows', () => {
    const b = batch([
      { ds: 2, kind: 'airborne', route: 'JBU1', heading: 90, speed: 70 }, // 0
      { ds: 1, kind: 'sbs', route: 'M34+', heading: 119, a1: 1 }, // 1 bunched
      { ds: 5, kind: 'Noise', route: '' }, // 2 dot
      { ds: 3, kind: 'tug', route: 'JRT MORAN', heading: 10 }, // 3
      { ds: 4, kind: 'station_has_bikes', route: 'x', a1: 3, a2: 5 }, // 4 marker
      { ds: 6, kind: 'cash', route: 'VTS' }, // 5 taxi, no heading
      { ds: 9, kind: '', route: '' }, // 6 unknown dataset → dot
    ]);
    const p = pictureData(b, names);
    expect(Array.from(p.vehicles.rows)).toEqual([3, 5, 1, 0]);
    expect(p.vehicles.keys).toEqual(['ship_tug', 'taxi', 'bus_artic_sbs', 'air_narrow@JBU']);
    expect(Array.from(p.vehicles.angles)).toEqual([-10, -MANHATTAN_GRID_DEG, -119, -90]);
    expect(Array.from(p.vehicles.sizes)).toEqual([30, 5.4, 18.3, 37.6].map((x) => Math.fround(x)));
    expect(Array.from(p.vehicles.minPx)).toEqual([VEHICLES.ship_tug.minPx, VEHICLES.taxi.minPx, VEHICLES.bus_artic_sbs.minPx, VEHICLES.air_narrow.minPx]);
    expect(Array.from(p.vehicles.positions.slice(0, 2))).toEqual([b.lng[3], b.lat[3]]);
    expect(p.markers.keys).toEqual(['station_3']); // 3 of 8
    expect(Array.from(p.dotRows)).toEqual([2, 6]);
    expect(Array.from(p.bunched)).toEqual([b.lng[1], b.lat[1]]);
    expect(pickedRow(p, 'live-tiles-1-2-3-points-vehicles', 2)).toBe(1);
    expect(pickedRow(p, 'x-points-markers', 0)).toBe(4);
    expect(pickedRow(p, 'x-points', 1)).toBe(6);
    expect(pickedRow(p, 'x-points-vehicles', 9)).toBe(-1);
    expect(pictureData(b, names)).toBe(p); // cached per batch
  });
});
