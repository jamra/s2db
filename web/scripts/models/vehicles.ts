// The vehicle models, as boxes, prisms and cylinders in metres of a real reference vehicle
// (the same ones as src/icons/variants.ts, see docs/vehicle-icons.md). Low-poly on purpose:
// thousands are drawn at once, and the user asked for simple models. Body panels are white so a
// per-instance colour can tint them (yellow cab, livery); glass and wheels are dark and stay dark.
import { MeshBuilder, type Material } from './builder.ts';

const WHITE: Material = { color: [0.94, 0.94, 0.93] };
const DARK: Material = { color: [0.07, 0.08, 0.1], roughness: 0.5 };
const GREY: Material = { color: [0.55, 0.57, 0.6] };

export type ModelSpec = {
  /** Reference vehicle size in metres: what the unit model is stretched to by the layer. */
  length: number;
  width: number;
  build: () => MeshBuilder;
};


function taxi(): MeshBuilder {
  const m = new MeshBuilder({ body: WHITE, dark: DARK, accent: GREY });
  m.box('body', [-1, 1], [0.35, 0.95], [-2.7, 2.7]); // lower body
  m.box('body', [-0.85, 0.85], [0.95, 1.5], [-1.4, 0.9]); // cabin
  m.box('dark', [-0.87, 0.87], [1.02, 1.42], [-1.3, 0.8]); // glass band
  m.box('body', [-0.8, 0.8], [1.42, 1.5], [-1.35, 0.85]); // roof
  m.box('accent', [-0.3, 0.3], [1.5, 1.62], [-0.3, 0.3]); // roof light
  for (const sx of [-1, 1]) for (const l of [-1.65, 1.65]) m.cylinder('dark', 'x', [0.33, l], 0.33, 0.33, sx * 0.78 - 0.11, sx * 0.78 + 0.11);
  return m;
}

function bus(): MeshBuilder {
  const m = new MeshBuilder({ body: WHITE, dark: DARK, accent: { color: [0.0, 0.25, 0.62] }, roof: GREY });
  m.box('body', [-1.28, 1.28], [0.4, 3.1], [-6.25, 6.2]);
  m.box('dark', [-1.3, 1.3], [1.55, 2.65], [-5.9, 5.6]); // side windows
  m.box('dark', [-1.2, 1.2], [1.2, 2.7], [6.2, 6.25]); // windscreen
  m.box('accent', [-1.3, 1.3], [0.95, 1.3], [-6.2, 6.15]); // livery stripe
  m.box('roof', [-0.9, 0.9], [3.1, 3.3], [-3, 2]); // roof unit
  for (const sx of [-1, 1]) for (const l of [-4.2, 3.6]) m.cylinder('dark', 'x', [0.5, l], 0.5, 0.5, sx * 1.15 - 0.15, sx * 1.15 + 0.15);
  return m;
}

function busArtic(): MeshBuilder {
  const m = new MeshBuilder({ body: WHITE, dark: DARK, accent: { color: [0.0, 0.25, 0.62] }, roof: GREY });
  const seg = (l0: number, l1: number, windscreen: boolean) => {
    m.box('body', [-1.28, 1.28], [0.4, 3.1], [l0, l1]);
    m.box('dark', [-1.3, 1.3], [1.55, 2.65], [l0 + 0.4, l1 - 0.4]);
    m.box('accent', [-1.3, 1.3], [0.95, 1.3], [l0 + 0.05, l1 - 0.05]);
    m.box('roof', [-0.9, 0.9], [3.1, 3.3], [l0 + 1.5, l1 - 1.5]);
    if (windscreen) m.box('dark', [-1.2, 1.2], [1.2, 2.7], [l1, l1 + 0.05]);
  };
  seg(0.5, 9.1, true); // front
  seg(-9.15, -0.5, false); // rear
  m.box('dark', [-1.1, 1.1], [0.6, 2.9], [-0.5, 0.5]); // bellows
  for (const sx of [-1, 1]) for (const l of [6.4, -2.2, -6.9]) m.cylinder('dark', 'x', [0.5, l], 0.5, 0.5, sx * 1.15 - 0.15, sx * 1.15 + 0.15);
  return m;
}

/** Pointed-bow hull plan: beam b (full width), from stern l0 to bow tip l1, bow starting at lb. */
const hull = (b: number, l0: number, lb: number, l1: number): [number, number][] => [
  [-b / 2, l0],
  [b / 2, l0],
  [b / 2, lb],
  [b / 4, (lb + l1) / 2 + (l1 - lb) * 0.25],
  [0, l1],
  [-b / 4, (lb + l1) / 2 + (l1 - lb) * 0.25],
  [-b / 2, lb],
];

