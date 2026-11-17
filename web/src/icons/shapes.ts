// Top-down drawings of every icon variant, as SVG path data. Vehicles are drawn in metres
// around their centre with the nose / bow pointing up (−y), so a heading rotates them about
// the reported position; markers are drawn in a 64-unit square. Pure data: the atlas
// (./atlas.ts) rasterises it with Path2D, and `toSvg` renders it for docs and tests.
// Proportions and colours come from docs/vehicle-icons.md; nothing is traced from photos.
import { VEHICLES, type MarkerVariant, type Variant, type VehicleVariant } from './variants';

export type Shape = { d: string; fill?: string; stroke?: string; sw?: number; opacity?: number };
/** `x0`/`y0`: top-left of the drawing's box (vehicles are centred on 0, markers start at 0). */
export type Drawing = { width: number; height: number; x0: number; y0: number; shapes: Shape[] };

// --- path helpers (all coordinates in drawing units) --------------------------------------

function centred(width: number, height: number, shapes: Shape[]): Drawing {
  return { width, height, x0: -width / 2, y0: -height / 2, shapes };
}

const f = (n: number) => +n.toFixed(3);

/** Rounded rectangle with per-corner radii [top-left, top-right, bottom-right, bottom-left]. */
export function rr(x: number, y: number, w: number, h: number, r: number | [number, number, number, number]): string {
  const [tl, tr, br, bl] = (typeof r === 'number' ? [r, r, r, r] : r).map((v) => Math.min(v, w / 2, h / 2)) as [number, number, number, number];
  return [
    `M${f(x + tl)} ${f(y)}`,
    `H${f(x + w - tr)}`,
    tr ? `A${f(tr)} ${f(tr)} 0 0 1 ${f(x + w)} ${f(y + tr)}` : '',
    `V${f(y + h - br)}`,
    br ? `A${f(br)} ${f(br)} 0 0 1 ${f(x + w - br)} ${f(y + h)}` : '',
    `H${f(x + bl)}`,
    bl ? `A${f(bl)} ${f(bl)} 0 0 1 ${f(x)} ${f(y + h - bl)}` : '',
    `V${f(y + tl)}`,
    tl ? `A${f(tl)} ${f(tl)} 0 0 1 ${f(x + tl)} ${f(y)}` : '',
    'Z',
  ].join('');
}

export function poly(pts: [number, number][]): string {
  return pts.map(([x, y], i) => `${i ? 'L' : 'M'}${f(x)} ${f(y)}`).join('') + 'Z';
}

export function circle(cx: number, cy: number, r: number): string {
  return `M${f(cx - r)} ${f(cy)}A${f(r)} ${f(r)} 0 1 0 ${f(cx + r)} ${f(cy)}A${f(r)} ${f(r)} 0 1 0 ${f(cx - r)} ${f(cy)}Z`;
}

export function ellipse(cx: number, cy: number, rx: number, ry: number): string {
  return `M${f(cx - rx)} ${f(cy)}A${f(rx)} ${f(ry)} 0 1 0 ${f(cx + rx)} ${f(cy)}A${f(rx)} ${f(ry)} 0 1 0 ${f(cx - rx)} ${f(cy)}Z`;
}

/** Mirror a right-hand (+x) polygon to the left and return both. */
function mirrored(pts: [number, number][]): string {
  return poly(pts) + poly(pts.map(([x, y]) => [-x, y] as [number, number]).reverse());
}

/** Pie slice of a circle from 12 o'clock, clockwise, `t` in [0, 1]. */
function pie(cx: number, cy: number, r: number, t: number): string {
  if (t >= 1) return circle(cx, cy, r);
  if (t <= 0) return '';
  const a = t * 2 * Math.PI;
  const x = cx + r * Math.sin(a);
  const y = cy - r * Math.cos(a);
  return `M${f(cx)} ${f(cy)}L${f(cx)} ${f(cy - r)}A${f(r)} ${f(r)} 0 ${t > 0.5 ? 1 : 0} 1 ${f(x)} ${f(y)}Z`;
}

/** Deterministic pseudo-random sequence (container colours). */
function seeded(seed: number): () => number {
  let s = seed >>> 0;
  return () => {
    s = (Math.imul(s, 1664525) + 1013904223) >>> 0;
    return s / 4294967296;
  };
}

// --- colours (docs/vehicle-icons.md) -------------------------------------------------------

export const COLORS = {
  mtaNavy: '#1b2f6b',
  mtaLightBlue: '#4fa3d9',
  mtaYellow: '#f5c400',
  sbsBlue: '#2bb0d6',
  busRoof: '#e8eaec',
  busRoofKit: '#cdd2d7',
  glass: '#1d2833',
  outline: '#2b2f33',
  taxiYellow: '#f7b731',
  siFerryOrange: '#f26b21',
  nycFerryNavy: '#1e3a6e',
  nycFerryTeal: '#3fb3d9',
  citiBlue: '#015cab',
  citiLight: '#add5f5',
  aluminium: '#c9ced4',
  fuselage: '#f6f7f8',
};

// --- buses ---------------------------------------------------------------------------------

type Livery = { front: string; band: string; wave?: [string, string]; rear: string };

const LIVERY_LOCAL: Livery = { front: COLORS.mtaNavy, band: COLORS.mtaNavy, wave: [COLORS.mtaLightBlue, COLORS.mtaYellow], rear: COLORS.mtaYellow };
const LIVERY_SBS: Livery = { front: COLORS.mtaNavy, band: COLORS.sbsBlue, wave: ['#ffffff', COLORS.mtaYellow], rear: COLORS.mtaYellow };
const LIVERY_COACH: Livery = { front: COLORS.mtaNavy, band: COLORS.mtaNavy, wave: [COLORS.sbsBlue, COLORS.mtaYellow], rear: COLORS.mtaNavy };

/**
 * A transit bus from above: white roof with its equipment pods, and the livery's side colour
 * as a band along each edge (a slightly oblique cue: in pure plan view the sides would not
 * show, and the livery is what makes an MTA bus recognisable). `joint` = distance of an
 * articulation joint's centre from the front.
 */
