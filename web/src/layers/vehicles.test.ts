import { describe, expect, it } from 'vitest';
import type { PointsBatch } from '../api/types';
import { MODEL_OF } from '../icons/models';
import type { VehicleVariant } from '../icons/variants';
import { STEM_MIN_ALTITUDE_M, pickedRow, pictureData } from './vehicles';

type Row = { ds: number; kind: string; route?: string; heading?: number; speed?: number; a1?: number; a2?: number };
const batch = (rows: Row[]): PointsBatch => ({
  length: rows.length,
  id: Uint32Array.from(rows.map((_, i) => 100 + i)),
  lng: Float64Array.from(rows.map((_, i) => -74 + i * 0.001)),
  lat: Float64Array.from(rows.map(() => 40.7)),
  heading: Float32Array.from(rows.map((r) => r.heading ?? 0)),
  speed: Float32Array.from(rows.map((r) => r.speed ?? 0)),
  dataset: Uint16Array.from(rows.map((r) => r.ds)),
  kind: rows.map((r) => r.kind),
  route: rows.map((r) => r.route ?? ''),
  updated_at: new Uint32Array(rows.length),
  attr1: Float32Array.from(rows.map((r) => r.a1 ?? 0)),
  attr2: Float32Array.from(rows.map((r) => r.a2 ?? 0)),
});
const names = new Map([
  [1, 'mta_bus'],
  [2, 'aircraft'],
  [3, 'ais'],
  [6, 'taxi'],
]);

describe('aircraft altitude in the picture data', () => {
  const b = batch([
    { ds: 2, kind: 'large', route: 'JBU1', heading: 90, speed: 80, a1: 3200, a2: 0 }, // 0 cruising
    { ds: 2, kind: 'large', route: 'DAL2', a1: 0, a2: 1 }, // 1 parked
    { ds: 2, kind: 'heavy', route: 'BAW3', speed: 75, a1: -76.2, a2: 0 }, // 2 on final, barometric altitude below zero
    { ds: 2, kind: 'rotorcraft', route: 'N407NY', speed: 18, a1: 150, a2: 0 }, // 3 helicopter
    { ds: 2, kind: 'unknown', route: 'UAL9', speed: 200, a1: 0, a2: 0 }, // 4 no altitude reported
    { ds: 6, kind: 'cash', route: 'VTS', a1: 4.2 }, // 5 taxi: attr1 is trip distance, not altitude
    { ds: 3, kind: 'tug', route: 'X', a1: 900 }, // 6 ship
  ]);

  it('puts flat pictures at their altitude, everything else on the ground', () => {
    const p = pictureData(b, names);
    const z = new Map(Array.from(p.vehicles.rows, (row, k) => [row, p.vehicles.positions[3 * k + 2]!]));
    expect(z.get(0)).toBe(3200);
    expect(z.get(3)).toBe(150);
    for (const row of [1, 2, 4, 5, 6]) expect(z.get(row), `row ${row}`).toBe(0);
    // lng/lat are unchanged.
    expect(p.vehicles.positions[0]).toBe(b.lng[p.vehicles.rows[0]!]);
  });

  it('draws a thin line from each airborne aircraft down to the ground', () => {
    const { top, ground } = pictureData(b, names).stems;
    expect(top.length).toBe(ground.length);
    // Only the two aircraft above STEM_MIN_ALTITUDE_M: JBU1 and the helicopter.
    expect(top.length / 3).toBe(2);
    expect(Array.from(top.filter((_, i) => i % 3 === 2)).sort((a, c) => a - c)).toEqual([150, 3200]);
    expect(Array.from(ground.filter((_, i) => i % 3 === 2))).toEqual([0, 0]);
    expect(Array.from(top.filter((_, i) => i % 3 < 2))).toEqual(Array.from(ground.filter((_, i) => i % 3 < 2)));
    expect(STEM_MIN_ALTITUDE_M).toBeGreaterThan(0);
  });

  it('carries the altitude to 3D models too', () => {
    const asModels = new Set<VehicleVariant>(['air_narrow', 'air_heli', 'taxi', 'ship_tug']);
    const p = pictureData(b, names, asModels);
    const jets = p.models.find((m) => m.name === 'jet')!;
    const k = Array.from(jets.rows).indexOf(0);
    expect(jets.positions[3 * k + 2]).toBe(3200);
    expect(jets.headings[k]).toBe(90);
    expect(Array.from(jets.scales.slice(3 * k, 3 * k + 3))).toEqual([35.8, 37.6, 37.6].map(Math.fround));
    const heli = p.models.find((m) => m.name === 'heli')!;
    expect(heli.positions[2]).toBe(150);
    expect(p.models.find((m) => m.name === 'taxi')!.positions[2]).toBe(0);
  });

  it('with no model, nothing is a model; with a model, the flat picture goes', () => {
    const flat = pictureData(b, names);
    expect(flat.models).toEqual([]);
    expect(flat.vehicles.rows.length).toBe(7);
    const mixed = pictureData(b, names, new Set<VehicleVariant>(['taxi']));
    expect(mixed.models.map((m) => m.name)).toEqual(['taxi']);
    expect(mixed.vehicles.rows.length).toBe(6);
    expect(Array.from(mixed.models[0]!.rows)).toEqual([5]);
    // Cached per batch and model set.
    expect(pictureData(b, names, new Set<VehicleVariant>(['taxi']))).toBe(mixed);
    expect(pictureData(b, names, new Set<VehicleVariant>(['bus_local']))).not.toBe(mixed);
  });
});

describe('picking 3D models', () => {
  const b = batch([
    { ds: 6, kind: 'cash' }, // 0 taxi
    { ds: 1, kind: 'local', route: 'M15' }, // 1 bus
    { ds: 6, kind: 'credit' }, // 2 taxi
    { ds: 2, kind: 'large', route: 'JBU1', speed: 70, a1: 500 }, // 3 plane
  ]);
  const asModels = new Set<VehicleVariant>(['taxi', 'bus_artic_local', 'bus_local']);

  it('maps a sub-layer index back to the batch row', () => {
    const p = pictureData(b, names, asModels);
    expect(MODEL_OF.taxi).toBe('taxi');
    expect(pickedRow(p, 'live-tiles-1-1-1-points-model-taxi', 0)).toBe(0);
    expect(pickedRow(p, 'live-tiles-1-1-1-points-model-taxi', 1)).toBe(2);
    expect(pickedRow(p, 'live-tiles-1-1-1-points-model-bus_artic', 0)).toBe(1);
    expect(pickedRow(p, 'x-points-model-taxi', 2)).toBe(-1);
    expect(pickedRow(p, 'x-points-model-jet', 0)).toBe(-1); // the plane is still flat
    expect(pickedRow(p, 'x-points-vehicles', 0)).toBe(3);
  });
});