function cargo(): MeshBuilder {
  const m = new MeshBuilder({
    body: WHITE,
    dark: DARK,
    hull: { color: [0.45, 0.12, 0.1] },
    boxA: { color: [0.15, 0.32, 0.6] },
    boxB: { color: [0.85, 0.45, 0.12] },
    boxC: { color: [0.55, 0.58, 0.6] },
  });
  m.extrude('hull', 'xl', hull(48, -150, 85, 150), 0, 16);
  m.box('body', [-14, 14], [16, 52], [-140, -112]); // bridge
  m.box('dark', [-14.2, 14.2], [44, 49], [-125, -118]); // bridge windows
  const mats = ['boxA', 'boxB', 'boxC'];
  for (let i = 0; i < 6; i++) m.box(mats[i % 3]!, [-20, 20], [16, 16 + 12 + (i % 2) * 6], [-100 + i * 31, -100 + i * 31 + 27]);
  return m;
}

function tanker(): MeshBuilder {
  const m = new MeshBuilder({ body: WHITE, dark: DARK, hull: { color: [0.12, 0.17, 0.27] }, deck: { color: [0.55, 0.15, 0.12] }, pipe: GREY });
  m.extrude('hull', 'xl', hull(32, -91, 55, 91), 0, 11);
  m.extrude('deck', 'xl', hull(30, -60, 55, 87).map(([x, l]) => [x * 0.95, l] as [number, number]), 11, 12.2);
  m.box('body', [-10, 10], [11, 36], [-88, -64]);
  m.box('dark', [-10.2, 10.2], [30, 34], [-78, -70]);
  m.box('pipe', [-0.6, 0.6], [12.2, 13.6], [-55, 55]); // manifold
  return m;
}

function ferry(): MeshBuilder {
  const m = new MeshBuilder({ body: WHITE, dark: DARK, hull: { color: [0.2, 0.22, 0.26] }, accent: { color: [0.95, 0.5, 0.1] } });
  // Double-ended hull.
  m.extrude('hull', 'xl', [[-4.25, -13], [4.25, -13], [4.25, 9], [0, 13], [-4.25, 9]], 0, 2.2);
  m.box('body', [-3.6, 3.6], [2.2, 4.6], [-10.5, 8]); // main deck cabin
  m.box('dark', [-3.65, 3.65], [3.0, 4.0], [-10, 7.5]); // windows
  m.box('body', [-3, 3], [4.6, 6.2], [-6, 4.5]); // upper cabin
  m.box('dark', [-3.05, 3.05], [5.0, 5.8], [-5.5, 4.2]);
  m.box('accent', [-2.8, 2.8], [6.2, 6.4], [-5.6, 4.1]); // roof stripe
  m.box('accent', [-3.62, 3.62], [2.25, 2.8], [-10.5, 8]); // livery band
  return m;
}

function boat(): MeshBuilder {
  const m = new MeshBuilder({ body: WHITE, dark: DARK, hull: { color: [0.18, 0.2, 0.24] }, accent: { color: [0.8, 0.2, 0.15] } });
  m.extrude('hull', 'xl', hull(6, -10, 4, 10), 0, 1.6);
  m.box('body', [-2.4, 2.4], [1.6, 3.8], [-6, 1.5]); // wheelhouse
  m.box('dark', [-2.45, 2.45], [2.4, 3.4], [-5, 1.2]);
  m.box('accent', [-1, 1], [3.8, 5.2], [-5, -3]); // stack
  return m;
}

/** Wing planform (right half, x ≥ 0): leading root, leading tip, trailing tip, trailing root. */
function wings(m: MeshBuilder, mat: string, y0: number, y1: number, plan: [number, number][]): void {
  for (const s of [1, -1]) m.extrude(mat, 'xl', plan.map(([x, l]) => [s * x, l] as [number, number]).reverse(), y0, y1);
}