function bus(variant: VehicleVariant, livery: Livery, opts: { joint?: number; coach?: boolean } = {}): Drawing {
  const { length: L, width: W } = VEHICLES[variant];
  const y0 = -L / 2;
  const x0 = -W / 2;
  const band = 0.34; // exaggerated so the livery reads at small sizes
  const s: Shape[] = [];
  const sections: [number, number][] = opts.joint === undefined ? [[0, L]] : [[0, opts.joint - 0.5], [opts.joint + 0.5, L]];
  // Mirrors (front corners).
  s.push({ d: rr(x0 - 0.3, y0 + 0.35, 0.34, 0.14, 0.05) + rr(-x0 - 0.04, y0 + 0.35, 0.34, 0.14, 0.05), fill: COLORS.outline });
  if (opts.joint !== undefined) {
    // Articulation joint: pleated rubber bellows over the turntable.
    const j = opts.joint;
    s.push({ d: rr(x0 + 0.08, y0 + j - 0.62, W - 0.16, 1.24, 0.2), fill: '#3c3f43', stroke: COLORS.outline, sw: 0.05 });
    for (let k = -0.45; k <= 0.46; k += 0.15) s.push({ d: rr(x0 + 0.15, y0 + j + k - 0.025, W - 0.3, 0.05, 0), fill: '#6b7076' });
  }
  sections.forEach(([a, b], i) => {
    const first = i === 0;
    const last = i === sections.length - 1;
    const r: [number, number, number, number] = [first ? 0.45 : 0.12, first ? 0.45 : 0.12, last ? 0.3 : 0.12, last ? 0.3 : 0.12];
    // Body in the band colour; the roof is inset so a band of it shows along both sides.
    s.push({ d: rr(x0, y0 + a, W, b - a, r), fill: livery.band, stroke: COLORS.outline, sw: 0.06 });
    if (livery.wave && last) {
      // The 2016 livery's light-blue and yellow wave sweeps along the rear of each side.
      const wa = y0 + a + (b - a) * 0.45;
      const wb = y0 + b - (last ? 0.7 : 0.1);
      const mid = wa + (wb - wa) * 0.55;
      s.push({ d: rr(x0, wa, band, wb - wa, 0) + rr(-x0 - band, wa, band, wb - wa, 0), fill: livery.wave[0] });
      s.push({ d: rr(x0, mid, band, wb - mid, 0) + rr(-x0 - band, mid, band, wb - mid, 0), fill: livery.wave[1] });
    }
    if (first) {
      // Front cap with the wrap-around windshield.
      s.push({ d: rr(x0, y0, W, 0.75, [0.45, 0.45, 0, 0]), fill: livery.front });
      s.push({ d: rr(x0 + 0.14, y0 + 0.06, W - 0.28, opts.coach ? 0.85 : 0.6, [0.35, 0.35, 0.08, 0.08]), fill: COLORS.glass });
      s.push({ d: rr(x0 + 0.5, y0 + 0.14, 0.7, 0.07, 0.03), fill: '#ffffff', opacity: 0.35 });
    }
    if (last) s.push({ d: rr(x0, y0 + b - 0.6, W, 0.6, [0, 0, 0.3, 0.3]), fill: livery.rear });
    // Roof.
    const ra = y0 + a + (first ? (opts.coach ? 0.95 : 0.7) : 0.1);
    const rb = y0 + b - (last ? 0.6 : 0.1);
    s.push({ d: rr(x0 + band, ra, W - 2 * band, rb - ra, 0.18), fill: opts.coach ? '#f2f3f4' : COLORS.busRoof });
  });
  const roofX = x0 + band + 0.12;
  const roofW = W - 2 * band - 0.24;
  const kit = (y: number, h: number, fill = COLORS.busRoofKit) => s.push({ d: rr(roofX, y0 + y, roofW, h, 0.22), fill, stroke: '#a3aab1', sw: 0.04 });
  const hatch = (y: number) => s.push({ d: rr(-0.32, y0 + y, 0.64, 0.64, 0.08), fill: '#bfc5cb', stroke: '#a3aab1', sw: 0.03 });
  const grille = (y: number, h: number) => {
    for (let k = 0.35; k < h - 0.2; k += 0.3) s.push({ d: rr(roofX + 0.18, y0 + y + k, roofW - 0.36, 0.06, 0), fill: '#9aa1a8' });
  };
  if (opts.coach) {
    // Coach: smooth roof, two escape hatches, small HVAC fairing over the rear engine.
    hatch(3.2);
    hatch(8.2);
    kit(L - 3.1, 2.2, '#dfe2e5');
    grille(L - 3.1, 2.2);
  } else if (opts.joint !== undefined) {
    // Articulated: battery / electrics fairing and HVAC on the front section, HVAC aft.
    kit(1.6, 3.4, '#d9dde1');
    kit(5.6, 2.4);
    grille(5.6, 2.4);
    hatch(opts.joint + 1.2);
    kit(L - 3.4, 2.6);
    grille(L - 3.4, 2.6);
  } else {
    // 40 ft hybrid / electric: long battery fairing ahead, HVAC pod over the rear third.
    kit(1.7, 3.6, '#d9dde1');
    hatch(6.1);
    kit(L - 4.6, 3.0);
    grille(L - 4.6, 3.0);
  }
  return centred(W, L, s);
}

// --- cars ----------------------------------------------------------------------------------

