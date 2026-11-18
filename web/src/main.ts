import { AmbientLight, DirectionalLight, LightingEffect } from '@deck.gl/core';
import { MapboxOverlay } from '@deck.gl/mapbox';
import * as maplibregl from 'maplibre-gl';
import 'maplibre-gl/dist/maplibre-gl.css';
// MapLibre 6 resolves its worker relative to its own module URL, which breaks once Vite
// pre-bundles or chunks it; hand it the (self-contained) worker file explicitly.
import maplibreWorkerUrl from 'maplibre-gl/dist/maplibre-gl-worker.mjs?url';
import './style.css';
import { ApiError, S2dbClient } from './api/client';
import { FALLBACK_STYLE, INFO_POLL_MS, INITIAL_VIEW, MAX_PITCH, STYLE_URL, VIEWPORT_DEBOUNCE_MS } from './config';
import { BUILDING_LIGHT, buildingExtrusionLayer } from './map/buildings';
import { viewportOf } from './map/camera';
import { installDeckTransformShim } from './map/maplibre-compat';
import { DensityScale, buildLayers, tooltip, type GeoModule } from './layers';
import {
  allGroups,
  colorsById,
  planFilter,
  queryParts,
  setFlag,
  setKindShown,
  staticSignature,
  syncSelection,
  type QueryPart,
} from './datasets';
import type { RGBA } from './layers/palette';
import { initialState, mergeNearest, zoneCountsFrom } from './state';
import { footprintRect, mapZoomToTileZ, zoomToLevel } from './tiles/geometry';
import { TileLoader, type TileData, type TilePart } from './tiles/loader';
import { RefreshClock } from './tiles/refresh';
import { Panel } from './ui/panel';
import { getAtlas, type IconMapping } from './icons/atlas';
import { MODEL_OF, modelVariantsAt } from './icons/models';
import { loadVehicleModels, type VehicleModels } from './layers/model-assets';
import type { VehicleVariant } from './icons/variants';
import { ALL_VARIANTS } from './icons/variants';
import type { Device, Texture } from '@luma.gl/core';

maplibregl.setWorkerUrl(maplibreWorkerUrl);

const client = new S2dbClient();
const state = initialState();
const clock = new RefreshClock();
const densityScale = new DensityScale();
let scaleVersion = 0;
let geo: GeoModule | null = null;
let beforeId: string | undefined;
let colors: ReadonlyMap<number, RGBA> = new Map();
let names: ReadonlyMap<number, string> = new Map();
let liveIds: ReadonlySet<number> = new Set();
let atlas: { texture: Texture; mapping: IconMapping } | null = null;
let models: VehicleModels | null = null;
let modelVariants: ReadonlySet<VehicleVariant> = new Set();
let datasetsError: string | null = null;
let lastStaticSig = '';

const countLevels = () => state.info?.count_levels ?? ([2, 16] as const);
const loader = new TileLoader(client, { countLevels });

function reportError(err: unknown): void {
  if ((err as Error)?.name === 'AbortError') return;
  console.error(err);
  state.error =
    err instanceof ApiError ? { message: err.message, unreachable: err.unreachable } : { message: String((err as Error)?.message ?? err), unreachable: false };
  scheduleRender();
}

async function resolveStyle(): Promise<string | typeof FALLBACK_STYLE> {
  try {
    const res = await fetch(STYLE_URL, { signal: AbortSignal.timeout(4000) });
    if (res.ok) return STYLE_URL;
  } catch {
    /* fall through */
  }
  console.warn(`Basemap style ${STYLE_URL} unreachable; using a plain background.`);
  return FALLBACK_STYLE;
}

/** The current dataset selection as independently refreshed parts (live / static). */
function currentParts(): QueryPart[] {
  return queryParts(state.datasets, state.selection);
}

const hasLive = (parts: QueryPart[]) => parts.some((p) => p.live);