function jet(): MeshBuilder {
  const m = new MeshBuilder({ body: WHITE, dark: DARK, accent: GREY });
  const y = 3.6;
  m.cylinder('body', 'l', [0, y], 2, 2, -12, 13.5, 10); // fuselage
  m.cylinder('body', 'l', [0, y], 2, 0.5, 13.5, 18.8, 10); // nose
  m.cylinder('body', 'l', [0, y], 2, 0.4, -12, -18.8, 10); // tail cone
  m.box('dark', [-1.4, 1.4], [y + 0.7, y + 1.2], [14.4, 15.6]); // cockpit
  wings(m, 'body', y - 1.2, y - 0.95, [[1.8, 4], [17.9, -4.5], [17.9, -7], [1.8, -7.5]]);
  wings(m, 'body', y + 0.1, y + 0.3, [[0.6, -13.5], [6.5, -17.3], [6.5, -18.7], [0.6, -18.2]]); // tailplane
  m.extrude('body', 'ly', [[-12, y + 1.5], [-17.3, y + 7], [-18.7, y + 7], [-18.2, y + 1.5]], -0.2, 0.2); // fin
  for (const sx of [-1, 1]) m.cylinder('dark', 'l', [sx * 6, y - 2.2], 1.1, 1.1, 0.5, 4.5, 8); // engines
  return m;
}

function prop(): MeshBuilder {
  const m = new MeshBuilder({ body: WHITE, dark: DARK, accent: { color: [0.75, 0.15, 0.12] } });
  const y = 1.9;
  m.cylinder('body', 'l', [0, y], 0.75, 0.75, -2, 2.6, 8);
  m.cylinder('body', 'l', [0, y], 0.75, 0.35, 2.6, 3.8, 8); // cowling
  m.cylinder('body', 'l', [0, y], 0.75, 0.15, -2, -4.1, 8); // tail cone
  m.box('dark', [-0.78, 0.78], [y + 0.1, y + 0.7], [0.3, 1.6]); // windows
  m.box('body', [-5.5, 5.5], [y + 0.75, y + 0.9], [-0.6, 1.0]); // high wing
  m.box('accent', [-5.5, 5.5], [y + 0.78, y + 0.92], [-0.62, -0.5]);
  wings(m, 'body', y + 0.1, y + 0.18, [[0.2, -2.7], [2.2, -3.5], [2.2, -4.1], [0.2, -4.1]]);
  m.extrude('body', 'ly', [[-2.5, y + 0.3], [-3.5, y + 1.6], [-4.1, y + 1.6], [-4.0, y + 0.3]], -0.08, 0.08);
  m.cylinder('dark', 'l', [0, y], 1.05, 1.05, 3.8, 3.85, 8); // propeller disc
  for (const sx of [-1, 1]) m.cylinder('dark', 'x', [0.2, 0.9], 0.2, 0.2, sx * 0.9 - 0.05, sx * 0.9 + 0.05); // wheels
  return m;
}

function heli(): MeshBuilder {
  const m = new MeshBuilder({ body: WHITE, dark: DARK, accent: { color: [0.8, 0.15, 0.1] } });
  const y = 1.4;
  m.box('body', [-0.65, 0.65], [y - 0.7, y + 0.8], [-1.6, 1.4]); // cabin
  m.box('dark', [-0.67, 0.67], [y, y + 0.7], [0.2, 1.3]); // windscreen
  m.cylinder('body', 'l', [0, y + 0.3], 0.25, 0.12, -1.6, -6.3, 6); // tail boom
  m.extrude('body', 'ly', [[-5.6, y + 0.1], [-6.1, y + 1.3], [-6.3, y + 1.3], [-6.2, y + 0.1]], -0.05, 0.05);
  m.cylinder('body', 'y', [0, -0.2], 0.2, 0.2, y + 0.8, y + 1.1, 6); // mast
  m.cylinder('dark', 'y', [0, -0.2], 5.35, 5.35, y + 1.1, y + 1.14, 12); // main rotor disc
  for (const sx of [-1, 1]) m.box('accent', [sx * 0.6 - 0.05, sx * 0.6 + 0.05], [0, 0.1], [-1.2, 1.3]); // skids
  return m;
}

export const MODELS = {
  taxi: { length: 5.4, width: 2.0, build: taxi },
  bus: { length: 12.5, width: 2.6, build: bus },
  bus_artic: { length: 18.3, width: 2.6, build: busArtic },
  cargo: { length: 300, width: 48, build: cargo },
  tanker: { length: 183, width: 32, build: tanker },
  ferry: { length: 26, width: 8.5, build: ferry },
  boat: { length: 20, width: 6, build: boat },
  jet: { length: 37.6, width: 35.8, build: jet },
  prop: { length: 8.3, width: 11, build: prop },
  heli: { length: 12.7, width: 10.7, build: heli },
} satisfies Record<string, ModelSpec>;

export type ModelName = keyof typeof MODELS;

export function buildModel(name: ModelName): Uint8Array {
  const spec: ModelSpec = MODELS[name];
  return spec.build().finish(spec.length, spec.width);
}

