// deck.gl layers. @deck.gl/geo-layers is loaded lazily by main.ts and passed in as `geo`.
import type { Layer, PickingInfo } from '@deck.gl/core';
import type * as GeoLayers from '@deck.gl/geo-layers';
import type { _Tileset2DProps } from '@deck.gl/geo-layers';
type RefinementStrategyFunction = Extract<NonNullable<_Tileset2DProps['refinementStrategy']>, (...args: never[]) => void>;
import { ClipExtension } from '@deck.gl/extensions';
import { GeoJsonLayer, LineLayer, ScatterplotLayer } from '@deck.gl/layers';
import type { Feature, Geometry, Polygon } from 'geojson';
import type { DatasetInfo, KnnBatch, ObjectAttributes, PointsBatch, Rect, ZoneProperties } from '../api/types';
import { datasetTitle, relativeTime } from '../datasets';
import type { AppState } from '../state';
import { WebMercatorViewport } from '@deck.gl/core';
import { coveringTiles } from '../tiles/covering';
import { tileToRect, type TileIndex } from '../tiles/geometry';
import { keepContentRefinement } from '../tiles/refinement';
import { splitLive, type DensityCells, type TileData } from '../tiles/loader';
import { VARIANT_LABELS, type VehicleVariant } from '../icons/variants';
import { variantSetKey } from '../icons/models';
import type { VehicleModels } from './model-assets';
import type { IconMapping } from '../icons/atlas';
import type { Texture } from '@luma.gl/core';
import { cachedPictureData, pickedRow, pictureData, pictureLayers } from './vehicles';
import { BLUE_RAMP, CATEGORICAL, KNN_COLOR, ORANGE_RAMP, POINT_COLOR, cssColor, logScale, rampColor, type RGBA } from './palette';

export type GeoModule = typeof GeoLayers;

type TilesetClass = NonNullable<ConstructorParameters<GeoModule['TileLayer']>[0]>['TilesetClass'];
const tilesets = new WeakMap<GeoModule, TilesetClass>();

/**
 * deck.gl's Tileset2D, choosing tiles from the tilted frustum instead: coarser tiles for
 * ground farther from the camera and nothing beyond the far range (`coveringTiles`).
 * deck itself loads every tile out to the horizon at full detail up to 60° of pitch.
 */
function tiltAwareTileset(geo: GeoModule): TilesetClass {
  let cls = tilesets.get(geo);
  if (!cls) {
    cls = class TiltAwareTileset extends geo._Tileset2D {
      override getTileIndices(opts: Parameters<InstanceType<typeof geo._Tileset2D>['getTileIndices']>[0]) {
        const { viewport, maxZoom, minZoom } = opts;
        if (!(viewport instanceof WebMercatorViewport)) return super.getTileIndices(opts);
        const { tileSize, extent } = this.opts;
        const wanted = Math.round(viewport.zoom + Math.log2(512 / (tileSize ?? 256)));
        const maxZ = Math.max(minZoom ?? 0, Math.min(maxZoom ?? Infinity, wanted));
        const [west, south, east, north] = (extent as number[] | undefined) ?? [];
        return coveringTiles(viewport, {
          maxZ,
          minZ: minZoom ?? 0,
          extent: extent ? { west: west!, south: south!, east: east!, north: north! } : null,
        });
      }
    };
    tilesets.set(geo, cls);
  }
  return cls;
}

/** Running max count per S2 level, so every tile at a level shares one colour scale. */
export class DensityScale {
  private max = new Map<number, number>();

  /** Returns true if this tile raised the max for its level (colours must be refreshed). */
  observe(tile: { level: number; density: Pick<DensityCells, 'counts'> | null }): boolean {
    if (!tile.density) return false;
    let m = 0;
    for (const c of tile.density.counts) if (c > m) m = c;
    if (m > (this.max.get(tile.level) ?? 0)) {
      this.max.set(tile.level, m);
      return true;
    }
    return false;
  }

  maxFor(level: number): number {
    return this.max.get(level) ?? 1;
  }

  /** Max seen at a level, or null if no density tile at that level has loaded yet. */
  observedMax(level: number): number | null {
    return this.max.get(level) ?? null;
  }

  reset(): void {
    this.max.clear();
  }
}