/** Tile query parts: live parts are keyed by the refresh clock, static ones by staticVersion. */
function tileParts(parts: QueryPart[]): TilePart[] {
  return parts.map((p) => ({
    key: `${p.live ? `L${clock.version}` : `S${state.staticVersion}`}:${JSON.stringify(p.groups)}`,
    live: p.live,
    datasets: p.datasets,
    groups: p.groups,
  }));
}

/** Re-run everything that depends on the dataset selection. */
function selectionChanged(): void {
  lastStaticSig = staticSignature(state.datasets);
  scheduleViewportQueries(0);
  if (state.knn) void runKnn(state.knn.origin);
  scheduleRender();
}

const panel = new Panel(document.getElementById('app')!, state, {
  onDataset: (name, on) => {
    state.selection.enabled.set(name, on);
    selectionChanged();
  },
  onKind: (name, kind, shown) => {
    setKindShown(state.selection, name, kind, shown);
    selectionChanged();
  },
  onFlag: (name, flag, on) => {
    setFlag(state.selection, name, flag, on);
    selectionChanged();
  },
  onToggle: (layer, on) => {
    state.toggles[layer] = on;
    if (layer === 'zones' && on) void ensureZones();
    if (layer === 'zones' || layer === 'plan') scheduleViewportQueries(0);
    scheduleRender();
  },
  onMaxCells: (n) => {
    state.maxCells = n;
    scheduleViewportQueries(0);
    scheduleRender();
  },
  onLive: (on) => {
    state.live = on;
    clock.setLive(on);
    scheduleRender();
  },
  onK: (k) => {
    state.k = k;
    if (state.knn) void runKnn(state.knn.origin);
  },
  onClearKnn: () => {
    state.knn = null;
    scheduleRender();
  },
});

// The panel comes first so failures below (no WebGL2, …) are still shown to the user.
let map: maplibregl.Map;
try {
  map = new maplibregl.Map({
    container: 'map',
    style: await resolveStyle(),
    center: INITIAL_VIEW.center,
    zoom: INITIAL_VIEW.zoom,
    pitch: INITIAL_VIEW.pitch,
    bearing: INITIAL_VIEW.bearing,
    maxPitch: MAX_PITCH,
    attributionControl: { compact: true },
  });
} catch (err) {
  state.error = { message: `Cannot create the map: ${(err as Error).message}`, unreachable: false };
  panel.update(state, { densityMax: null });
  throw err;
}
installDeckTransformShim(map);
map.addControl(new maplibregl.NavigationControl({ showCompass: true, visualizePitch: true }), 'top-right');

// A sun in the south-east, matching the basemap's building light (map/buildings.ts), plus
// ambient light so shaded sides are dim, not black. Lights the 3D vehicle models.
const sun = new LightingEffect({
  ambient: new AmbientLight({ color: [255, 255, 255], intensity: 2.2 }),
  sun: new DirectionalLight({ color: [255, 250, 240], intensity: 2.0, direction: [-0.54, 0.46, -0.71] }),
});

const overlay = new MapboxOverlay({
  interleaved: true,
  layers: [],
  effects: [sun],
  getTooltip: (info) => tooltip(info, state, colors, liveIds),
  onDeviceInitialized: (device: Device) => {
    atlas = createAtlasTexture(device);
    scheduleRender();
  },
});
map.addControl(overlay);

// --- rendering --------------------------------------------------------------------

/**
 * Upload the icon atlas once and share the texture with every tile's icon layers (passing
 * the canvas instead would make deck.gl upload a copy per layer).
 */
function createAtlasTexture(device: Device): { texture: Texture; mapping: IconMapping } | null {
  try {
    const { canvas, mapping } = getAtlas(ALL_VARIANTS);
    const texture = device.createTexture({
      data: canvas,
      width: canvas.width,
      height: canvas.height,
      mipLevels: device.getMipLevelCount(canvas.width, canvas.height),
      sampler: { minFilter: 'linear', magFilter: 'linear', mipmapFilter: 'linear', addressModeU: 'clamp-to-edge', addressModeV: 'clamp-to-edge' },
    });
    if (device.type === 'webgl') (texture as Texture & { generateMipmapsWebGL(): void }).generateMipmapsWebGL();
    return { texture, mapping };
  } catch (err) {
    console.error('Icon atlas unavailable; drawing dots.', err);
    return null;
  }
}

