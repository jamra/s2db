import { WebMercatorViewport } from '@deck.gl/core';
import type { Map as MapLibreMap } from 'maplibre-gl';

/** The map's current camera as a deck.gl viewport (what the interleaved overlay renders with). */
export function viewportOf(map: MapLibreMap): WebMercatorViewport {
  const canvas = map.getCanvas();
  const { lng, lat } = map.getCenter();
  const fov = map.getVerticalFieldOfView();
  return new WebMercatorViewport({
    width: canvas.clientWidth,
    height: canvas.clientHeight,
    longitude: ((lng + 540) % 360) - 180,
    latitude: lat,
    zoom: map.getZoom(),
    pitch: map.getPitch(),
    bearing: map.getBearing(),
    fovy: fov,
  });
}