/** Full-size sedan (Ford Crown Victoria proportions): hood, glass, roof, trunk. */
function sedan(variant: VehicleVariant, body: string, roof: string, taxi: boolean): Drawing {
  const { length: L, width: W } = VEHICLES[variant];
  const h = L / 2;
  const w = W / 2;
  const k = L / 5.4; // stations along the body scale with length
  const s: Shape[] = [
    { d: rr(-w - 0.13, -h + 1.65 * k, 0.18, 0.1, 0.04) + rr(w - 0.05, -h + 1.65 * k, 0.18, 0.1, 0.04), fill: COLORS.outline },
    { d: rr(-w, -h, W, L, [0.5, 0.5, 0.38, 0.38]), fill: body, stroke: '#4a3b10', sw: 0.04 },
    // Headlights and tail lights.
    { d: rr(-w + 0.1, -h + 0.04, 0.38, 0.12, 0.05) + rr(w - 0.48, -h + 0.04, 0.38, 0.12, 0.05), fill: '#fdf8e6' },
    { d: rr(-w + 0.08, h - 0.14, 0.42, 0.1, 0.04) + rr(w - 0.5, h - 0.14, 0.42, 0.1, 0.04), fill: '#b3261e' },
    // Hood crease, windshield, side glass, rear window.
    { d: rr(-0.03, -h + 0.25, 0.06, 1.25 * k, 0), fill: '#000000', opacity: 0.12 },
    { d: poly([[-w + 0.18, -h + 1.62 * k], [w - 0.18, -h + 1.62 * k], [w - 0.27, -h + 2.25 * k], [-w + 0.27, -h + 2.25 * k]]), fill: COLORS.glass },
    { d: rr(-w + 0.12, -h + 2.25 * k, 0.12, 1.3 * k, 0.04) + rr(w - 0.24, -h + 2.25 * k, 0.12, 1.3 * k, 0.04), fill: COLORS.glass, opacity: 0.85 },
    { d: rr(-w + 0.27, -h + 2.25 * k, W - 0.54, 1.3 * k, 0.1), fill: roof },
    { d: poly([[-w + 0.27, -h + 3.55 * k], [w - 0.27, -h + 3.55 * k], [w - 0.2, -h + 4.0 * k], [-w + 0.2, -h + 4.0 * k]]), fill: COLORS.glass },
  ];
  if (taxi) {
    // TLC roof light: a light box across the front of the roof.
    s.push({ d: rr(-0.48, -h + 2.38 * k, 0.96, 0.27, 0.06), fill: '#f8f5ea', stroke: COLORS.outline, sw: 0.035 });
    s.push({ d: rr(-0.14, -h + 2.43 * k, 0.28, 0.17, 0.03), fill: '#2b2f33' });
    // Black-and-white checks on the rear quarters (just visible over the sides).
    for (let i = 0; i < 4; i++) {
      const y = -h + 4.15 * k + i * 0.14;
      const fill = i % 2 ? '#ffffff' : '#111111';
      s.push({ d: rr(-w, y, 0.09, 0.14, 0) + rr(w - 0.09, y, 0.09, 0.14, 0), fill });
    }
  }
  return centred(W, L, s);
}

/** Airport surface vehicle: a white service van with an amber beacon. */
function serviceVan(): Drawing {
  const { length: L, width: W } = VEHICLES.air_ground;
  const h = L / 2;
  const w = W / 2;
  return centred(W, L, [
      { d: rr(-w, -h, W, L, [0.45, 0.45, 0.2, 0.2]), fill: '#f2f2ee', stroke: COLORS.outline, sw: 0.05 },
      { d: poly([[-w + 0.15, -h + 0.5], [w - 0.15, -h + 0.5], [w - 0.25, -h + 1.1], [-w + 0.25, -h + 1.1]]), fill: COLORS.glass },
      { d: rr(-w + 0.25, -h + 1.1, W - 0.5, L - 1.4, 0.15), fill: '#fbfbf8', stroke: '#c8c8c0', sw: 0.03 },
      { d: rr(-0.55, -h + 1.3, 1.1, 0.3, 0.1), fill: '#f59e0b' },
      { d: rr(-w, -h + 2.2, 0.12, L - 3, 0) + rr(w - 0.12, -h + 2.2, 0.12, L - 3, 0), fill: '#f59e0b' },
  ]);
}

// --- ships ---------------------------------------------------------------------------------

/** Container ship: pointed bow, multicolour container bays, bridge three-quarters aft. */
function containerShip(): Drawing {
  const { length: L, width: W } = VEHICLES.ship_container;
  const h = L / 2;
  const w = W / 2;
  const hull = `M${-w} ${h - 4}V${-h + 60}C${-w} ${-h + 25} ${-w * 0.45} ${-h + 4} 0 ${-h}C${w * 0.45} ${-h + 4} ${w} ${-h + 25} ${w} ${-h + 60}V${h - 4}Q${w} ${h} ${w - 4} ${h}H${-w + 4}Q${-w} ${h} ${-w} ${h - 4}Z`;
  const s: Shape[] = [
    { d: hull, fill: '#22324a', stroke: '#0e1622', sw: 0.8 },
    { d: `M${-w + 2} ${h - 5}V${-h + 62}C${-w + 2} ${-h + 28} ${-w * 0.4} ${-h + 8} 0 ${-h + 4}C${w * 0.4} ${-h + 8} ${w - 2} ${-h + 28} ${w - 2} ${-h + 62}V${h - 5}Z`, fill: '#6f7479' },
  ];
  const palette = ['#b03a2e', '#1f5fa8', '#8a8f94', '#e9e9e4', '#42b0d5', '#c46a1b', '#2f6b3a', '#7c2d4f', '#d4a017', '#3f3f46'];
  const rand = seeded(7);
  const bay = 13; // a 40 ft container plus lashing gap
  const across = 8; // colour blocks across the beam (each ~2 stacks)
  const drawBays = (from: number, to: number, taper: (y: number) => number) => {
    for (let y = from; y + bay - 1 <= to; y += bay) {
      const half = taper(y);
      const cw = (2 * half) / across;
      for (let c = 0; c < across; c++) s.push({ d: rr(-half + c * cw + 0.3, y, cw - 0.6, bay - 1.2, 0.2), fill: palette[Math.floor(rand() * palette.length)]! });
    }
  };
  // Forward bays narrow with the bow.
  drawBays(-h + 34, h - 76, (y) => Math.min(w - 3, w - 3 - Math.max(0, (-h + 75 - y) * 0.22)));
  // Bridge (full-width, with wings) and the funnel just aft of it.
  s.push({ d: rr(-w, h - 74, W, 12, 1.2), fill: '#f1f1ee', stroke: '#9a9a94', sw: 0.5 });
  s.push({ d: rr(-w + 6, h - 73, W - 12, 3, 0.8), fill: COLORS.glass, opacity: 0.85 });
  drawBays(h - 60, h - 21, () => w - 3);
  s.push({ d: rr(-4.5, h - 64, 9, 8, 1.5), fill: '#1d1d1d' });
  s.push({ d: rr(-4.5, h - 61.5, 9, 2.2, 0), fill: '#c0392b' });
  // Forecastle breakwater.
  s.push({ d: `M${-w + 4} ${-h + 34}Q0 ${-h + 26} ${w - 4} ${-h + 34}`, stroke: '#d7d7d2', sw: 1.2 });
  return centred(W, L, s);
}

