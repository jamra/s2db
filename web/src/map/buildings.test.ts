import type { StyleSpecification } from 'maplibre-gl';
import { describe, expect, it } from 'vitest';
import { FALLBACK_STYLE } from '../config';
import { BUILDINGS_LAYER_ID, buildingExtrusionLayer } from './buildings';

const positronLike = {
  version: 8,
  sources: { openmaptiles: { type: 'vector', url: 'https://tiles.example/planet' } },
  layers: [
    { id: 'background', type: 'background', paint: {} },
    { id: 'water', type: 'fill', source: 'openmaptiles', 'source-layer': 'water' },
    { id: 'building', type: 'fill', source: 'openmaptiles', 'source-layer': 'building', minzoom: 12 },
    { id: 'label', type: 'symbol', source: 'openmaptiles', 'source-layer': 'place' },
  ],
} as StyleSpecification;

describe('buildingExtrusionLayer', () => {
  it('extrudes the style’s building footprints from their own vector source', () => {
    const l = buildingExtrusionLayer(positronLike)!;
    expect(l).toMatchObject({ id: BUILDINGS_LAYER_ID, type: 'fill-extrusion', source: 'openmaptiles', 'source-layer': 'building' });
    expect(JSON.stringify(l.paint)).toContain('render_height');
    expect(JSON.stringify(l.paint)).toContain('render_min_height');
    expect(l.minzoom).toBeGreaterThanOrEqual(13); // the tiles have no buildings below z13
  });

  it('skips the plain fallback style and styles that already extrude', () => {
    expect(buildingExtrusionLayer(FALLBACK_STYLE)).toBeNull();
    const once = buildingExtrusionLayer(positronLike)!;
    expect(buildingExtrusionLayer({ ...positronLike, layers: [...positronLike.layers, once] })).toBeNull();
  });
});