type PointAttributes = { positions: Float64Array; tickTargets: Float64Array; fill: Uint8Array; tick: Uint8Array };
const pointAttrCache = new WeakMap<PointsBatch, { colors: ReadonlyMap<number, RGBA>; rows: Uint32Array | undefined; attrs: PointAttributes }>();

/**
 * Interleaved positions straight from the Arrow lng/lat columns, heading-tick endpoints
 * (zero length for objects that are not moving), and per-point RGBA from the dataset colours.
 * With `rows`, only those rows of the batch (objects without a picture), in that order.
 */
export function pointAttributes(b: PointsBatch, colors: ReadonlyMap<number, RGBA>, tickMeters = 30, rows?: Uint32Array): PointAttributes {
  const hit = pointAttrCache.get(b);
  if (hit && hit.colors === colors && hit.rows === rows) return hit.attrs;
  const n = rows ? rows.length : b.length;
  const positions = new Float64Array(n * 2);
  const tickTargets = new Float64Array(n * 2);
  const fill = new Uint8Array(n * 4);
  const tick = new Uint8Array(n * 4);
  for (let k = 0; k < n; k++) {
    const i = rows ? rows[k]! : k;
    const lng = b.lng[i]!;
    const lat = b.lat[i]!;
    const len = b.speed[i]! > 0 ? tickMeters : 0;
    const rad = (b.heading[i]! * Math.PI) / 180;
    positions[2 * k] = lng;
    positions[2 * k + 1] = lat;
    tickTargets[2 * k] = lng + (Math.sin(rad) * len) / (111_320 * Math.cos((lat * Math.PI) / 180));
    tickTargets[2 * k + 1] = lat + (Math.cos(rad) * len) / 111_320;
    const c = colors.get(b.dataset[i]!) ?? POINT_COLOR;
    fill.set(c, 4 * k);
    tick.set([c[0], c[1], c[2], 170], 4 * k);
  }
  const attrs = { positions, tickTargets, fill, tick };
  pointAttrCache.set(b, { colors, rows, attrs });
  return attrs;
}

/**
 * MapboxOverlay (interleaved) honours a `beforeId` layer prop to slot deck layers under the
 * basemap's labels; it is not part of the core layer typings.
 */
function under(ctx: { beforeId?: string }): object {
  return ctx.beforeId ? { beforeId: ctx.beforeId } : {};
}

export type LayerContext = {
  geo: GeoModule;
  state: AppState;
  getTileData: (tile: { index: { x: number; y: number; z: number }; signal?: AbortSignal }) => Promise<TileData>;
  /** Changes whenever tiles must be refetched (data version of a shown part, filters). */
  tileQueryKey: string;
  /** Point colour per dataset id. */
  colors: ReadonlyMap<number, RGBA>;
  /** Dataset name per dataset id (picks each object's picture). */
  names: ReadonlyMap<number, string>;
  /** Ids of the live datasets (their points are drawn over every static row). */
  liveIds: ReadonlySet<number>;
  /** Shared icon atlas; null until the GPU device exists (objects are drawn as dots until then). */
  atlas: { texture: Texture; mapping: IconMapping } | null;
  /** Shared glTF per model type; null until loaded (vehicles are flat pictures meanwhile). */
  models: VehicleModels | null;
  /** Variants drawn as 3D models at the current zoom (only ones whose model has loaded). */
  modelVariants: ReadonlySet<VehicleVariant>;
  densityScale: DensityScale;
  /** Bumped whenever DensityScale grows, to recolour already-loaded tiles. */
  scaleVersion: number;
  onTileLoaded: (data: TileData) => void;
  onTileError: (err: unknown) => void;
  extent: Rect | null;
  beforeId?: string;
};

const clip = new ClipExtension();

function densitySubLayer(ctx: LayerContext, id: string, tile: TileIndex, level: number, data: DensityCells): Layer {
  const { geo, densityScale } = ctx;
  const max = densityScale.maxFor(level);
  const cells = data.tokens.map((token, i) => ({ token, count: data.counts[i]! }));
  const r = tileToRect(tile);
  return new geo.S2Layer<{ token: string; count: number }>({
    id,
    data: cells,
    ...(data.clipped && { extensions: [clip], clipBounds: [r.west, r.south, r.east, r.north] }),
    getS2Token: (d) => d.token,
    // Coarse S2 cells cover large areas at regional zoom. Keep the map and labels visible
    // through them so the overview reads as a soft density wash instead of a block mosaic.
    getFillColor: (d) => rampColor(BLUE_RAMP, logScale(d.count, max), 112),
    stroked: false,
    filled: true,
    pickable: true,
    updateTriggers: { getFillColor: [ctx.scaleVersion, max] },
  });
}

