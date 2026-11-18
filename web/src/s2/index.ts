// Minimal S2 cell math: lat/lng → cell id → token, and token → centre lat/lng.
// A port of the relevant parts of the Go/C++ S2 library (quadratic projection,
// Hilbert-curve lookup tables). Cell ids are 64-bit, so they are BigInts here;
// only the token form ever crosses the wire.

export const MAX_LEVEL = 30;
const POS_BITS = 2 * MAX_LEVEL + 1;
const LOOKUP_BITS = 4;
const SWAP = 1;
const INVERT = 2;
const MAX_SIZE = 1 << MAX_LEVEL;

const posToIJ = [
  [0, 1, 3, 2],
  [0, 2, 3, 1],
  [3, 2, 0, 1],
  [3, 1, 0, 2],
];
const posToOrientation = [SWAP, 0, 0, INVERT | SWAP];

const lookupPos = new Int32Array(1 << (2 * LOOKUP_BITS + 2));
const lookupIJ = new Int32Array(1 << (2 * LOOKUP_BITS + 2));

function initLookupCell(level: number, i: number, j: number, origOrientation: number, pos: number, orientation: number): void {
  if (level === LOOKUP_BITS) {
    const ij = (i << LOOKUP_BITS) + j;
    lookupPos[(ij << 2) + origOrientation] = (pos << 2) + orientation;
    lookupIJ[(pos << 2) + origOrientation] = (ij << 2) + orientation;
    return;
  }
  level++;
  i <<= 1;
  j <<= 1;
  pos <<= 2;
  const r = posToIJ[orientation]!;
  for (let k = 0; k < 4; k++) {
    initLookupCell(level, i + (r[k]! >> 1), j + (r[k]! & 1), origOrientation, pos + k, orientation ^ posToOrientation[k]!);
  }
}
initLookupCell(0, 0, 0, 0, 0, 0);
initLookupCell(0, 0, 0, SWAP, 0, SWAP);
initLookupCell(0, 0, 0, INVERT, 0, INVERT);
initLookupCell(0, 0, 0, SWAP | INVERT, 0, SWAP | INVERT);

type XYZ = [number, number, number];

function latLngToXYZ(lat: number, lng: number): XYZ {
  const phi = (lat * Math.PI) / 180;
  const theta = (lng * Math.PI) / 180;
  const c = Math.cos(phi);
  return [c * Math.cos(theta), c * Math.sin(theta), Math.sin(phi)];
}

function xyzToFaceUV([x, y, z]: XYZ): [number, number, number] {
  const ax = Math.abs(x);
  const ay = Math.abs(y);
  const az = Math.abs(z);
  let face = ax > ay ? (ax > az ? 0 : 2) : ay > az ? 1 : 2;
  if ([x, y, z][face]! < 0) face += 3;
  switch (face) {
    case 0: return [0, y / x, z / x];
    case 1: return [1, -x / y, z / y];
    case 2: return [2, -x / z, -y / z];
    case 3: return [3, z / x, y / x];
    case 4: return [4, z / y, -x / y];
    default: return [5, -y / z, -x / z];
  }
}

function faceUVToXYZ(face: number, u: number, v: number): XYZ {
  switch (face) {
    case 0: return [1, u, v];
    case 1: return [-u, 1, v];
    case 2: return [-u, -v, 1];
    case 3: return [-1, -v, -u];
    case 4: return [v, -1, -u];
    default: return [v, u, -1];
  }
}

function uvToST(u: number): number {
  return u >= 0 ? 0.5 * Math.sqrt(1 + 3 * u) : 1 - 0.5 * Math.sqrt(1 - 3 * u);
}

function stToUV(s: number): number {
  return s >= 0.5 ? (1 / 3) * (4 * s * s - 1) : (1 / 3) * (1 - 4 * (1 - s) * (1 - s));
}

function stToIJ(s: number): number {
  return Math.max(0, Math.min(MAX_SIZE - 1, Math.floor(MAX_SIZE * s)));
}

function cellIdFromFaceIJ(face: number, i: number, j: number): bigint {
  // Assemble the 64-bit position as two unsigned 32-bit halves, then go to BigInt once.
  let hi = face << 28;
  let lo = 0;
  let bits = face & SWAP;
  const mask = (1 << LOOKUP_BITS) - 1;
  for (let k = 7; k >= 0; k--) {
    bits += ((i >> (k * LOOKUP_BITS)) & mask) << (LOOKUP_BITS + 2);
    bits += ((j >> (k * LOOKUP_BITS)) & mask) << 2;
    bits = lookupPos[bits]!;
    const chunk = bits >> 2; // 8 bits of position
    if (k >= 4) hi |= chunk << ((k - 4) * 8);
    else lo |= chunk << (k * 8);
    bits &= SWAP | INVERT;
  }
  const n = (BigInt(hi >>> 0) << 32n) | BigInt(lo >>> 0);
  return ((n << 1n) | 1n) & 0xffffffffffffffffn;
}

