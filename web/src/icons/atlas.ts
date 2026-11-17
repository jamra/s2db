// One icon atlas for every variant (and airline accent), rasterised once from ./shapes.ts
// into a single canvas, so all icon layers share one texture and draw with one call each.
import { AIRLINE_ACCENTS, DEFAULT_ACCENT, drawing, toSvg, type Drawing } from './shapes';
import { VEHICLES, airlineOf, isVehicle, type Variant, type VehicleVariant } from './variants';

const ACCENTED = new Set<VehicleVariant>(['air_narrow', 'air_wide', 'air_regional', 'air_turboprop']);

/** Atlas key of an object's picture: the variant, plus the airline for airliner silhouettes. */
export function iconKey(v: Variant, route: string): string {
  if (!ACCENTED.has(v as VehicleVariant)) return v;
  const airline = airlineOf(route);
  return airline && AIRLINE_ACCENTS[airline] ? `${v}@${airline}` : v;
}

/** Every key the atlas holds. */
export function allIconKeys(variants: readonly Variant[]): string[] {
  const keys: string[] = [];
  for (const v of variants) {
    keys.push(v);
    if (ACCENTED.has(v as VehicleVariant)) for (const a of Object.keys(AIRLINE_ACCENTS)) keys.push(`${v}@${a}`);
  }
  return keys;
}

export function drawingForKey(key: string): Drawing {
  const [v, airline] = key.split('@') as [Variant, string | undefined];
  return drawing(v, airline ? AIRLINE_ACCENTS[airline] : DEFAULT_ACCENT);
}

/**
 * Atlas pixel height of a key's cell: about 4 px per metre (sharp at street zoom), between
 * 128 and 512 px; markers 96 px (drawn at 18 px, so crisp on high-DPI screens).
 */
export function cellHeight(key: string): number {
  const v = key.split('@')[0] as Variant;
  if (!isVehicle(v)) return 96;
  return Math.max(128, Math.min(512, Math.round(VEHICLES[v].length * 4)));
}

export type IconMapping = Record<string, { x: number; y: number; width: number; height: number; anchorX: number; anchorY: number; mask: boolean }>;
export type Atlas = { canvas: HTMLCanvasElement; mapping: IconMapping };

const PAD = 2;
const ATLAS_WIDTH = 2048;

/** Shelf-pack cells (tallest first) into a fixed-width atlas. Pure; returns the mapping and height. */
export function packCells(cells: { key: string; width: number; height: number }[], atlasWidth = ATLAS_WIDTH): { mapping: IconMapping; height: number } {
  const sorted = [...cells].sort((a, b) => b.height - a.height || a.key.localeCompare(b.key));
  const mapping: IconMapping = {};
  let x = 0;
  let y = 0;
  let shelf = 0;
  for (const c of sorted) {
    const w = c.width + 2 * PAD;
    const h = c.height + 2 * PAD;
    if (x + w > atlasWidth) {
      x = 0;
      y += shelf;
      shelf = 0;
    }
    mapping[c.key] = { x: x + PAD, y: y + PAD, width: c.width, height: c.height, anchorX: c.width / 2, anchorY: c.height / 2, mask: false };
    x += w;
    shelf = Math.max(shelf, h);
  }
  return { mapping, height: y + shelf };
}

function paint(ctx: CanvasRenderingContext2D, d: Drawing, x: number, y: number, w: number, h: number): void {
  ctx.save();
  ctx.translate(x, y);
  ctx.scale(w / d.width, h / d.height);
  ctx.translate(-d.x0, -d.y0);
  ctx.lineJoin = 'round';
  ctx.lineCap = 'round';
  for (const s of d.shapes) {
    const p = new Path2D(s.d);
    ctx.globalAlpha = s.opacity ?? 1;
    if (s.fill) {
      ctx.fillStyle = s.fill;
      ctx.fill(p);
    }
    if (s.stroke) {
      ctx.strokeStyle = s.stroke;
      ctx.lineWidth = s.sw ?? 1;
      ctx.stroke(p);
    }
  }
  ctx.restore();
}

let atlas: Atlas | null = null;

/** The shared atlas (built on first use, in the browser). */
export function getAtlas(variants: readonly Variant[]): Atlas {
  if (atlas) return atlas;
  const keys = allIconKeys(variants);
  const drawings = new Map(keys.map((k) => [k, drawingForKey(k)]));
  const cells = keys.map((key) => {
    const d = drawings.get(key)!;
    const height = cellHeight(key);
    return { key, height, width: Math.max(4, Math.round((height * d.width) / d.height)) };
  });
  const { mapping, height } = packCells(cells);
  const canvas = document.createElement('canvas');
  canvas.width = ATLAS_WIDTH;
  canvas.height = Math.ceil(height / 4) * 4; // WebGL2 mipmaps non-power-of-two textures
  const ctx = canvas.getContext('2d')!;
  for (const [key, m] of Object.entries(mapping)) paint(ctx, drawings.get(key)!, m.x, m.y, m.width, m.height);
  atlas = { canvas, mapping };
  return atlas;
}

/** A variant as an SVG data URL (panel legend); vehicles lie nose-right. */
export function iconDataUrl(v: Variant, pxHeight = 20): string {
  return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(toSvg(drawing(v), pxHeight, isVehicle(v)))}`;
}
