// A tiny low-poly mesh builder and GLB writer, enough for the vehicle models (no dependencies).
// Authoring space: x to the right, y up, l along the vehicle (+l = front), in metres of the
// real vehicle. `finish` divides by the reference size, so every model comes out normalised:
// x in [-0.5, 0.5] across the beam (or wingspan), z in [-0.5, 0.5] along the length (the front
// at -z, glTF's forward), y up from 0 in units of the length. A layer then scales a model by
// [width, length, length] metres to draw the real vehicle.

export type Vec = [number, number, number];

export type Material = { color: [number, number, number]; metallic?: number; roughness?: number };

type Prim = { positions: number[]; normals: number[]; indices: number[] };

const sub = (a: Vec, b: Vec): Vec => [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
const cross = (a: Vec, b: Vec): Vec => [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
const dot = (a: Vec, b: Vec) => a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
const norm = (a: Vec): Vec => {
  const n = Math.hypot(...a) || 1;
  return [a[0] / n, a[1] / n, a[2] / n];
};

export class MeshBuilder {
  readonly materials: Material[] = [];
  private prims = new Map<number, Prim>();

  constructor(materials: Record<string, Material>) {
    this.names = Object.keys(materials);
    for (const k of this.names) this.materials.push(materials[k]!);
  }
  private names: string[];

  private prim(material: string): Prim {
    const i = this.names.indexOf(material);
    if (i < 0) throw new Error(`unknown material ${material}`);
    let p = this.prims.get(i);
    if (!p) this.prims.set(i, (p = { positions: [], normals: [], indices: [] }));
    return p;
  }

  /** One flat-shaded triangle of a convex solid centred on `centre`, wound to face away from it. */
  private tri(p: Prim, a: Vec, b: Vec, c: Vec, centre: Vec): void {
    let n = cross(sub(b, a), sub(c, a));
    if (Math.hypot(...n) < 1e-9) return;
    const mid: Vec = [(a[0] + b[0] + c[0]) / 3, (a[1] + b[1] + c[1]) / 3, (a[2] + b[2] + c[2]) / 3];
    if (dot(n, sub(mid, centre)) < 0) {
      [b, c] = [c, b];
      n = cross(sub(b, a), sub(c, a));
    }
    const nn = norm(n);
    const base = p.positions.length / 3;
    for (const v of [a, b, c]) {
      p.positions.push(v[0], v[1], v[2]);
      p.normals.push(nn[0], nn[1], nn[2]);
    }
    p.indices.push(base, base + 1, base + 2);
  }

  /** Authoring (x, y, l) → glTF (x, y, -l). */
  private static g = (x: number, y: number, l: number): Vec => [x, y, -l];

  /** Axis-aligned box from min/max corners. */
  box(material: string, [x0, x1]: [number, number], [y0, y1]: [number, number], [l0, l1]: [number, number]): this {
    return this.extrude(material, 'xl', [[x0, l0], [x1, l0], [x1, l1], [x0, l1]], y0, y1);
  }

  /**
   * A convex polygon extruded between c0 and c1 along the axis that is not in `plane`:
   * 'xl' extrudes along y (plan view), 'ly' along x (side view), 'xy' along l (front view).
   */
  extrude(material: string, plane: 'xl' | 'ly' | 'xy', poly: [number, number][], c0: number, c1: number): this {
    const at = (pt: [number, number], c: number): Vec => {
      switch (plane) {
        case 'xl':
          return MeshBuilder.g(pt[0], c, pt[1]);
        case 'ly':
          return MeshBuilder.g(c, pt[1], pt[0]);
        case 'xy':
          return MeshBuilder.g(pt[0], pt[1], c);
      }
    };
    const p = this.prim(material);
    const lo = poly.map((pt) => at(pt, c0));
    const hi = poly.map((pt) => at(pt, c1));
    const all = [...lo, ...hi];
    const centre: Vec = [0, 1, 2].map((k) => all.reduce((s, v) => s + v[k]!, 0) / all.length) as Vec;
    const n = poly.length;
    for (let i = 1; i < n - 1; i++) {
      this.tri(p, lo[0]!, lo[i]!, lo[i + 1]!, centre);
      this.tri(p, hi[0]!, hi[i]!, hi[i + 1]!, centre);
    }
    for (let i = 0; i < n; i++) {
      const j = (i + 1) % n;
      this.tri(p, lo[i]!, lo[j]!, hi[j]!, centre);
      this.tri(p, lo[i]!, hi[j]!, hi[i]!, centre);
    }
    return this;
  }

  /** Cylinder (or cone/frustum with r1 ≠ r0) along an axis from c0 to c1, centred at (a, b) on the others. */
  cylinder(material: string, axis: 'x' | 'y' | 'l', centre: [number, number], r0: number, r1: number, c0: number, c1: number, segments = 8): this {
    const at = (c: number, ang: number, r: number): Vec => {
      const u = centre[0] + Math.cos(ang) * r;
      const v = centre[1] + Math.sin(ang) * r;
      switch (axis) {
        case 'x':
          return MeshBuilder.g(c, u, v); // u = y, v = l
        case 'y':
          return MeshBuilder.g(u, c, v); // u = x, v = l
        case 'l':
          return MeshBuilder.g(u, v, c); // u = x, v = y
      }
    };
    const p = this.prim(material);
    const a0 = (c: number, r: number) => Array.from({ length: segments }, (_, i) => at(c, (2 * Math.PI * i) / segments, r));
    const lo = a0(c0, r0);
    const hi = a0(c1, r1);
    const mid = (c: number): Vec => at(c, 0, 0);
    const centroid: Vec = [0, 1, 2].map((k) => (mid(c0)[k]! + mid(c1)[k]!) / 2) as Vec;
    for (let i = 0; i < segments; i++) {
      const j = (i + 1) % segments;
      this.tri(p, lo[i]!, lo[j]!, hi[j]!, centroid);
      this.tri(p, lo[i]!, hi[j]!, hi[i]!, centroid);
      if (r0 > 0) this.tri(p, mid(c0), lo[i]!, lo[j]!, centroid);
      if (r1 > 0) this.tri(p, mid(c1), hi[i]!, hi[j]!, centroid);
    }
    return this;
  }

  triangleCount(): number {
    let n = 0;
    for (const p of this.prims.values()) n += p.indices.length / 3;
    return n;
  }

  /** Normalise by the reference size (see the file header) and write a GLB. */
  finish(length: number, width: number): Uint8Array {
    const prims = [...this.prims.entries()].sort((a, b) => a[0] - b[0]);
    const sx = 1 / width;
    const sy = 1 / length;
    const sz = 1 / length;
    const bin: number[][] = [];
    const accessors: object[] = [];
    const views: object[] = [];
    const primitives: object[] = [];
    let offset = 0;
    const push = (data: ArrayBufferView, target: number): number => {
      const bytes = new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
      views.push({ buffer: 0, byteOffset: offset, byteLength: bytes.length, target });
      bin.push(Array.from(bytes));
      const pad = (4 - (bytes.length % 4)) % 4;
      if (pad) bin.push(new Array<number>(pad).fill(0));
      offset += bytes.length + pad;
      return views.length - 1;
    };
    for (const [mi, p] of prims) {
      const pos = new Float32Array(p.positions.length);
      const nrm = new Float32Array(p.normals.length);
      const min = [Infinity, Infinity, Infinity];
      const max = [-Infinity, -Infinity, -Infinity];
      for (let i = 0; i < pos.length; i += 3) {
        const v = [p.positions[i]! * sx, p.positions[i + 1]! * sy, p.positions[i + 2]! * sz];
        // Normals of a non-uniformly scaled model: inverse-transpose, then renormalise.
        const nv = norm([p.normals[i]! / sx, p.normals[i + 1]! / sy, p.normals[i + 2]! / sz]);
        for (let k = 0; k < 3; k++) {
          pos[i + k] = v[k]!;
          nrm[i + k] = nv[k]!;
          min[k] = Math.min(min[k]!, v[k]!);
          max[k] = Math.max(max[k]!, v[k]!);
        }
      }
      const idx = new Uint16Array(p.indices);
      const vPos = push(pos, 34962);
      const vNrm = push(nrm, 34962);
      const vIdx = push(idx, 34963);
      accessors.push({ bufferView: vPos, componentType: 5126, count: pos.length / 3, type: 'VEC3', min, max });
      accessors.push({ bufferView: vNrm, componentType: 5126, count: nrm.length / 3, type: 'VEC3' });
      accessors.push({ bufferView: vIdx, componentType: 5123, count: idx.length, type: 'SCALAR' });
      const a = accessors.length - 3;
      primitives.push({ attributes: { POSITION: a, NORMAL: a + 1 }, indices: a + 2, material: mi, mode: 4 });
    }
    const json = {
      asset: { version: '2.0', generator: 's2db web/scripts/gen-models.ts' },
      scene: 0,
      scenes: [{ nodes: [0] }],
      nodes: [{ mesh: 0, name: 'vehicle' }],
      meshes: [{ primitives }],
      materials: this.materials.map((m, i) => ({
        name: this.names[i],
        pbrMetallicRoughness: { baseColorFactor: [...m.color, 1], metallicFactor: m.metallic ?? 0, roughnessFactor: m.roughness ?? 0.85 },
      })),
      accessors,
      bufferViews: views,
      buffers: [{ byteLength: offset }],
    };
    return glb(json, Uint8Array.from(bin.flat()));
  }
}

/** GLB container: 12-byte header, a JSON chunk (space padded) and a BIN chunk. */
export function glb(json: object, bin: Uint8Array): Uint8Array {
  const jsonBytes = new TextEncoder().encode(JSON.stringify(json));
  const jsonPad = (4 - (jsonBytes.length % 4)) % 4;
  const jsonLen = jsonBytes.length + jsonPad;
  const total = 12 + 8 + jsonLen + 8 + bin.length;
  const out = new Uint8Array(total);
  const dv = new DataView(out.buffer);
  dv.setUint32(0, 0x46546c67, true); // 'glTF'
  dv.setUint32(4, 2, true);
  dv.setUint32(8, total, true);
  dv.setUint32(12, jsonLen, true);
  dv.setUint32(16, 0x4e4f534a, true); // 'JSON'
  out.set(jsonBytes, 20);
  out.fill(0x20, 20 + jsonBytes.length, 20 + jsonLen);
  const b = 20 + jsonLen;
  dv.setUint32(b, bin.length, true);
  dv.setUint32(b + 4, 0x004e4942, true); // 'BIN\0'
  out.set(bin, b + 8);
  return out;
}
