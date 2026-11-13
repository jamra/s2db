import type { Map as MapLibreMap } from 'maplibre-gl';

/**
 * @deck.gl/mapbox 9.4 (interleaved MapboxOverlay) reads `map.transform.height` and
 * `map.transform.elevation`, which maplibre-gl 6 no longer exposes (the transform became
 * internal). deck gets near/far planes from MapLibre's render parameters, so those two
 * values are all it needs; rebuild them from public MapLibre API. No-op where `transform`
 * still exists (maplibre-gl ≤ 5), so it can be deleted once deck.gl supports MapLibre 6.
 */
export function installDeckTransformShim(map: MapLibreMap): void {
  if ((map as unknown as { transform?: unknown }).transform !== undefined) return;
  const shim = {
    get height(): number {
      return map.getCanvas().clientHeight;
    },
    get width(): number {
      return map.getCanvas().clientWidth;
    },
    get elevation(): number {
      return map.getCenterElevation?.() ?? 0;
    },
  };
  Object.defineProperty(map, 'transform', { configurable: true, get: () => shim });
}