let renderQueued = false;
function scheduleRender(): void {
  if (renderQueued) return;
  renderQueued = true;
  requestAnimationFrame(() => {
    renderQueued = false;
    render();
  });
}

function currentDensityLevel(): number {
  const z = Math.min(16, mapZoomToTileZ(map.getZoom()));
  return zoomToLevel(z, map.getCenter().lat, countLevels());
}

/** Variants drawn as 3D models at the map's zoom and latitude, whose model has loaded. */
function currentModelVariants(): ReadonlySet<VehicleVariant> {
  if (!models) return new Set();
  const all = modelVariantsAt(map.getZoom(), map.getCenter().lat);
  return new Set([...all].filter((v) => models![MODEL_OF[v]] !== undefined));
}

function render(): void {
  modelVariants = currentModelVariants();
  if (!map) return void panel.update(state, { densityMax: null, datasetsError });
  if (geo) {
    const parts = tileParts(currentParts());
    const query = { maxCells: state.maxCells, parts };
    overlay.setProps({
      layers: buildLayers({
        geo,
        state,
        // No abort signal on purpose: deck nulls a tile's content when getTileData rejects
        // (including on abort), which would blank a tile mid live-refresh and expose coarse
        // ancestors. Batched requests are shared and keep running anyway, and deck discards
        // results for superseded loads itself.
        getTileData: ({ index }) => loader.load(index, query),
        tileQueryKey: parts.map((p) => p.key).join('|'),
        colors,
        names,
        liveIds,
        atlas,
        models,
        modelVariants,
        densityScale,
        scaleVersion,
        onTileLoaded: (data: TileData) => {
          if (state.error && !state.error.unreachable) state.error = null;
          if (densityScale.observe(data)) {
            scaleVersion++;
            scheduleRender();
          }
        },
        onTileError: reportError,
        extent: state.info?.bounds ?? null,
        beforeId,
      }),
    });
  }
  panel.update(state, { densityMax: state.toggles.density ? densityScale.observedMax(currentDensityLevel()) : null, datasetsError });
}

// --- data -------------------------------------------------------------------------

async function pollInfo(): Promise<void> {
  try {
    const first = state.info === null;
    state.info = await client.info();
    if (state.error?.unreachable) state.error = null;
    if (first) scheduleViewportQueries(0);
  } catch (err) {
    reportError(err);
  }
  scheduleRender();
}

async function pollDatasets(): Promise<void> {
  try {
    const list = await client.datasets();
    const first = state.datasets === null;
    const sig = (l: typeof list) => l.map((d) => `${d.id}:${d.name}:${d.live}`).join();
    const namesChanged = first || sig(list) !== sig(state.datasets!);
    state.datasets = list;
    datasetsError = null;
    const added = syncSelection(state.selection, list);
    if (namesChanged) {
      colors = colorsById(list);
      names = new Map(list.map((d) => [d.id, d.name]));
      liveIds = new Set(list.filter((d) => d.live).map((d) => d.id));
    }
    const staticChanged = staticSignature(list) !== lastStaticSig;
    // A static dataset gained or lost rows: its cached tiles and query results are stale.
    if (staticChanged && !first) state.staticVersion++;
    if (first || added || staticChanged) selectionChanged();
  } catch (err) {
    // A server without /api/datasets still serves every view, unfiltered.
    datasetsError = err instanceof ApiError && err.status === 404 ? 'This server has no /api/datasets (contract v1): showing all objects.' : null;
    if (!datasetsError) reportError(err);
  }
  scheduleRender();
}

let zonesPromise: Promise<void> | null = null;
function ensureZones(): Promise<void> {
  zonesPromise ??= client
    .zones()
    .then((z) => {
      state.zones = z;
      scheduleRender();
    })
    .catch((err: unknown) => {
      zonesPromise = null;
      reportError(err);
    });
  return zonesPromise;
}

