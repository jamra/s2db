// The generated glTF models (public/models/*.glb): valid, low-poly, normalised, and in sync
// with the generator script.
import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { MODEL_NAMES } from '../src/icons/models';
import { MODELS, buildModel, type ModelName } from '../scripts/models/vehicles';

const file = (name: string) => new Uint8Array(readFileSync(new URL(`../public/models/${name}.glb`, import.meta.url)));

type Gltf = {
  asset: { version: string };
  materials: { pbrMetallicRoughness: { baseColorFactor: number[] } }[];
  accessors: { componentType: number; count: number; type: string; min?: number[]; max?: number[]; bufferView: number }[];
  bufferViews: { byteOffset: number; byteLength: number }[];
  meshes: { primitives: { attributes: Record<string, number>; indices: number; material: number }[] }[];
  buffers: { byteLength: number }[];
};

function parse(bytes: Uint8Array): { json: Gltf; bin: DataView } {
  const dv = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  expect(dv.getUint32(0, true)).toBe(0x46546c67); // glTF
  expect(dv.getUint32(4, true)).toBe(2);
  expect(dv.getUint32(8, true)).toBe(bytes.length);
  const jsonLen = dv.getUint32(12, true);
  expect(dv.getUint32(16, true)).toBe(0x4e4f534a);
  const json = JSON.parse(new TextDecoder().decode(bytes.subarray(20, 20 + jsonLen))) as Gltf;
  const b = 20 + jsonLen;
  expect(dv.getUint32(b + 4, true)).toBe(0x004e4942);
  return { json, bin: new DataView(bytes.buffer, bytes.byteOffset + b + 8, dv.getUint32(b, true)) };
}

/** Triangle count and bounding box over every primitive. */
function stats(name: string) {
  const { json, bin } = parse(file(name));
  expect(json.asset.version).toBe('2.0');
  expect(json.buffers[0]!.byteLength).toBe(bin.byteLength);
  let triangles = 0;
  const min = [Infinity, Infinity, Infinity];
  const max = [-Infinity, -Infinity, -Infinity];
  for (const p of json.meshes[0]!.primitives) {
    const pos = json.accessors[p.attributes.POSITION!]!;
    const idx = json.accessors[p.indices]!;
    expect(json.accessors[p.attributes.NORMAL!]!.count).toBe(pos.count);
    expect(p.material).toBeLessThan(json.materials.length);
    triangles += idx.count / 3;
    const view = json.bufferViews[pos.bufferView]!;
    for (let i = 0; i < pos.count * 3; i++) {
      const v = bin.getFloat32(view.byteOffset + 4 * i, true);
      expect(Number.isFinite(v)).toBe(true);
      min[i % 3] = Math.min(min[i % 3]!, v);
      max[i % 3] = Math.max(max[i % 3]!, v);
    }
    // Indices stay inside the vertex buffer.
    const iv = json.bufferViews[idx.bufferView]!;
    for (let i = 0; i < idx.count; i++) expect(bin.getUint16(iv.byteOffset + 2 * i, true)).toBeLessThan(pos.count);
  }
  return { triangles, min, max };
}

describe('vehicle models', () => {
  it('has a model for every name the web app asks for, and no others', () => {
    expect(Object.keys(MODELS).sort()).toEqual([...MODEL_NAMES].sort());
  });

  for (const name of MODEL_NAMES) {
    it(`${name}.glb is a valid, low-poly, unit-normalised glTF`, () => {
      const { triangles, min, max } = stats(name);
      // Thousands are drawn at once: keep each under a few hundred triangles.
      expect(triangles).toBeGreaterThan(20);
      expect(triangles).toBeLessThanOrEqual(400);
      // Beam across x and length along z fill [-0.5, 0.5]; height is in units of length, above 0.
      expect(min[0]).toBeGreaterThanOrEqual(-0.5 - 1e-4);
      expect(max[0]).toBeLessThanOrEqual(0.5 + 1e-4);
      expect(min[2]).toBeGreaterThanOrEqual(-0.5 - 1e-4);
      expect(max[2]).toBeLessThanOrEqual(0.5 + 1e-4);
      expect(max[0]! - min[0]!).toBeGreaterThan(0.6);
      expect(max[2]! - min[2]!).toBeGreaterThan(0.9);
      expect(min[1]).toBeGreaterThanOrEqual(-1e-6);
      expect(max[1]).toBeGreaterThan(0);
    });

    it(`${name}.glb matches the generator (run npm run models after editing scripts/)`, () => {
      expect(Buffer.from(file(name)).equals(Buffer.from(buildModel(name as ModelName)))).toBe(true);
    });
  }

  it('points the front at -z (glTF forward): the bus windscreen is at the front', () => {
    // The bus has a windscreen (dark) only at its front: the darkest-material vertices
    // reaching the length extreme must be on the -z side.
    const { json, bin } = parse(file('bus'));
    const dark = json.materials.findIndex((m) => m.pbrMetallicRoughness.baseColorFactor[0]! < 0.1 && m.pbrMetallicRoughness.baseColorFactor[2]! < 0.2);
    const p = json.meshes[0]!.primitives.find((q) => q.material === dark)!;
    const acc = json.accessors[p.attributes.POSITION!]!;
    const view = json.bufferViews[acc.bufferView]!;
    let minZ = Infinity;
    for (let i = 0; i < acc.count; i++) minZ = Math.min(minZ, bin.getFloat32(view.byteOffset + 12 * i + 8, true));
    expect(minZ).toBeLessThan(-0.49);
  });
});
