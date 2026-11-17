// Picture layers for points batches: vehicles at true scale (metres, rotated by heading, flat
// on the map) with a per-variant minimum pixel size, Citi Bike markers at screen size, and a
// subtle ring around bunched buses. Everything is binary attributes over one shared atlas.
import type { Texture } from '@luma.gl/core';
import { IconLayer, ScatterplotLayer } from '@deck.gl/layers';
import type { Layer } from '@deck.gl/core';
import type { PointsBatch } from '../api/types';
import { iconKey, type IconMapping } from '../icons/atlas';
import { MARKER_PX, VEHICLES, drawnHeading, isVehicle, variantFor, type Variant, type VehicleVariant } from '../icons/variants';
import type { RGBA } from './palette';

const DECL = 'in float instanceSizes;';
const CLAMP = 'icon.sizeMinPixels, icon.sizeMaxPixels';

/**
 * IconLayer's vertex shader clamps every icon to one `sizeMinPixels`; give each instance its
 * own minimum instead, so a zoomed-out taxi stays smaller than a bus and a bus smaller than
 * a ship. Throws if deck.gl's shader no longer has the expected lines.
 */
export function patchIconShader(vs: string): string {
  if (!vs.includes(DECL) || !vs.includes(CLAMP)) throw new Error('IconLayer vertex shader changed: cannot add per-instance min pixels');
  return vs.replace(DECL, `${DECL}\nin float instanceMinPixels;`).replace(CLAMP, 'max(icon.sizeMinPixels, instanceMinPixels), icon.sizeMaxPixels');
}

type MinPixelsProps = { getMinPixels?: number | ((d: unknown, info: { index: number }) => number) };

/** IconLayer with a per-instance minimum size in pixels (`getMinPixels`). */
export class VehicleIconLayer<D = unknown> extends IconLayer<D, MinPixelsProps> {
  static override layerName = 'VehicleIconLayer';
  // deck.gl merges defaultProps along the class chain; the cast only satisfies the typings.
  static override defaultProps = { getMinPixels: { type: 'accessor', value: 0 } } as unknown as typeof IconLayer.defaultProps;

  override getShaders() {
    const shaders = super.getShaders();
    return { ...shaders, vs: patchIconShader(shaders.vs as string) };
  }

  override initializeState() {
    super.initializeState();
    this.getAttributeManager()!.addInstanced({
      instanceMinPixels: { size: 1, accessor: 'getMinPixels', defaultValue: 0 },
    });
  }
}

/** Per-batch data for the picture layers; `*Rows` map a sub-layer index back to the batch row. */
export type PictureData = {
  variants: (Variant | null)[];
  dotRows: Uint32Array;
  vehicles: { rows: Uint32Array; keys: string[]; positions: Float64Array; sizes: Float32Array; angles: Float32Array; minPx: Float32Array };
  markers: { rows: Uint32Array; keys: string[]; positions: Float64Array };
  bunched: Float64Array;
};

const cache = new WeakMap<PointsBatch, { names: ReadonlyMap<number, string>; data: PictureData }>();

/**
 * Split a batch into objects drawn as pictures (vehicles and markers) and plain dots, and
 * build their attributes. Vehicles are ordered ships → road → aircraft so aircraft draw on top.
 * `names` maps the dataset column to dataset names.
 */