let viewportTimer: ReturnType<typeof setTimeout> | null = null;
let viewportAbort: AbortController | null = null;

function scheduleViewportQueries(delay = VIEWPORT_DEBOUNCE_MS): void {
  if (viewportTimer) clearTimeout(viewportTimer);
  viewportTimer = setTimeout(() => void runViewportQueries(), delay);
}

/** Plan (always: it feeds the stats readout) and zone counts (when shown) for the viewport. */
async function runViewportQueries(): Promise<void> {
  viewportAbort?.abort();
  const ac = new AbortController();
  viewportAbort = ac;
  // The ground the (possibly tilted) camera sees, not the bounds out to the horizon.
  const rect = footprintRect(viewportOf(map));
  const parts = currentParts();
  const jobs: Promise<void>[] = [
    // Nothing shown: plan an empty dataset list, so the covering still displays.
    client.plan({ rect, max_cells: state.maxCells, ...(planFilter(parts) ?? { datasets: [] }) }, ac.signal).then((plan) => {
      state.plan = plan;
    }),
  ];
  if (state.toggles.zones) {
    jobs.push(
      Promise.all(allGroups(parts).map((f) => client.zoneCounts({ rect, max_cells: state.maxCells, ...f }, ac.signal))).then((res) => {
        state.zoneCounts = zoneCountsFrom(
          res.map((r) => r.data),
          res[0]?.stats ?? null,
        );
      }),
    );
  }
  try {
    await Promise.all(jobs);
    if (state.error && !state.error.unreachable) state.error = null;
  } catch (err) {
    reportError(err);
  }
  scheduleRender();
}

async function runKnn(origin: [number, number]): Promise<void> {
  try {
    const groups = allGroups(currentParts());
    const res = await Promise.all(groups.map((f) => client.knn({ lng: origin[0], lat: origin[1], k: state.k, ...f })));
    const result = mergeNearest(
      res.map((r) => r.data),
      state.k,
    );
    state.knn = { origin, result, stats: res[0]?.stats ?? null };
  } catch (err) {
    reportError(err);
  }
  scheduleRender();
}

// --- wiring -----------------------------------------------------------------------

map.on('click', (e) => {
  if (!e.originalEvent.altKey) return;
  void runKnn([e.lngLat.lng, e.lngLat.lat]);
});
// Flat pictures swap for 3D models as the zoom crosses a vehicle's threshold, mid-gesture too.
map.on('zoom', () => {
  if (!models) return;
  const next = currentModelVariants();
  if (next.size !== modelVariants.size || [...next].some((v) => !modelVariants.has(v))) scheduleRender();
});
map.on('moveend', () => {
  scheduleViewportQueries();
  scheduleRender(); // legend scale follows the zoom
});
map.on('style.load', () => {
  // Slot data layers under the basemap's labels.
  const style = map.getStyle();
  beforeId = style.layers.find((l) => l.type === 'symbol')?.id;
  const buildings = buildingExtrusionLayer(style);
  if (buildings) {
    map.addLayer(buildings, beforeId);
    map.setLight(BUILDING_LIGHT);
  }
  scheduleRender();
});

clock.onChange(() => {
  // Only live datasets follow the clock; with none shown, nothing needs refetching.
  if (!hasLive(currentParts())) return;
  scheduleRender(); // TileLayer reloads live parts (old content stays until replaced)
  scheduleViewportQueries(0);
  if (state.knn) void runKnn(state.knn.origin);
});
clock.setLive(state.live);

void pollInfo();
void pollDatasets();
setInterval(() => {
  void pollInfo();
  void pollDatasets();
}, INFO_POLL_MS);

void loadVehicleModels().then((m) => {
  models = m;
  scheduleRender();
});

// deck.gl geo-layers (TileLayer, S2Layer) is the largest dependency; load it after the map.
import('@deck.gl/geo-layers')
  .then((mod) => {
    geo = mod;
    scheduleRender();
  })
  .catch(reportError);

// Expose for debugging and browser checks.
Object.assign(window, { s2db: { map, state, loader, clock, overlay, client } });
