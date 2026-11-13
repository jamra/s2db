import { MapboxOverlay } from '@deck.gl/mapbox';
import * as maplibregl from 'maplibre-gl';
import 'maplibre-gl/dist/maplibre-gl.css';
// MapLibre 6 resolves its worker relative to its own module URL, which breaks once Vite
// pre-bundles or chunks it; hand it the (self-contained) worker file explicitly.
import maplibreWorkerUrl from 'maplibre-gl/dist/maplibre-gl-worker.mjs?url';
import './style.css';
import { ApiError, S2dbClient } from './api/client';
import { FALLBACK_STYLE, INFO_POLL_MS, INITIAL_VIEW, STYLE_URL, VIEWPORT_DEBOUNCE_MS } from './config';
import { installDeckTransformShim } from './map/maplibre-compat';
import { DensityScale, buildLayers, tooltip, type GeoModule } from './layers';
import { initialState, zoneCountsFrom } from './state';
import { mapZoomToTileZ, viewportRect, zoomToLevel } from './tiles/geometry';
import { TileLoader, type TileData } from './tiles/loader';
import { RefreshClock } from './tiles/refresh';
import { Panel } from './ui/panel';

maplibregl.setWorkerUrl(maplibreWorkerUrl);

const client = new S2dbClient();
const state = initialState();
const clock = new RefreshClock();
const densityScale = new DensityScale();
let scaleVersion = 0;
let geo: GeoModule | null = null;
let beforeId: string | undefined;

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

const panel = new Panel(document.getElementById('app')!, state, {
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
    attributionControl: { compact: true },
  });
} catch (err) {
  state.error = { message: `Cannot create the map: ${(err as Error).message}`, unreachable: false };
  panel.update(state, { densityMax: null });
  throw err;
}
installDeckTransformShim(map);
map.addControl(new maplibregl.NavigationControl({ showCompass: false }), 'top-right');

const overlay = new MapboxOverlay({
  interleaved: true,
  layers: [],
  getTooltip: (info) => tooltip(info, state),
});
map.addControl(overlay);

// --- rendering --------------------------------------------------------------------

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

function render(): void {
  if (!map) return void panel.update(state, { densityMax: null });
  if (geo) {
    overlay.setProps({
      layers: buildLayers({
        geo,
        state,
        // No abort signal on purpose: deck nulls a tile's content when getTileData rejects
        // (including on abort), which would blank a tile mid live-refresh and expose coarse
        // ancestors. Batched requests are shared and keep running anyway, and deck discards
        // results for superseded loads itself.
        getTileData: ({ index }) => loader.load(index, { maxCells: state.maxCells, version: clock.version }),
        tileVersion: clock.version,
        densityScale,
        scaleVersion,
        onTileLoaded: (data: TileData) => {
          if (state.error && !state.error.unreachable) state.error = null;
          if (data.kind === 'density' && densityScale.observe(data)) {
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
  panel.update(state, { densityMax: state.toggles.density ? densityScale.observedMax(currentDensityLevel()) : null });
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
  const b = map.getBounds();
  const rect = viewportRect(b.getWest(), b.getSouth(), b.getEast(), b.getNorth());
  const jobs: Promise<void>[] = [
    client.plan({ rect, max_cells: state.maxCells }, ac.signal).then((plan) => {
      state.plan = plan;
    }),
  ];
  if (state.toggles.zones) {
    jobs.push(
      client.zoneCounts({ rect, max_cells: state.maxCells }, ac.signal).then(({ data, stats }) => {
        state.zoneCounts = zoneCountsFrom(data, stats);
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
    const { data, stats } = await client.knn({ lng: origin[0], lat: origin[1], k: state.k });
    state.knn = { origin, result: data, stats };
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
map.on('moveend', () => {
  scheduleViewportQueries();
  scheduleRender(); // legend scale follows the zoom
});
map.on('style.load', () => {
  // Slot data layers under the basemap's labels.
  beforeId = map.getStyle().layers.find((l) => l.type === 'symbol')?.id;
  scheduleRender();
});

clock.onChange(() => {
  scheduleRender(); // TileLayer reloads every tile (old content stays until replaced)
  scheduleViewportQueries(0);
  if (state.knn) void runKnn(state.knn.origin);
});
clock.setLive(state.live);

void pollInfo();
setInterval(() => void pollInfo(), INFO_POLL_MS);

// deck.gl geo-layers (TileLayer, S2Layer) is the largest dependency; load it after the map.
import('@deck.gl/geo-layers')
  .then((mod) => {
    geo = mod;
    scheduleRender();
  })
  .catch(reportError);

// Expose for debugging and browser checks.
Object.assign(window, { s2db: { map, state, loader, clock } });
