import { describe, expect, it } from 'vitest';
import { createRequire } from 'node:module';
import {
  cellBounds,
  cellCenter,
  cellIdFromLatLng,
  cellLevel,
  fromToken,
  parentAtLevel,
  rangeMax,
  rangeMin,
  toToken,
  tokenCenter,
} from './index';

// Reference implementation (the same Hilbert-quadkey scheme deck.gl's S2Layer decodes with).
const require = createRequire(import.meta.url);
const { S2 } = require('s2-geometry') as {
  S2: {
    latLngToKey(lat: number, lng: number, level: number): string;
    keyToId(key: string): string;
  };
};

function rng(seed: number): () => number {
  let s = seed >>> 0;
  return () => {
    s = (s * 1664525 + 1013904223) >>> 0;
    return s / 2 ** 32;
  };
}

describe('s2', () => {
  it('matches the reference implementation for random points and levels', () => {
    const r = rng(42);
    for (let n = 0; n < 2000; n++) {
      const lat = r() * 170 - 85;
      const lng = r() * 360 - 180;
      const level = 1 + Math.floor(r() * 30);
      const ours = cellIdFromLatLng(lat, lng, level);
      const ref = BigInt(S2.keyToId(S2.latLngToKey(lat, lng, level)));
      expect(ours, `${lat},${lng} @${level}`).toBe(ref);
    }
  });

  it('produces the familiar NYC token prefix', () => {
    // Times Square
    const id = cellIdFromLatLng(40.758, -73.9855, 30);
    expect(toToken(parentAtLevel(id, 5))).toBe('89c4');
    expect(toToken(parentAtLevel(id, 8))).toBe('89c25');
  });

  it('round-trips tokens and levels', () => {
    const id = cellIdFromLatLng(40.7, -74, 13);
    expect(cellLevel(id)).toBe(13);
    expect(fromToken(toToken(id))).toBe(id);
    expect(toToken(id)).not.toMatch(/0$/);
    expect(rangeMin(id) <= id && id <= rangeMax(id)).toBe(true);
    // leaf ids are odd, so the range holds (max - min) / 2 + 1 leaves
    expect((rangeMax(id) - rangeMin(id)) / 2n + 1n).toBe(1n << BigInt(2 * (30 - 13)));
  });

  it('cell centre lies inside the cell', () => {
    const r = rng(7);
    for (let n = 0; n < 500; n++) {
      const lat = r() * 170 - 85;
      const lng = r() * 360 - 180;
      const level = 2 + Math.floor(r() * 20);
      const token = toToken(cellIdFromLatLng(lat, lng, level));
      const [clng, clat] = tokenCenter(token);
      expect(toToken(cellIdFromLatLng(clat, clng, level))).toBe(token);
    }
  });

  it('rejects malformed tokens', () => {
    expect(() => fromToken('xyz')).toThrow(/invalid S2 token/);
  });
});

describe('cellBounds', () => {
  it('contains the point and the centre, and is about one cell across', () => {
    const id = cellIdFromLatLng(40.758, -73.9855, 16);
    const b = cellBounds(id);
    const [lng, lat] = cellCenter(id);
    for (const [x, y] of [[-73.9855, 40.758], [lng, lat]] as const) {
      expect(x).toBeGreaterThan(b.west);
      expect(x).toBeLessThan(b.east);
      expect(y).toBeGreaterThan(b.south);
      expect(y).toBeLessThan(b.north);
    }
    // A level-16 cell is ≈ 140 m: ~0.0013° of latitude.
    expect(b.north - b.south).toBeGreaterThan(0.0008);
    expect(b.north - b.south).toBeLessThan(0.002);
  });
});