function pointsSubLayers(ctx: LayerContext, id: string, b: PointsBatch): Layer[] {
  const pictures = ctx.atlas ? pictureData(b, ctx.names, ctx.modelVariants) : null;
  const rows = pictures?.dotRows;
  const n = rows ? rows.length : b.length;
  const { positions, tickTargets, fill, tick } = pointAttributes(b, ctx.colors, 30, rows);
  const pictureSubLayers = pictures && ctx.atlas ? pictureLayers(id, pictures, ctx.atlas, ctx.models) : [];
  if (n === 0) return pictureSubLayers;
  return [
    new LineLayer({
      id: `${id}-heading`,
      data: {
        length: n,
        attributes: {
          getSourcePosition: { value: positions, size: 2 },
          getTargetPosition: { value: tickTargets, size: 2 },
          getColor: { value: tick, size: 4, normalized: true },
        },
      },
      getWidth: 1.5,
      widthUnits: 'pixels',
    }),
    new ScatterplotLayer({
      id,
      data: { length: n, attributes: { getPosition: { value: positions, size: 2 }, getFillColor: { value: fill, size: 4, normalized: true } } },
      getLineColor: [252, 252, 251, 255],
      stroked: true,
      lineWidthMinPixels: 1,
      getRadius: 3.5,
      radiusUnits: 'pixels',
      billboard: true, // stay round when the map is tilted
      pickable: true,
    }),
    ...pictureSubLayers,
  ];
}

/** Tile layer zoom range. Past z16 tiles reuse level-16 counts; z19 is about one street block. */
export const TILE_MAX_ZOOM = 19;

type TilePass = 'density' | 'static' | 'live';

/** TileLayer id per pass; the tooltip maps a picked id back to its pass. */
const PASS_IDS: Record<TilePass, string> = { density: 'density-tiles', static: 'static-tiles', live: 'live-tiles' };

/**
 * A tile's density, static points and live points are drawn by three TileLayers over the
 * same (cached) tile data, so every density cell lies under every point and every live
 * vehicle over every static row, whichever tile owns them (one TileLayer draws tile by tile).
 */
function tileLayer(ctx: LayerContext, what: TilePass): Layer | null {
  const { density, points } = ctx.state.toggles;
  if (!(what === 'density' ? density : points)) return null;
  const { geo } = ctx;
  return new geo.TileLayer<TileData>({
    id: PASS_IDS[what],
    ...under(ctx),
    TilesetClass: tiltAwareTileset(geo),
    getTileData: ctx.getTileData,
    extent: ctx.extent ? [ctx.extent.west, ctx.extent.south, ctx.extent.east, ctx.extent.north] : undefined,
    minZoom: 0,
    maxZoom: TILE_MAX_ZOOM,
    tileSize: 256,
    maxRequests: 64, // TileLoader batches tiles itself; let them all through in one frame
    refinementStrategy: keepContentRefinement as RefinementStrategyFunction,
    updateTriggers: {
      getTileData: [ctx.tileQueryKey, ctx.state.maxCells],
      renderSubLayers: what === 'density' ? [ctx.scaleVersion] : [ctx.colors, ctx.names, ctx.liveIds, ctx.atlas, ctx.models, variantSetKey(ctx.modelVariants)],
    },
    onTileLoad: (tile) => {
      if (tile.content) ctx.onTileLoaded(tile.content);
    },
    onTileError: ctx.onTileError,
    renderSubLayers: (props) => {
      const data = props.data as TileData | null;
      if (what === 'density') return data?.density ? densitySubLayer(ctx, `${props.id}-density`, data.tile, data.level, data.density) : null;
      const b = data?.points && splitLive(data.points, ctx.liveIds)[what === 'live' ? 'live' : 'still'];
      return b ? pointsSubLayers(ctx, `${props.id}-points`, b) : null;
    },
  });
}

