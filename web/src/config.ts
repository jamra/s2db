import type { StyleSpecification } from 'maplibre-gl';

/** Basemap style (OpenFreeMap hosted, no API key). */
export const STYLE_URL = 'https://tiles.openfreemap.org/styles/positron';

/** Used when STYLE_URL cannot be reached (offline, blocked): a plain background. */
export const FALLBACK_STYLE: StyleSpecification = {
  version: 8,
  sources: {},
  layers: [{ id: 'background', type: 'background', paint: { 'background-color': '#f2f1ed' } }],
};

export const INITIAL_VIEW = { center: [-73.94, 40.72] as [number, number], zoom: 10.3, pitch: 0, bearing: 0 };

/** Right-drag (or Ctrl-drag, or two-finger drag) tilts the map up to this many degrees. */
export const MAX_PITCH = 70;

/** Debounce for viewport queries (plan, zone counts) after the map stops moving. */
export const VIEWPORT_DEBOUNCE_MS = 250;
export const INFO_POLL_MS = 2000;