/** Product tanker: rounded bow, red-brown deck with the pipe run and midships manifold. */
function tanker(): Drawing {
  const { length: L, width: W } = VEHICLES.ship_tanker;
  const h = L / 2;
  const w = W / 2;
  const s: Shape[] = [
    { d: `M${-w} ${h - 3}V${-h + 34}C${-w} ${-h + 12} ${-w * 0.5} ${-h} 0 ${-h}C${w * 0.5} ${-h} ${w} ${-h + 12} ${w} ${-h + 34}V${h - 3}Q${w} ${h} ${w - 3} ${h}H${-w + 3}Q${-w} ${h} ${-w} ${h - 3}Z`, fill: '#1e1e1e', stroke: '#0b0b0b', sw: 0.5 },
    { d: `M${-w + 1.2} ${h - 3}V${-h + 34}C${-w + 1.2} ${-h + 14} ${-w * 0.45} ${-h + 2} 0 ${-h + 2}C${w * 0.45} ${-h + 2} ${w - 1.2} ${-h + 14} ${w - 1.2} ${-h + 34}V${h - 3}Z`, fill: '#7a2e26' },
    // Centreline catwalk and pipe run.
    { d: rr(-1.4, -h + 16, 2.8, L - 50, 0.5), fill: '#c8c3b8' },
    { d: rr(-4.4, -h + 18, 0.7, L - 54, 0) + rr(3.7, -h + 18, 0.7, L - 54, 0) + rr(-6.4, -h + 20, 0.5, L - 58, 0) + rr(5.9, -h + 20, 0.5, L - 58, 0), fill: '#a9a397' },
    // Manifold across midships, with its crane.
    { d: rr(-w + 2, -6, W - 4, 5, 0.5), fill: '#c8c3b8' },
    { d: rr(-1.5, -9, 3, 11, 0.6), fill: '#e2b007' },
  ];
  for (let y = -h + 26; y < h - 46; y += 13) s.push({ d: circle(-9, y, 1.3) + circle(9, y, 1.3), fill: '#5e2420' });
  // Accommodation, bridge wings and funnel aft.
  s.push({ d: rr(-w + 1, h - 34, W - 2, 15, 1), fill: '#f2f1ec', stroke: '#9a9a94', sw: 0.4 });
  s.push({ d: rr(-w + 4, h - 33, W - 8, 2.4, 0.6), fill: COLORS.glass, opacity: 0.85 });
  s.push({ d: rr(-3.2, h - 24, 6.4, 7, 1.2), fill: '#1d1d1d' });
  s.push({ d: rr(-3.2, h - 21.5, 6.4, 1.8, 0), fill: '#e2b007' });
  return centred(W, L, s);
}

/** Harbor tug (Moran / McAllister type): short, wide, ringed by fenders, house forward. */
function tug(): Drawing {
  const { length: L, width: W } = VEHICLES.ship_tug;
  const h = L / 2;
  const w = W / 2;
  const hull = (inset: number) => {
    const a = w - inset;
    const t = h - inset;
    return `M0 ${-t}C${a * 0.95} ${-t} ${a} ${-t * 0.55} ${a} 0V${t * 0.62}C${a} ${t * 0.95} ${a * 0.6} ${t} 0 ${t}C${-a * 0.6} ${t} ${-a} ${t * 0.95} ${-a} ${t * 0.62}V0C${-a} ${-t * 0.55} ${-a * 0.95} ${-t} 0 ${-t}Z`;
  };
  return centred(W, L, [
      { d: hull(0), fill: '#151515' }, // fender ring
      { d: hull(0.7), fill: '#7d2a24' }, // hull sheer / bulwark
      { d: hull(1.2), fill: '#8f8b82' }, // deck
      { d: rr(-3.4, -7.5, 6.8, 10, 1), fill: '#f3f1ea', stroke: '#8e8a80', sw: 0.15 },
      { d: rr(-2.6, -6.9, 5.2, 3.8, 0.7), fill: '#f8f7f2', stroke: '#8e8a80', sw: 0.12 },
      { d: rr(-2.6, -6.9, 5.2, 0.8, [0.7, 0.7, 0, 0]), fill: COLORS.glass },
      // Stacks (black with a white band) and the towing winch / staple aft.
      { d: rr(-2.3, -1.4, 1.3, 2.2, 0.4) + rr(1.0, -1.4, 1.3, 2.2, 0.4), fill: '#111111' },
      { d: rr(-2.3, -0.6, 1.3, 0.45, 0) + rr(1.0, -0.6, 1.3, 0.45, 0), fill: '#ffffff' },
      { d: rr(-2, 5.5, 4, 2.4, 0.4), fill: '#4b4b4b' },
      { d: rr(-2.6, 10.6, 5.2, 0.7, 0.3), fill: '#2b2b2b' },
  ]);
}

/** Staten Island Ferry (Ollis class): double-ended, orange, pilot houses at both ends. */
function siFerry(): Drawing {
  const { length: L, width: W } = VEHICLES.ship_si_ferry;
  const h = L / 2;
  const w = W / 2;
  const s: Shape[] = [
    { d: `M0 ${-h}C${w * 0.7} ${-h} ${w} ${-h + 9} ${w} ${-h + 19}V${h - 19}C${w} ${h - 9} ${w * 0.7} ${h} 0 ${h}C${-w * 0.7} ${h} ${-w} ${h - 9} ${-w} ${h - 19}V${-h + 19}C${-w} ${-h + 9} ${-w * 0.7} ${-h} 0 ${-h}Z`, fill: COLORS.siFerryOrange, stroke: '#7a3410', sw: 0.5 },
    // Open promenade decks at both ends.
    { d: `M0 ${-h + 2.5}C${w * 0.6} ${-h + 2.5} ${w - 2} ${-h + 10} ${w - 2} ${-h + 19}V${h - 19}C${w - 2} ${h - 10} ${w * 0.6} ${h - 2.5} 0 ${h - 2.5}C${-w * 0.6} ${h - 2.5} ${-w + 2} ${h - 10} ${-w + 2} ${h - 19}V${-h + 19}C${-w + 2} ${-h + 10} ${-w * 0.6} ${-h + 2.5} 0 ${-h + 2.5}Z`, fill: '#b9b4a8' },
    // Cabin roof (light) with an orange rim.
    { d: rr(-w + 1.6, -h + 15, W - 3.2, L - 30, 3), fill: COLORS.siFerryOrange },
    { d: rr(-w + 2.6, -h + 16, W - 5.2, L - 32, 2.4), fill: '#ebe6db' },
    // Upper (hurricane) deck house.
    { d: rr(-6.5, -h + 26, 13, L - 52, 2), fill: '#f6f3ec', stroke: '#c9c2b4', sw: 0.3 },
  ];
  // Pilot houses at both ends, windows facing outward.
  for (const sign of [-1, 1]) {
    const y = sign < 0 ? -h + 10 : h - 17;
    s.push({ d: rr(-4.5, y, 9, 7, 1.6), fill: COLORS.siFerryOrange, stroke: '#7a3410', sw: 0.3 });
    s.push({ d: rr(-3.8, sign < 0 ? y + 0.5 : y + 5, 7.6, 1.5, 0.6), fill: COLORS.glass });
  }
  // Life-raft canisters along both sides and the twin masts amidships.
  for (let y = -h + 20; y <= h - 22; y += 6) s.push({ d: ellipse(-w + 4.2, y, 0.8, 1.6) + ellipse(w - 4.2, y, 0.8, 1.6), fill: '#ffffff', stroke: '#a39d90', sw: 0.15 });
  s.push({ d: circle(0, -5, 1.1) + circle(0, 5, 1.1), fill: '#3a3a3a' });
  return centred(W, L, s);
}