function zonesLayer(ctx: LayerContext): Layer | null {
  const { zones, zoneCounts } = ctx.state;
  if (!ctx.state.toggles.zones || !zones) return null;
  const max = zoneCounts?.max ?? 1;
  return new GeoJsonLayer<ZoneProperties>({
    id: 'zones',
    ...under(ctx),
    data: zones,
    filled: true,
    stroked: true,
    getFillColor: (f: Feature<Geometry, ZoneProperties>) => {
      const c = zoneCounts?.byZone.get(f.properties.zone_id) ?? 0;
      return c > 0 ? rampColor(ORANGE_RAMP, logScale(c, max), 170) : [200, 199, 192, 40];
    },
    getLineColor: [82, 81, 78, 160],
    lineWidthMinPixels: 0.75,
    pickable: true,
    autoHighlight: true,
    highlightColor: [11, 11, 11, 60],
    updateTriggers: { getFillColor: [zoneCounts] },
  });
}

function planLayer(ctx: LayerContext): Layer | null {
  const plan = ctx.state.plan;
  if (!ctx.state.toggles.plan || !plan) return null;
  return new ctx.geo.S2Layer<AppState['plan'] extends infer P ? (P extends { cells: (infer C)[] } ? C : never) : never>({
    id: 'plan',
    data: plan.cells,
    getS2Token: (d) => d.token,
    // Same colour = one merged range scan. Slots repeat beyond 8 ranges; outlines and the
    // tooltip (range index) disambiguate.
    getFillColor: (d) => [...CATEGORICAL[d.range % CATEGORICAL.length]!.slice(0, 3), 70] as RGBA,
    getLineColor: (d) => CATEGORICAL[d.range % CATEGORICAL.length]!,
    stroked: true,
    filled: true,
    lineWidthMinPixels: 2,
    pickable: true,
  });
}

function knnLayers(ctx: LayerContext): Layer[] {
  const knn = ctx.state.knn;
  if (!knn) return [];
  const { origin, result } = knn;
  const rows = Array.from({ length: result.length }, (_, i) => ({
    id: result.id[i]!,
    position: [result.lng[i]!, result.lat[i]!] as [number, number],
    distance: result.distance_m[i]!,
    rank: i + 1,
    index: i,
  }));
  return [
    new LineLayer<(typeof rows)[number]>({
      id: 'knn-lines',
      data: rows,
      getSourcePosition: () => origin,
      getTargetPosition: (d) => d.position,
      getColor: [...KNN_COLOR.slice(0, 3), 200] as RGBA,
      getWidth: 1.5,
      widthUnits: 'pixels',
    }),
    new ScatterplotLayer<(typeof rows)[number]>({
      id: 'knn-neighbours',
      data: rows,
      getPosition: (d) => d.position,
      getFillColor: (d) => ctx.colors.get(result.dataset[d.index]!) ?? KNN_COLOR,
      getLineColor: [252, 252, 251, 255],
      stroked: true,
      lineWidthMinPixels: 2,
      getRadius: 6,
      radiusUnits: 'pixels',
      billboard: true,
      pickable: true,
      updateTriggers: { getFillColor: [ctx.colors] },
    }),
    new ScatterplotLayer({
      id: 'knn-origin',
      data: [origin],
      getPosition: (d: [number, number]) => d,
      getFillColor: [11, 11, 11, 255],
      getLineColor: [252, 252, 251, 255],
      stroked: true,
      lineWidthMinPixels: 2,
      getRadius: 7,
      radiusUnits: 'pixels',
      billboard: true,
    }),
  ];
}

export function buildLayers(ctx: LayerContext): Layer[] {
  return [zonesLayer(ctx), tileLayer(ctx, 'density'), tileLayer(ctx, 'static'), tileLayer(ctx, 'live'), planLayer(ctx), ...knnLayers(ctx)].filter((l): l is Layer => l !== null);
}

