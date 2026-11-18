import { existsSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { MODEL_NAMES, MODEL_OF, MODEL_PX_FACTOR, modelOrientation, modelScale, modelTint, modelVariantsAt, modelZoom, variantSetKey } from './models';
import { VEHICLES, altitudeM, vehiclePixelLength, type VehicleVariant } from './variants';

const ALL = Object.keys(VEHICLES) as VehicleVariant[];

describe('model per variant', () => {
  it('maps every vehicle variant to a model that exists as a file', () => {
    for (const v of ALL) {
      expect(MODEL_NAMES, v).toContain(MODEL_OF[v]);
      expect(existsSync(new URL(`../../public/models/${MODEL_OF[v]}.glb`, import.meta.url)), MODEL_OF[v]).toBe(true);
    }
    // Every model is used by something.
    expect(new Set(Object.values(MODEL_OF))).toEqual(new Set(MODEL_NAMES));
  });

  it('shares models between variants and tints them apart', () => {
    expect(MODEL_OF.bus_local).toBe(MODEL_OF.bus_sbs);
    expect(MODEL_OF.air_narrow).toBe(MODEL_OF.air_wide);
    expect(modelTint('taxi')).not.toEqual(modelTint('car'));
    expect(modelTint('air_narrow')).toEqual(modelTint('air_wide'));
    expect(modelTint('ship_container')).toEqual([255, 255, 255]); // models with their own colours stay untinted
  });

  it('scales a unit-beam, unit-length model to the true width and length', () => {
    expect(modelScale('taxi')).toEqual([2.0, 5.4, 5.4]);
    expect(modelScale('bus_artic_sbs')).toEqual([2.6, 18.3, 18.3]);
    expect(modelScale('air_narrow')).toEqual([35.8, 37.6, 37.6]);
  });

  it('turns the model with the heading (glTF y-up stood upright, yaw counter-clockwise)', () => {
    expect(modelOrientation(0)).toEqual([0, -0, 90]);
    expect(modelOrientation(90)).toEqual([0, -90, 90]);
    expect(modelOrientation(209)[1]).toBe(-209);
  });
});

describe('flat picture → 3D model switch', () => {
  const lat = 40.75;
  it('happens where the true size is MODEL_PX_FACTOR times the minimum size', () => {
    for (const v of ALL) {
      const z = modelZoom(v, lat);
      expect(vehiclePixelLength(v, z, lat) / VEHICLES[v].minPx, v).toBeCloseTo(MODEL_PX_FACTOR, 6);
    }
  });

  it('is orderly: ships first, then planes, then buses, then cabs', () => {
    expect(modelZoom('ship_container', lat)).toBeLessThan(modelZoom('air_narrow', lat));
    expect(modelZoom('air_narrow', lat)).toBeLessThan(modelZoom('bus_local', lat));
    expect(modelZoom('bus_local', lat)).toBeLessThan(modelZoom('taxi', lat));
    // Nothing is a 3D model out at city scale.
    expect(Math.min(...ALL.map((v) => modelZoom(v, lat)))).toBeGreaterThan(10);
  });

  it('grows the set of models as you zoom in, and is empty zoomed out', () => {
    expect(modelVariantsAt(9, lat).size).toBe(0);
    let last = 0;
    for (const z of [11, 13, 15, 16, 17, 18, 20]) {
      const n = modelVariantsAt(z, lat).size;
      expect(n).toBeGreaterThanOrEqual(last);
      last = n;
    }
    expect(modelVariantsAt(20, lat).size).toBe(ALL.length);
    const mid = modelVariantsAt(16, lat);
    expect(mid.has('ship_container')).toBe(true);
    expect(mid.has('taxi')).toBe(false);
  });

  it('has an order-independent key', () => {
    expect(variantSetKey(new Set<VehicleVariant>(['taxi', 'bus_local']))).toBe(variantSetKey(new Set<VehicleVariant>(['bus_local', 'taxi'])));
  });
});

describe('altitude', () => {
  it('is the aircraft feed’s altitude (attr1, metres) while airborne', () => {
    expect(altitudeM('aircraft', 'large', 3200, 0)).toBe(3200);
    expect(altitudeM('opensky', 'heavy', 11_000, 0)).toBe(11_000);
  });
  it('puts missing, ground, negative and bad values on the ground', () => {
    expect(altitudeM('aircraft', 'large', 0, 0)).toBe(0); // the API sends 0 for “unknown”
    expect(altitudeM('aircraft', 'large', 120, 1)).toBe(0); // on ground (attr2 = 1)
    expect(altitudeM('aircraft', 'unknown', -76.2, 0)).toBe(0); // barometric altitude below sea level on final
    expect(altitudeM('aircraft', 'large', NaN, 0)).toBe(0);
    expect(altitudeM('aircraft', 'on_ground', 50, 0)).toBe(0);
  });
  it('reads attr2 as the ground flag only in the category schema', () => {
    // Legacy schema: kind = airborne / on_ground and attr2 = vertical rate.
    expect(altitudeM('aircraft', 'airborne', 900, 1)).toBe(900);
  });
  it('caps absurd values and ignores other datasets', () => {
    expect(altitudeM('aircraft', 'large', 1e9, 0)).toBe(20_000);
    expect(altitudeM('mta_bus', 'local', 500, 0)).toBe(0);
    expect(altitudeM('taxi', 'cash', 12, 0)).toBe(0);
  });
});