export function pictureData(b: PointsBatch, names: ReadonlyMap<number, string>): PictureData {
  const hit = cache.get(b);
  if (hit && hit.names === names) return hit.data;
  const variants: (Variant | null)[] = new Array(b.length);
  const dots: number[] = [];
  const veh: number[] = [];
  const mk: number[] = [];
  const bunched: number[] = [];
  for (let i = 0; i < b.length; i++) {
    const name = names.get(b.dataset[i]!) ?? '';
    const v = variantFor(name, b.kind[i]!, b.route[i]!, b.attr1[i]!, b.attr2[i]!, b.speed[i]!);
    variants[i] = v;
    if (v === null) dots.push(i);
    else if (isVehicle(v)) veh.push(i);
    else mk.push(i);
    if (name === 'mta_bus' && b.attr1[i]! >= 1) bunched.push(b.lng[i]!, b.lat[i]!);
  }
  veh.sort((x, y) => VEHICLES[variants[x] as VehicleVariant].layer - VEHICLES[variants[y] as VehicleVariant].layer || x - y);
  const n = veh.length;
  const vehicles = {
    rows: Uint32Array.from(veh),
    keys: new Array<string>(n),
    positions: new Float64Array(2 * n),
    sizes: new Float32Array(n),
    angles: new Float32Array(n),
    minPx: new Float32Array(n),
  };
  veh.forEach((i, k) => {
    const v = variants[i] as VehicleVariant;
    const spec = VEHICLES[v];
    vehicles.keys[k] = iconKey(v, b.route[i]!);
    vehicles.positions[2 * k] = b.lng[i]!;
    vehicles.positions[2 * k + 1] = b.lat[i]!;
    vehicles.sizes[k] = spec.length; // icon height = length (nose up)
    // IconLayer angles are counter-clockwise; headings are clockwise from north.
    vehicles.angles[k] = -drawnHeading(v, b.heading[i]!, b.speed[i]!);
    vehicles.minPx[k] = spec.minPx;
  });
  const markers = { rows: Uint32Array.from(mk), keys: mk.map((i) => variants[i]!), positions: new Float64Array(2 * mk.length) };
  mk.forEach((i, k) => {
    markers.positions[2 * k] = b.lng[i]!;
    markers.positions[2 * k + 1] = b.lat[i]!;
  });
  const data: PictureData = { variants, dotRows: Uint32Array.from(dots), vehicles, markers, bunched: Float64Array.from(bunched) };
  cache.set(b, { names, data });
  return data;
}

/** Picture data already built for a batch (tooltips), or null. */
export function cachedPictureData(b: PointsBatch): PictureData | null {
  return cache.get(b)?.data ?? null;
}

const BUNCHED_COLOR: RGBA = [235, 104, 52, 255];

/** Bunched-bus rings, vehicles and markers for one tile (empty layers are skipped). */
export function pictureLayers(id: string, p: PictureData, atlas: { texture: Texture; mapping: IconMapping }): Layer[] {
  const out: Layer[] = [];
  if (p.bunched.length) {
    out.push(
      new ScatterplotLayer({
        id: `${id}-bunched`,
        data: { length: p.bunched.length / 2, attributes: { getPosition: { value: p.bunched, size: 2 } } },
        getRadius: 8,
        radiusUnits: 'meters',
        radiusMinPixels: 9,
        getFillColor: [BUNCHED_COLOR[0], BUNCHED_COLOR[1], BUNCHED_COLOR[2], 28],
        getLineColor: [BUNCHED_COLOR[0], BUNCHED_COLOR[1], BUNCHED_COLOR[2], 170],
        stroked: true,
        lineWidthUnits: 'pixels',
        getLineWidth: 1.5,
      }),
    );
  }
  const v = p.vehicles;
  if (v.rows.length) {
    out.push(
      new VehicleIconLayer({
        id: `${id}-vehicles`,
        data: {
          length: v.rows.length,
          attributes: {
            getPosition: { value: v.positions, size: 2 },
            getSize: { value: v.sizes, size: 1 },
            getAngle: { value: v.angles, size: 1 },
            getMinPixels: { value: v.minPx, size: 1 },
          },
        },
        iconAtlas: atlas.texture,
        iconMapping: atlas.mapping,
        getIcon: (_: unknown, { index }: { index: number }) => v.keys[index]!,
        sizeUnits: 'meters',
        billboard: false,
        alphaCutoff: 0.02,
        pickable: true,
      } as ConstructorParameters<typeof VehicleIconLayer>[0]),
    );
  }
  const m = p.markers;
  if (m.rows.length) {
    out.push(
      new IconLayer({
        id: `${id}-markers`,
        data: { length: m.rows.length, attributes: { getPosition: { value: m.positions, size: 2 } } },
        iconAtlas: atlas.texture,
        iconMapping: atlas.mapping,
        getIcon: (_: unknown, { index }: { index: number }) => m.keys[index]!,
        getSize: (_: unknown, { index }: { index: number }) => (m.keys[index] === 'ebike' ? MARKER_PX.ebike : MARKER_PX.station),
        sizeUnits: 'pixels',
        pickable: true,
      } as ConstructorParameters<typeof IconLayer>[0]),
    );
  }
  return out;
}

/** The batch row behind a picked sub-layer index, or -1. */
export function pickedRow(p: PictureData, layerId: string, index: number): number {
  const rows = layerId.endsWith('-vehicles') ? p.vehicles.rows : layerId.endsWith('-markers') ? p.markers.rows : layerId.endsWith('-points') ? p.dotRows : null;
  return rows && index >= 0 && index < rows.length ? rows[index]! : -1;
}