/** NYC Ferry 85 ft catamaran: twin bows, white cabin with navy and teal trim. */
function catamaranFerry(): Drawing {
  const { length: L, width: W } = VEHICLES.ship_ferry;
  const h = L / 2;
  const w = W / 2;
  return centred(W, L, [
      // Twin hulls with the tunnel between the bows.
      { d: `M${-w} ${h}V${-h + 4}C${-w} ${-h + 1.5} ${-w + 0.8} ${-h} ${-w + 1.6} ${-h}L${-1.0} ${-h + 3.2}H1.0L${w - 1.6} ${-h}C${w - 0.8} ${-h} ${w} ${-h + 1.5} ${w} ${-h + 4}V${h}Z`, fill: COLORS.nycFerryNavy },
      { d: `M${-w + 0.35} ${h - 0.35}V${-h + 4.2}C${-w + 0.35} ${-h + 2} ${-w + 1} ${-h + 0.7} ${-w + 1.6} ${-h + 0.7}L${-0.85} ${-h + 3.6}H0.85L${w - 1.6} ${-h + 0.7}C${w - 1} ${-h + 0.7} ${w - 0.35} ${-h + 2} ${w - 0.35} ${-h + 4.2}V${h - 0.35}Z`, fill: '#f7f7f5' },
      // Cabin, teal band, wheelhouse forward and the open aft deck.
      { d: rr(-w + 0.7, -h + 6.3, W - 1.4, 15, 1.2), fill: '#ffffff', stroke: '#b9bec4', sw: 0.08 },
      { d: rr(-w + 0.7, -h + 13.5, W - 1.4, 1.2, 0), fill: COLORS.nycFerryTeal },
      { d: rr(-w + 0.7, -h + 15, W - 1.4, 0.5, 0), fill: COLORS.nycFerryNavy },
      { d: rr(-2.2, -h + 5.2, 4.4, 3.4, 0.8), fill: '#ffffff', stroke: '#9aa0a6', sw: 0.08 },
      { d: rr(-2.0, -h + 5.3, 4.0, 0.8, [0.7, 0.7, 0, 0]), fill: COLORS.glass },
      { d: rr(-w + 0.7, h - 4.1, W - 1.4, 3.5, 0.3), fill: '#c5c8cb' },
  ]);
}

/** Motor yacht: pointed bow, cabin and windshield amidships, teak cockpit aft. */
function yacht(): Drawing {
  const { length: L, width: W } = VEHICLES.ship_pleasure;
  const h = L / 2;
  const w = W / 2;
  return centred(W, L, [
      { d: `M0 ${-h}C${w * 0.8} ${-h + 1.6} ${w} ${-h + 3.6} ${w} ${-h + 6}V${h - 0.3}Q${w} ${h} ${w - 0.3} ${h}H${-w + 0.3}Q${-w} ${h} ${-w} ${h - 0.3}V${-h + 6}C${-w} ${-h + 3.6} ${-w * 0.8} ${-h + 1.6} 0 ${-h}Z`, fill: '#ffffff', stroke: '#1f2f4f', sw: 0.12 },
      { d: rr(-1.5, -0.6, 3.0, 3.2, 0.6), fill: '#f4f4f2', stroke: '#b5b5b0', sw: 0.05 },
      { d: `M-1.5 -0.4Q0 -1.5 1.5 -0.4V0.1Q0 -0.9 -1.5 0.1Z`, fill: COLORS.glass },
      { d: rr(-w + 0.35, 2.9, W - 0.7, h - 3.2, 0.3), fill: '#a47148' },
      { d: rr(-0.2, -h + 1.2, 0.4, 2.5, 0.1), fill: '#c7c7c2' },
  ]);
}

/** Generic workboat (vessel type unknown). */
function workboat(): Drawing {
  const { length: L, width: W } = VEHICLES.ship_other;
  const h = L / 2;
  const w = W / 2;
  return centred(W, L, [
      { d: `M0 ${-h}C${w * 0.8} ${-h + 2} ${w} ${-h + 5} ${w} ${-h + 8}V${h - 0.6}Q${w} ${h} ${w - 0.6} ${h}H${-w + 0.6}Q${-w} ${h} ${-w} ${h - 0.6}V${-h + 8}C${-w} ${-h + 5} ${-w * 0.8} ${-h + 2} 0 ${-h}Z`, fill: '#5d6a73', stroke: '#2b3237', sw: 0.15 },
      { d: rr(-w + 0.5, -h + 6, W - 1, L - 6.5, 0.4), fill: '#8d969c' },
      { d: rr(-2.0, -h + 6.5, 4.0, 5, 0.6), fill: '#f1f1ee', stroke: '#8e8a80', sw: 0.1 },
      { d: rr(-1.8, -h + 6.6, 3.6, 0.8, 0.4), fill: COLORS.glass },
  ]);
}

// --- aircraft ------------------------------------------------------------------------------

