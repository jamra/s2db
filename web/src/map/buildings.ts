import type { ExpressionSpecification, FillExtrusionLayerSpecification, LightSpecification, StyleSpecification } from 'maplibre-gl';

export const BUILDINGS_LAYER_ID = 'building-3d';

/** OpenMapTiles' building layer starts at z13; heights fade in so the flat footprints do not pop. */
const MIN_ZOOM = 13;
const FULL_HEIGHT_ZOOM = 14.5;
/** Footprints without a height (render_height is missing or 0) become low boxes rather than vanish. */
const DEFAULT_HEIGHT_M = 5;

const fadeIn = (metres: ExpressionSpecification): ExpressionSpecification => ['interpolate', ['linear'], ['zoom'], MIN_ZOOM, 0, FULL_HEIGHT_ZOOM, metres];

/** Soft key light from the south-east above, so walls facing it are lighter than the ones facing away. */
export const BUILDING_LIGHT: LightSpecification = { anchor: 'map', color: '#ffffff', intensity: 0.55, position: [1.5, 130, 45] };

/**
 * A fill-extrusion layer for the style's flat `building` footprints (OpenMapTiles schema:
 * `render_height`, `render_min_height`, `hide_3d`), reusing their vector source. Null if the
 * style has no such layer (the plain fallback background) or already extrudes buildings.
 */
export function buildingExtrusionLayer(style: Pick<StyleSpecification, 'layers'>): FillExtrusionLayerSpecification | null {
  if (style.layers.some((l) => l.id === BUILDINGS_LAYER_ID || l.type === 'fill-extrusion')) return null;
  const flat = style.layers.find((l) => l.type === 'fill' && 'source-layer' in l && l['source-layer'] === 'building');
  if (!flat || flat.type !== 'fill' || !flat.source) return null;
  const height: ExpressionSpecification = ['case', ['>', ['coalesce', ['get', 'render_height'], 0], 0], ['get', 'render_height'], DEFAULT_HEIGHT_M];
  return {
    id: BUILDINGS_LAYER_ID,
    type: 'fill-extrusion',
    source: flat.source,
    'source-layer': 'building',
    minzoom: MIN_ZOOM,
    filter: ['!=', ['get', 'hide_3d'], true],
    paint: {
      'fill-extrusion-color': 'rgb(226, 226, 221)',
      'fill-extrusion-height': fadeIn(height),
      'fill-extrusion-base': fadeIn(['coalesce', ['get', 'render_min_height'], 0]),
      'fill-extrusion-vertical-gradient': true,
      'fill-extrusion-opacity': 1,
    },
  };
}