const fmt = (n: number) => n.toLocaleString('en-US');
const esc = (s: string) => s.replace(/[&<>"]/g, (c) => `&#${c.charCodeAt(0)};`);
const row = (k: string, v: string) => `<div><span class="tt-k">${k}</span> ${v}</div>`;

/** Tooltip rows for one object of a points or kNN batch: dataset, kind, label, updated_at, attrs. */
export function objectTooltipRows(
  b: ObjectAttributes & { speed?: Float32Array; heading?: Float32Array },
  i: number,
  datasets: readonly DatasetInfo[] | null,
  nowMs = Date.now(),
  colors?: ReadonlyMap<number, RGBA>,
): string {
  const ds = datasets?.find((d) => d.id === b.dataset[i]);
  const c = colors?.get(b.dataset[i]!);
  const swatch = c ? `<span class="tt-swatch" style="background: ${cssColor(c)}"></span>` : '';
  const out = [row('Dataset', swatch + esc(ds ? datasetTitle(ds) : `#${b.dataset[i]}`))];
  if (b.kind[i]) out.push(row('Kind', esc(b.kind[i]!)));
  if (b.route[i]) out.push(row('Route / label', esc(b.route[i]!)));
  const ts = b.updated_at[i]!;
  if (ts > 0) out.push(row('Updated', `${relativeTime(ts, nowMs)} <span class="tt-k">(${new Date(ts * 1000).toISOString().slice(0, 16).replace('T', ' ')} UTC)</span>`));
  const attrs = ds?.attrs ?? ['', ''];
  if (attrs[0]) out.push(row(esc(attrs[0]), fmt(b.attr1[i]!)));
  if (attrs[1]) out.push(row(esc(attrs[1]), fmt(b.attr2[i]!)));
  if (b.speed && b.speed[i]! > 0) out.push(row('Speed / heading', `${b.speed[i]!.toFixed(1)} m/s · ${b.heading![i]!.toFixed(0)}°`));
  return out.join('');
}

/** Tooltip text for hovered objects, or null. */
export function tooltip(info: PickingInfo, state: AppState, colors?: ReadonlyMap<number, RGBA>, liveIds?: ReadonlySet<number>): { html: string } | null {
  const { layer, object, index } = info;
  if (!layer) return null;
  const id = layer.id;
  if (id === 'zones' && object) {
    const p = (object as Feature<Polygon, ZoneProperties>).properties;
    const count = state.zoneCounts?.byZone.get(p.zone_id) ?? 0;
    return { html: `<b>${esc(p.name)}</b>${row('Borough', esc(p.borough))}${row('Objects in view', fmt(count))}` };
  }
  if (id === 'plan' && object) {
    const c = object as { token: string; level: number; range: number };
    const r = state.plan?.ranges[c.range];
    return {
      html: `<b>Range ${c.range}</b>${row('Cell', `${c.token} (L${c.level})`)}${r ? row('Scanned / returned', `${fmt(r.scanned)} / ${fmt(r.returned)}`) : ''}`,
    };
  }
  if (id === 'knn-neighbours' && object) {
    const d = object as { id: number; distance: number; rank: number; index: number };
    const r = state.knn?.result as KnnBatch;
    return {
      html: `<b>#${d.rank} nearest · object ${d.id}</b>${row('Distance', `${d.distance.toFixed(1)} m`)}${objectTooltipRows(r, d.index, state.datasets, Date.now(), colors)}`,
    };
  }
  // Tile sublayers bubble up as the TileLayer; the tile's content says what was picked.
  const content = (info as PickingInfo & { tile?: { content?: TileData | null } }).tile?.content;
  if (id === 'density-tiles' && content?.density && object) {
    const d = object as { token: string; count: number };
    return { html: `<b>${fmt(d.count)} objects</b>${row('Cell', `${d.token} (L${content.level})`)}` };
  }
  const sub = info.sourceLayer?.id ?? '';
  const pass = id === PASS_IDS.live ? 'live' : id === PASS_IDS.static ? 'still' : null;
  const b = pass && content?.points && liveIds ? splitLive(content.points, liveIds)[pass] : null;
  if (b && index >= 0 && /-(points|vehicles|markers|model-\w+)$/.test(sub)) {
    const pictures = cachedPictureData(b);
    const i = pictures ? pickedRow(pictures, sub, index) : sub.endsWith('-points') ? index : -1;
    if (i < 0 || i >= b.length) return null;
    const v = pictures?.variants[i];
    const drawn = v ? row('Drawn as', esc(VARIANT_LABELS[v])) : '';
    return { html: `<b>Object ${b.id[i]}</b>${objectTooltipRows(b, i, state.datasets, Date.now(), colors)}${drawn}` };
  }
  return null;
}