/** Airline accents: fuselage and fin colours (approximate; no logos). */
export type Accent = { fuselage: string; fin: string; engine?: string };
export const AIRLINE_ACCENTS: Record<string, Accent> = {
  JBU: { fuselage: COLORS.fuselage, fin: '#0033a0' },
  DAL: { fuselage: COLORS.fuselage, fin: '#c8102e', engine: '#003366' },
  EDV: { fuselage: COLORS.fuselage, fin: '#c8102e', engine: '#003366' },
  AAL: { fuselage: '#c4cacf', fin: '#0078d2', engine: '#9aa3ab' },
  ENY: { fuselage: '#c4cacf', fin: '#0078d2', engine: '#9aa3ab' },
  UAL: { fuselage: COLORS.fuselage, fin: '#0033a0', engine: '#002244' },
  SWA: { fuselage: COLORS.fuselage, fin: '#304cb2', engine: '#c4122f' },
  NKS: { fuselage: '#ffe600', fin: '#1a1a1a' },
  BAW: { fuselage: COLORS.fuselage, fin: '#075aaa', engine: '#01295c' },
};
export const DEFAULT_ACCENT: Accent = { fuselage: COLORS.fuselage, fin: '#8a8f94' };

type Jet = {
  fusW: number;
  /** Leading edge at the wing root, metres aft of the nose. */
  wingLE: number;
  rootChord: number;
  tipChord: number;
  sweep: number; // degrees, leading edge
  engines: { x: number; len: number; dia: number }[];
  stabSpan: number;
  stabRoot: number;
  stabSweep: number;
  winglet?: boolean;
};

/** Swept-wing twinjet from above: fuselage, wings with underwing engines, tailplane and fin. */
function jet(variant: VehicleVariant, j: Jet, accent: Accent): Drawing {
  const { length: L, width: span } = VEHICLES[variant];
  const n = -L / 2; // nose
  const t = L / 2; // tail
  const r = j.fusW / 2;
  const semi = span / 2;
  const tan = Math.tan((j.sweep * Math.PI) / 180);
  const le = (x: number) => n + j.wingLE + (x - r) * tan;
  const tipLE = le(semi);
  // Trailing edge with the inboard kink typical of airliners.
  const kinkX = r + (semi - r) * 0.33;
  const kinkTE = le(kinkX) + j.rootChord * 0.58;
  const wing: [number, number][] = [
    [r * 0.95, n + j.wingLE - 1],
    [semi - 0.4, tipLE],
    [semi, tipLE + 0.4],
    [semi, tipLE + j.tipChord],
    [kinkX, kinkTE],
    [r, n + j.wingLE + j.rootChord],
  ];
  const stanTan = Math.tan((j.stabSweep * Math.PI) / 180);
  const sr = r * 0.55;
  const stabLE = t - j.stabRoot - 1.2;
  const stab: [number, number][] = [
    [sr, stabLE],
    [j.stabSpan / 2, stabLE + (j.stabSpan / 2 - sr) * stanTan],
    [j.stabSpan / 2, stabLE + (j.stabSpan / 2 - sr) * stanTan + j.stabRoot * 0.4],
    [sr, stabLE + j.stabRoot],
  ];
  const noseLen = j.fusW * 1.6;
  const fus = `M0 ${n}C${r * 0.75} ${n} ${r} ${n + noseLen * 0.45} ${r} ${n + noseLen}V${t - L * 0.2}C${r} ${t - L * 0.08} ${r * 0.35} ${t - 0.6} ${r * 0.2} ${t}H${-r * 0.2}C${-r * 0.35} ${t - 0.6} ${-r} ${t - L * 0.08} ${-r} ${t - L * 0.2}V${n + noseLen}C${-r} ${n + noseLen * 0.45} ${-r * 0.75} ${n} 0 ${n}Z`;
  const edge = '#5d6670';
  const sw = span / 260;
  const s: Shape[] = [
    { d: mirrored(wing), fill: COLORS.aluminium, stroke: edge, sw },
    { d: mirrored(stab), fill: COLORS.aluminium, stroke: edge, sw },
  ];
  if (j.winglet) s.push({ d: rr(semi - 0.35, tipLE + 0.2, 0.35, j.tipChord * 0.8, 0.1) + rr(-semi, tipLE + 0.2, 0.35, j.tipChord * 0.8, 0.1), fill: accent.fin });
  for (const e of j.engines) {
    const y = le(e.x) - e.len * 0.62;
    const nac = rr(e.x - e.dia / 2, y, e.dia, e.len, [e.dia * 0.45, e.dia * 0.45, e.dia * 0.3, e.dia * 0.3]);
    s.push({ d: nac + rr(-e.x - e.dia / 2, y, e.dia, e.len, [e.dia * 0.45, e.dia * 0.45, e.dia * 0.3, e.dia * 0.3]), fill: accent.engine ?? '#b5bcc4', stroke: edge, sw });
    s.push({ d: rr(e.x - e.dia / 2 + 0.15, y + 0.1, e.dia - 0.3, 0.35, 0.15) + rr(-e.x - e.dia / 2 + 0.15, y + 0.1, e.dia - 0.3, 0.35, 0.15), fill: '#2b2f33' });
  }
  s.push({ d: fus, fill: accent.fuselage, stroke: edge, sw });
  // Cockpit windows and the fin (seen edge-on from above, in the airline colour).
  s.push({ d: `M${-r * 0.7} ${n + noseLen * 0.55}Q0 ${n + noseLen * 0.3} ${r * 0.7} ${n + noseLen * 0.55}L${r * 0.6} ${n + noseLen * 0.75}Q0 ${n + noseLen * 0.55} ${-r * 0.6} ${n + noseLen * 0.75}Z`, fill: COLORS.glass });
  const finW = Math.max(0.6, j.fusW * 0.3); // a little wider than the real fin, to read at small sizes
  s.push({ d: rr(-finW / 2, t - j.stabRoot * 2.1, finW, j.stabRoot * 2.1 - 0.4, finW / 2), fill: accent.fin });
  return centred(span, L, s);
}

