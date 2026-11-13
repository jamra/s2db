// deck.gl layers. @deck.gl/geo-layers is loaded lazily by main.ts and passed in as `geo`.
import type { Layer, PickingInfo } from '@deck.gl/core';
import type * as GeoLayers from '@deck.gl/geo-layers';
import type { _Tileset2DProps } from '@deck.gl/geo-layers';
type RefinementStrategyFunction = Extract<NonNullable<_Tileset2DProps['refinementStrategy']>, (...args: never[]) => void>;
import { GeoJsonLayer, LineLayer, ScatterplotLayer } from '@deck.gl/layers';
import type { Feature, Geometry, Polygon } from 'geojson';
import type { PointsBatch, Rect, ZoneProperties } from '../api/types';
import type { AppState } from '../state';
import { keepContentRefinement } from '../tiles/refinement';
import type { DensityTile, PointsTile, TileData } from '../tiles/loader';
import { BLUE_RAMP, CATEGORICAL, KNN_COLOR, ORANGE_RAMP, POINT_COLOR, logScale, rampColor, type RGBA } from './palette';

export type GeoModule = typeof GeoLayers;

/** Running max count per S2 level, so every tile at a level shares one colour scale. */
export class DensityScale {
  private max = new Map<number, number>();

  /** Returns true if this tile raised the max for its level (colours must be refreshed). */
  observe(tile: DensityTile): boolean {
    let m = 0;
    for (const c of tile.counts) if (c > m) m = c;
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

type PointAttributes = { positions: Float64Array; tickTargets: Float64Array };
const pointAttrCache = new WeakMap<PointsBatch, PointAttributes>();

/** Interleaved positions straight from the Arrow lng/lat columns, plus heading-tick endpoints. */
export function pointAttributes(b: PointsBatch, tickMeters = 30): PointAttributes {
  let a = pointAttrCache.get(b);
  if (a) return a;
  const positions = new Float64Array(b.length * 2);
  const tickTargets = new Float64Array(b.length * 2);
  for (let i = 0; i < b.length; i++) {
    const lng = b.lng[i]!;
    const lat = b.lat[i]!;
    const rad = (b.heading[i]! * Math.PI) / 180;
    positions[2 * i] = lng;
    positions[2 * i + 1] = lat;
    tickTargets[2 * i] = lng + (Math.sin(rad) * tickMeters) / (111_320 * Math.cos((lat * Math.PI) / 180));
    tickTargets[2 * i + 1] = lat + (Math.cos(rad) * tickMeters) / 111_320;
  }
  a = { positions, tickTargets };
  pointAttrCache.set(b, a);
  return a;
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
  tileVersion: number;
  densityScale: DensityScale;
  /** Bumped whenever DensityScale grows, to recolour already-loaded tiles. */
  scaleVersion: number;
  onTileLoaded: (data: TileData) => void;
  onTileError: (err: unknown) => void;
  extent: Rect | null;
  beforeId?: string;
};

function densitySubLayer(ctx: LayerContext, id: string, data: DensityTile): Layer {
  const { geo, densityScale } = ctx;
  const max = densityScale.maxFor(data.level);
  const cells = data.tokens.map((token, i) => ({ token, count: data.counts[i]! }));
  return new geo.S2Layer<{ token: string; count: number }>({
    id,
    data: cells,
    getS2Token: (d) => d.token,
    getFillColor: (d) => rampColor(BLUE_RAMP, logScale(d.count, max), 190),
    stroked: false,
    filled: true,
    pickable: true,
    updateTriggers: { getFillColor: [ctx.scaleVersion, max] },
  });
}

function pointsSubLayers(id: string, data: PointsTile): Layer[] {
  const b = data.points;
  const { positions, tickTargets } = pointAttributes(b);
  return [
    new LineLayer({
      id: `${id}-heading`,
      data: { length: b.length, attributes: { getSourcePosition: { value: positions, size: 2 }, getTargetPosition: { value: tickTargets, size: 2 } } },
      getColor: [...POINT_COLOR.slice(0, 3), 160] as RGBA,
      getWidth: 1.5,
      widthUnits: 'pixels',
    }),
    new ScatterplotLayer({
      id,
      data: { length: b.length, attributes: { getPosition: { value: positions, size: 2 } } },
      getFillColor: POINT_COLOR,
      getLineColor: [252, 252, 251, 255],
      stroked: true,
      lineWidthMinPixels: 1,
      getRadius: 3.5,
      radiusUnits: 'pixels',
      pickable: true,
    }),
  ];
}

function tileLayer(ctx: LayerContext): Layer | null {
  const { density, points } = ctx.state.toggles;
  if (!density && !points) return null;
  const { geo } = ctx;
  return new geo.TileLayer<TileData>({
    id: 'live-tiles',
    ...under(ctx),
    getTileData: ctx.getTileData,
    extent: ctx.extent ? [ctx.extent.west, ctx.extent.south, ctx.extent.east, ctx.extent.north] : undefined,
    minZoom: 0,
    maxZoom: 16,
    tileSize: 256,
    maxRequests: 64, // TileLoader batches tiles itself; let them all through in one frame
    refinementStrategy: keepContentRefinement as RefinementStrategyFunction,
    updateTriggers: { getTileData: [ctx.tileVersion, ctx.state.maxCells], renderSubLayers: [ctx.scaleVersion, density, points] },
    onTileLoad: (tile) => {
      if (tile.content) ctx.onTileLoaded(tile.content);
    },
    onTileError: ctx.onTileError,
    renderSubLayers: (props) => {
      const data = props.data as TileData | null;
      if (!data) return null;
      if (data.kind === 'density') return density ? densitySubLayer(ctx, `${props.id}-density`, data) : null;
      return points ? pointsSubLayers(`${props.id}-points`, data) : null;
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
      getFillColor: KNN_COLOR,
      getLineColor: [252, 252, 251, 255],
      stroked: true,
      lineWidthMinPixels: 2,
      getRadius: 6,
      radiusUnits: 'pixels',
      pickable: true,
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
    }),
  ];
}

export function buildLayers(ctx: LayerContext): Layer[] {
  return [zonesLayer(ctx), tileLayer(ctx), planLayer(ctx), ...knnLayers(ctx)].filter((l): l is Layer => l !== null);
}

const fmt = (n: number) => n.toLocaleString('en-US');

/** Tooltip text for hovered objects, or null. */
export function tooltip(info: PickingInfo, state: AppState): { html: string } | null {
  const { layer, object, index } = info;
  if (!layer) return null;
  const id = layer.id;
  const row = (k: string, v: string) => `<div><span class="tt-k">${k}</span> ${v}</div>`;
  const esc = (s: string) => s.replace(/[&<>"]/g, (c) => `&#${c.charCodeAt(0)};`);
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
    const d = object as { id: number; distance: number; rank: number };
    return { html: `<b>#${d.rank} nearest</b>${row('Object', String(d.id))}${row('Distance', `${d.distance.toFixed(1)} m`)}` };
  }
  // Tile sublayers bubble up as the TileLayer; the tile's content says what was picked.
  const content = (info as PickingInfo & { tile?: { content?: TileData | null } }).tile?.content;
  if (id === 'live-tiles' && content?.kind === 'density' && object) {
    const d = object as { token: string; count: number };
    return { html: `<b>${fmt(d.count)} objects</b>${row('Cell', `${d.token} (L${content.level})`)}` };
  }
  if (id === 'live-tiles' && content?.kind === 'points' && index >= 0 && info.sourceLayer?.id.endsWith('-points')) {
    const b = content.points;
    if (index >= b.length) return null;
    return {
      html: `<b>Object ${b.id[index]}</b>${row('Heading', `${b.heading[index]!.toFixed(0)}°`)}${row('Speed', `${b.speed[index]!.toFixed(1)} m/s`)}`,
    };
  }
  return null;
}