/** Leaf (level-30) cell id containing the point. */
export function leafCellId(lat: number, lng: number): bigint {
  const [face, u, v] = xyzToFaceUV(latLngToXYZ(lat, lng));
  return cellIdFromFaceIJ(face, stToIJ(uvToST(u)), stToIJ(uvToST(v)));
}

export function lsbForLevel(level: number): bigint {
  return 1n << BigInt(2 * (MAX_LEVEL - level));
}

export function cellLevel(id: bigint): number {
  let level = MAX_LEVEL;
  let x = id;
  while ((x & 1n) === 0n && level > 0) {
    x >>= 2n;
    level--;
  }
  return level;
}

export function parentAtLevel(id: bigint, level: number): bigint {
  const lsb = lsbForLevel(level);
  return (id & -lsb) | lsb;
}

export function cellIdFromLatLng(lat: number, lng: number, level: number): bigint {
  return parentAtLevel(leafCellId(lat, lng), level);
}

export function rangeMin(id: bigint): bigint {
  return id - ((id & -id) - 1n);
}

export function rangeMax(id: bigint): bigint {
  return id + ((id & -id) - 1n);
}

export function toToken(id: bigint): string {
  if (id === 0n) return 'X';
  return id.toString(16).padStart(16, '0').replace(/0+$/, '');
}

export function fromToken(token: string): bigint {
  if (!/^[0-9a-fA-F]{1,16}$/.test(token)) throw new Error(`invalid S2 token: ${token}`);
  return BigInt('0x' + token.padEnd(16, '0'));
}

export function face(id: bigint): number {
  return Number(id >> BigInt(POS_BITS));
}

function faceIJ(id: bigint): [number, number, number] {
  const f = face(id);
  let orientation = f & SWAP;
  let i = 0;
  let j = 0;
  let nbits = MAX_LEVEL - 7 * LOOKUP_BITS;
  for (let k = 7; k >= 0; k--) {
    const chunk = Number((id >> BigInt(k * 2 * LOOKUP_BITS + 1)) & BigInt((1 << (2 * nbits)) - 1));
    orientation = lookupIJ[orientation + (chunk << 2)]!;
    i += (orientation >> (LOOKUP_BITS + 2)) * 2 ** (k * LOOKUP_BITS);
    j += ((orientation >> 2) & ((1 << LOOKUP_BITS) - 1)) * 2 ** (k * LOOKUP_BITS);
    orientation &= SWAP | INVERT;
    nbits = LOOKUP_BITS;
  }
  return [f, i, j];
}

/** Geometric centre of the cell, as [lng, lat]. */
export function cellCenter(id: bigint): [number, number] {
  const level = cellLevel(id);
  const [f, i, j] = faceIJ(id);
  const size = 2 ** (MAX_LEVEL - level);
  const si = Math.floor(i / size) * size + size / 2;
  const sj = Math.floor(j / size) * size + size / 2;
  const [x, y, z] = faceUVToXYZ(f, stToUV(si / MAX_SIZE), stToUV(sj / MAX_SIZE));
  const lat = (Math.atan2(z, Math.hypot(x, y)) * 180) / Math.PI;
  const lng = (Math.atan2(y, x) * 180) / Math.PI;
  return [lng, lat];
}

export function tokenCenter(token: string): [number, number] {
  return cellCenter(fromToken(token));
}

/** Lng/lat bounding box of the cell's four vertices (cells never cross the antimeridian at the levels used here). */
export function cellBounds(id: bigint): { west: number; south: number; east: number; north: number } {
  const level = cellLevel(id);
  const [f, i, j] = faceIJ(id);
  const size = 2 ** (MAX_LEVEL - level);
  const i0 = Math.floor(i / size) * size;
  const j0 = Math.floor(j / size) * size;
  const b = { west: Infinity, south: Infinity, east: -Infinity, north: -Infinity };
  for (const [si, sj] of [
    [i0, j0],
    [i0 + size, j0],
    [i0, j0 + size],
    [i0 + size, j0 + size],
  ] as const) {
    const [x, y, z] = faceUVToXYZ(f, stToUV(si / MAX_SIZE), stToUV(sj / MAX_SIZE));
    const lat = (Math.atan2(z, Math.hypot(x, y)) * 180) / Math.PI;
    const lng = (Math.atan2(y, x) * 180) / Math.PI;
    b.west = Math.min(b.west, lng);
    b.east = Math.max(b.east, lng);
    b.south = Math.min(b.south, lat);
    b.north = Math.max(b.north, lat);
  }
  return b;
}

/** Rough cell edge length in degrees of latitude at a level (S2 average edge ≈ 10 000 km / 2^level). */
export function approxCellEdgeDeg(level: number): number {
  return 90 / 2 ** level;
}