const JETS: Record<'air_narrow' | 'air_wide' | 'air_regional', Jet> = {
  // A320: 25° sweep, CFM56 / LEAP under the inner wing, 12.45 m tailplane.
  air_narrow: { fusW: 3.95, wingLE: 13.2, rootChord: 7.0, tipChord: 1.5, sweep: 27, engines: [{ x: 5.75, len: 4.4, dia: 2.1 }], stabSpan: 12.45, stabRoot: 3.6, stabSweep: 30, winglet: true },
  // 787-9: long raked wing, big GEnx / Trent 1000 nacelles.
  air_wide: { fusW: 5.77, wingLE: 22.5, rootChord: 11.5, tipChord: 1.6, sweep: 32, engines: [{ x: 9.8, len: 7.2, dia: 3.4 }], stabSpan: 19.5, stabRoot: 5.6, stabSweep: 34 },
  // E175: small swept wing with winglets, CF34s under the wing.
  air_regional: { fusW: 3.0, wingLE: 12.0, rootChord: 5.0, tipChord: 1.2, sweep: 25, engines: [{ x: 4.4, len: 3.6, dia: 1.6 }], stabSpan: 10.0, stabRoot: 2.8, stabSweep: 30, winglet: true },
};

/** Dash 8 Q400: straight high wing, two turboprop nacelles with six-blade props, T-tail. */
function turboprop(accent: Accent): Drawing {
  const { length: L, width: span } = VEHICLES.air_turboprop;
  const n = -L / 2;
  const t = L / 2;
  const r = 1.35;
  const semi = span / 2;
  const le = n + 13.2;
  const edge = '#5d6670';
  const sw = 0.12;
  const s: Shape[] = [
    { d: mirrored([[r, le], [semi, le + 0.6], [semi, le + 2.1], [r, le + 3.0]]), fill: COLORS.aluminium, stroke: edge, sw },
    { d: `M0 ${n}C${r * 0.8} ${n} ${r} ${n + 2} ${r} ${n + 4}V${t - 7}C${r} ${t - 3} ${r * 0.4} ${t - 0.5} ${r * 0.2} ${t}H${-r * 0.2}C${-r * 0.4} ${t - 0.5} ${-r} ${t - 3} ${-r} ${t - 7}V${n + 4}C${-r} ${n + 2} ${-r * 0.8} ${n} 0 ${n}Z`, fill: accent.fuselage, stroke: edge, sw },
    { d: `M${-r * 0.7} ${n + 2.2}Q0 ${n + 1.4} ${r * 0.7} ${n + 2.2}L${r * 0.6} ${n + 2.9}Q0 ${n + 2.3} ${-r * 0.6} ${n + 2.9}Z`, fill: COLORS.glass },
  ];
  for (const x of [-4.1, 4.1]) {
    s.push({ d: rr(x - 0.65, le - 3.6, 1.3, 8.2, [0.5, 0.5, 0.4, 0.4]), fill: '#b5bcc4', stroke: edge, sw });
    s.push({ d: circle(x, le - 3.7, 2.05), fill: '#2b2f33', opacity: 0.18 });
    s.push({ d: rr(x - 2.05, le - 3.85, 4.1, 0.3, 0.15), fill: '#2b2f33', opacity: 0.6 });
    s.push({ d: circle(x, le - 3.7, 0.35), fill: '#2b2f33' });
  }
  // T-tail: the tailplane sits on top of the fin, so it is drawn over the fuselage.
  s.push({ d: rr(-0.3, t - 6.5, 0.6, 6, 0.3), fill: accent.fin });
  s.push({ d: mirrored([[0, t - 3.8], [4.5, t - 2.9], [4.5, t - 1.6], [0, t - 1.4]]), fill: COLORS.aluminium, stroke: edge, sw });
  return centred(span, L, s);
}

/** Cessna 172: straight high wing wider than the plane is long, nose propeller. */
function lightPlane(): Drawing {
  const { length: L, width: span } = VEHICLES.air_light;
  const n = -L / 2;
  const t = L / 2;
  const edge = '#5d6670';
  const sw = 0.04;
  return centred(span, L, [
      { d: `M0 ${n + 0.3}C0.5 ${n + 0.3} 0.55 ${n + 0.9} 0.55 ${n + 1.4}V${n + 4.2}L0.2 ${t - 0.2}H-0.2L-0.55 ${n + 4.2}V${n + 1.4}C-0.55 ${n + 0.9} -0.5 ${n + 0.3} 0 ${n + 0.3}Z`, fill: '#f8f8f6', stroke: edge, sw },
      { d: mirrored([[0.5, n + 2.4], [span / 2, n + 2.5], [span / 2, n + 3.8], [0.5, n + 3.95]]), fill: '#f2f2ef', stroke: edge, sw },
      { d: rr(span / 2 - 1.2, n + 2.5, 1.2, 1.3, 0.2) + rr(-span / 2, n + 2.5, 1.2, 1.3, 0.2), fill: '#b22234' },
      { d: mirrored([[0.15, t - 1.25], [1.7, t - 1.0], [1.7, t - 0.3], [0.15, t - 0.25]]), fill: '#f2f2ef', stroke: edge, sw },
      { d: rr(-0.1, t - 1.6, 0.2, 1.5, 0.1), fill: '#b22234' },
      { d: rr(-0.95, n + 0.1, 1.9, 0.14, 0.07), fill: '#2b2f33' },
      { d: circle(0, n + 0.32, 0.17), fill: '#2b2f33' },
      { d: rr(-0.45, n + 1.6, 0.9, 0.6, 0.2), fill: COLORS.glass },
  ]);
}

/** Bell 407-type helicopter: cabin pod, tail boom, four-blade rotor disc, tail rotor. */
function helicopter(): Drawing {
  const { length: L, width: D } = VEHICLES.air_heli;
  const n = -L / 2;
  const t = L / 2;
  const R = D / 2;
  const cy = n + R; // rotors-turning length starts at the disc's front edge
  const edge = '#2b2f33';
  const blade = (deg: number) => {
    const a = (deg * Math.PI) / 180;
    const c = Math.cos(a);
    const s = Math.sin(a);
    const pts: [number, number][] = [[-0.14, 0], [0.14, 0], [0.14, R - 0.1], [-0.14, R - 0.1]];
    return poly(pts.map(([x, y]) => [x * c - y * s, cy + x * s + y * c] as [number, number]));
  };
  return centred(D, L, [
      { d: rr(-0.17, cy + 1.6, 0.34, t - cy - 1.9, 0.12), fill: '#2f4a68', stroke: edge, sw: 0.04 },
      { d: rr(-1.1, t - 2.5, 2.2, 0.4, 0.15), fill: '#2f4a68' },
      { d: ellipse(-0.35, t - 0.85, 0.08, 0.85), fill: '#2b2f33', opacity: 0.5 },
      { d: ellipse(0, cy - 0.3, 0.95, 2.4), fill: '#2f4a68', stroke: edge, sw: 0.05 },
      { d: `M-0.8 ${cy - 1.6}Q0 ${cy - 3.3} 0.8 ${cy - 1.6}Q0 ${cy - 2.1} -0.8 ${cy - 1.6}Z`, fill: '#9cc3e6' },
      { d: rr(-0.5, cy + 0.3, 1.0, 1.6, 0.35), fill: '#dfe3e6' },
      { d: circle(0, cy, R), fill: '#2b2f33', opacity: 0.12 },
      { d: circle(0, cy, R), stroke: '#2b2f33', sw: 0.06, opacity: 0.4 },
      { d: blade(45) + blade(135) + blade(225) + blade(315), fill: '#2b2f33', opacity: 0.85 },
      { d: circle(0, cy, 0.3), fill: '#55606b' },
  ]);
}

// --- markers (64-unit square) --------------------------------------------------------------

const M = 64;

/** Citi Bike station: blue ring, bikes (solid blue) vs free docks (light blue) as a pie. */
function station(eighths: number | null): Drawing {
  const c = M / 2;
  const offline = eighths === null;
  return {
    width: M,
    height: M,
    x0: 0,
    y0: 0,
    shapes: [
      { d: circle(c, c + 1.5, 28), fill: '#000000', opacity: 0.18 },
      { d: circle(c, c, 28), fill: '#ffffff' },
      { d: circle(c, c, 24), fill: offline ? '#9aa0a6' : COLORS.citiBlue },
      { d: circle(c, c, 19), fill: offline ? '#d5d8db' : COLORS.citiLight },
      offline ? { d: rr(c - 15, c - 3.5, 30, 7, 3.5), fill: '#ffffff' } : { d: pie(c, c, 19, (eighths ?? 0) / 8), fill: COLORS.citiBlue },
    ].filter((s) => s.d !== ''),
  };
}

/** Dockless Citi Bike e-bike: grey frame bike glyph with a charge bolt on a white disc. */
function ebike(): Drawing {
  const c = M / 2;
  return {
    width: M,
    height: M,
    x0: 0,
    y0: 0,
    shapes: [
      { d: circle(c, c + 1.5, 28), fill: '#000000', opacity: 0.18 },
      { d: circle(c, c, 28), fill: '#ffffff', stroke: COLORS.citiBlue, sw: 4 },
      { d: circle(19, 38, 8.5) + circle(45, 38, 8.5), stroke: '#2b2f33', sw: 3.2 },
      { d: 'M19 38L27 24H41L45 38M27 24L33 38H45M33 38L41 24M25 20H31M41 24L39 18H44', stroke: COLORS.citiBlue, sw: 3.2 },
      { d: poly([[34, 5], [27, 15], [32, 15], [29, 22], [38, 11], [33, 11], [37, 5]]), fill: '#f5c400', stroke: '#8a6d00', sw: 0.8 },
    ],
  };
}

// --- registry ------------------------------------------------------------------------------

/** The drawing for a variant, with an optional airline accent for airliner silhouettes. */
export function drawing(v: Variant, accent: Accent = DEFAULT_ACCENT): Drawing {
  switch (v) {
    case 'bus_local':
      return bus(v, LIVERY_LOCAL);
    case 'bus_sbs':
      return bus(v, LIVERY_SBS);
    case 'bus_artic_sbs':
      return bus(v, LIVERY_SBS, { joint: 10.9 });
    case 'bus_artic_local':
      return bus(v, LIVERY_LOCAL, { joint: 10.9 });
    case 'bus_coach':
      return bus(v, LIVERY_COACH, { coach: true });
    case 'taxi':
      return sedan(v, COLORS.taxiYellow, '#f9c246', true);
    case 'car':
      return sedan(v, '#9aa3ad', '#aeb6bf', false);
    case 'ship_container':
      return containerShip();
    case 'ship_tanker':
      return tanker();
    case 'ship_tug':
      return tug();
    case 'ship_si_ferry':
      return siFerry();
    case 'ship_ferry':
      return catamaranFerry();
    case 'ship_pleasure':
      return yacht();
    case 'ship_other':
      return workboat();
    case 'air_narrow':
    case 'air_wide':
    case 'air_regional':
      return jet(v, JETS[v], accent);
    case 'air_turboprop':
      return turboprop(accent);
    case 'air_light':
      return lightPlane();
    case 'air_heli':
      return helicopter();
    case 'air_ground':
      return serviceVan();
    case 'ebike':
      return ebike();
    case 'station_offline':
      return station(null);
    default:
      return station(Number((v as MarkerVariant).slice('station_'.length)));
  }
}

/**
 * Standalone SVG of a drawing (docs, tests, the panel legend). `sideways` turns a vehicle
 * nose-right, which suits long thin shapes in a small legend chip.
 */
export function toSvg(d: Drawing, pxHeight = 64, sideways = false): string {
  const [w, h] = sideways ? [d.height, d.width] : [d.width, d.height];
  const vb = sideways ? `${f(-d.y0 - d.height)} ${f(d.x0)} ${f(w)} ${f(h)}` : `${f(d.x0)} ${f(d.y0)} ${f(w)} ${f(h)}`;
  const pxW = Math.round((pxHeight * w) / h);
  const body = d.shapes
    .map((s) => {
      const a = [`d="${s.d}"`, `fill="${s.fill ?? 'none'}"`];
      if (s.stroke) a.push(`stroke="${s.stroke}" stroke-width="${s.sw ?? 1}" stroke-linejoin="round" stroke-linecap="round"`);
      if (s.opacity !== undefined) a.push(`opacity="${s.opacity}"`);
      return `<path ${a.join(' ')}/>`;
    })
    .join('');
  const content = sideways ? `<g transform="rotate(90)">${body}</g>` : body;
  return `<svg xmlns="http://www.w3.org/2000/svg" width="${pxW}" height="${pxHeight}" viewBox="${vb}">${content}</svg>`;
}
