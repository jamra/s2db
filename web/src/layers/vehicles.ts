// Picture layers for points batches: vehicles at true scale (metres, rotated by heading) with a
// per-variant minimum pixel size, Citi Bike markers at screen size, and a subtle ring around
// bunched buses. Vehicles are flat pictures from one shared atlas when small on screen and 3D
// models (one ScenegraphLayer per model type, shared glTF) once they are big enough; aircraft
// sit at their altitude with a thin line down to the ground.
import type { Texture } from '@luma.gl/core';
import { IconLayer, LineLayer, ScatterplotLayer } from '@deck.gl/layers';
import { ScenegraphLayer } from '@deck.gl/mesh-layers';
import type { Layer } from '@deck.gl/core';
import type { PointsBatch } from '../api/types';
import { iconKey, type IconMapping } from '../icons/atlas';
import { MODEL_OF, modelOrientation, modelScale, modelTint, variantSetKey, type ModelName } from '../icons/models';
import { MARKER_PX, VEHICLES, altitudeM, drawnHeading, isVehicle, variantFor, type Variant, type VehicleVariant } from '../icons/variants';
import type { RGBA } from './palette';
import type { VehicleModels } from './model-assets';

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

/** A thin line from an aircraft down to the ground is drawn above this altitude, metres. */
export const STEM_MIN_ALTITUDE_M = 15;

/** The instances of one 3D model type in a batch. */
export type ModelInstances = {
  name: ModelName;
  rows: Uint32Array;
  /** lng, lat, metres above ground. */
  positions: Float64Array;
  headings: Float32Array;
  /** Scale along the model's axes, metres (see `modelScale`). */
  scales: Float32Array;
  colors: Uint8Array;
};

/**
 * Per-batch data for the picture layers; `*Rows` map a sub-layer index back to the batch row.
 * Vehicles are either flat pictures (`vehicles`) or 3D models (`models`) depending on which
 * variants `pictureData` was asked to draw as models.
 */
export type PictureData = {
  variants: (Variant | null)[];
  dotRows: Uint32Array;
  vehicles: { rows: Uint32Array; keys: string[]; positions: Float64Array; sizes: Float32Array; angles: Float32Array; minPx: Float32Array };
  models: ModelInstances[];
  /** Per aircraft above `STEM_MIN_ALTITUDE_M`: lng, lat, altitude, and the same point on the ground. */
  stems: { top: Float64Array; ground: Float64Array };
  markers: { rows: Uint32Array; keys: string[]; positions: Float64Array };
  bunched: Float64Array;
};

const NO_MODELS: ReadonlySet<VehicleVariant> = new Set();
const cache = new WeakMap<PointsBatch, { names: ReadonlyMap<number, string>; modelKey: string; data: PictureData }>();

/**
 * Split a batch into objects drawn as pictures (vehicles and markers) and plain dots, and
 * build their attributes. Flat vehicles are ordered ships → road → aircraft so aircraft draw
 * on top. `names` maps the dataset column to dataset names; `asModels` are the variants to
 * draw as 3D models instead of flat pictures.
 */
export function pictureData(b: PointsBatch, names: ReadonlyMap<number, string>, asModels: ReadonlySet<VehicleVariant> = NO_MODELS): PictureData {
  const modelKey = variantSetKey(asModels);
  const hit = cache.get(b);
  if (hit && hit.names === names && hit.modelKey === modelKey) return hit.data;
  const variants: (Variant | null)[] = new Array(b.length);
  const altitude = new Float32Array(b.length);
  const dots: number[] = [];
  const veh: number[] = [];
  const modelRows = new Map<ModelName, number[]>();
  const mk: number[] = [];
  const bunched: number[] = [];
  const stemTop: number[] = [];
  const stemGround: number[] = [];
  for (let i = 0; i < b.length; i++) {
    const name = names.get(b.dataset[i]!) ?? '';
    const v = variantFor(name, b.kind[i]!, b.route[i]!, b.attr1[i]!, b.attr2[i]!, b.speed[i]!);
    variants[i] = v;
    if (v === null) dots.push(i);
    else if (isVehicle(v)) {
      altitude[i] = altitudeM(name, b.kind[i]!, b.attr1[i]!, b.attr2[i]!);
      if (altitude[i]! >= STEM_MIN_ALTITUDE_M) {
        stemTop.push(b.lng[i]!, b.lat[i]!, altitude[i]!);
        stemGround.push(b.lng[i]!, b.lat[i]!, 0);
      }
      if (asModels.has(v)) {
        const m = MODEL_OF[v];
        const rows = modelRows.get(m);
        if (rows) rows.push(i);
        else modelRows.set(m, [i]);
      } else veh.push(i);
    } else mk.push(i);
    if (name === 'mta_bus' && b.attr1[i]! >= 1) bunched.push(b.lng[i]!, b.lat[i]!);
  }
  veh.sort((x, y) => VEHICLES[variants[x] as VehicleVariant].layer - VEHICLES[variants[y] as VehicleVariant].layer || x - y);
  const n = veh.length;
  const vehicles = {
    rows: Uint32Array.from(veh),
    keys: new Array<string>(n),
    positions: new Float64Array(3 * n),
    sizes: new Float32Array(n),
    angles: new Float32Array(n),
    minPx: new Float32Array(n),
  };
  veh.forEach((i, k) => {
    const v = variants[i] as VehicleVariant;
    const spec = VEHICLES[v];
    vehicles.keys[k] = iconKey(v, b.route[i]!);
    vehicles.positions[3 * k] = b.lng[i]!;
    vehicles.positions[3 * k + 1] = b.lat[i]!;
    vehicles.positions[3 * k + 2] = altitude[i]!;
    vehicles.sizes[k] = spec.length; // icon height = length (nose up)
    // IconLayer angles are counter-clockwise; headings are clockwise from north.
    vehicles.angles[k] = -drawnHeading(v, b.heading[i]!, b.speed[i]!);
    vehicles.minPx[k] = spec.minPx;
  });
  const models: ModelInstances[] = [...modelRows].map(([name, rows]) => {
    const m: ModelInstances = {
      name,
      rows: Uint32Array.from(rows),
      positions: new Float64Array(3 * rows.length),
      headings: new Float32Array(rows.length),
      scales: new Float32Array(3 * rows.length),
      colors: new Uint8Array(4 * rows.length),
    };
    rows.forEach((i, k) => {
      const v = variants[i] as VehicleVariant;
      m.positions.set([b.lng[i]!, b.lat[i]!, altitude[i]!], 3 * k);
      m.headings[k] = drawnHeading(v, b.heading[i]!, b.speed[i]!);
      m.scales.set(modelScale(v), 3 * k);
      m.colors.set([...modelTint(v), 255], 4 * k);
    });
    return m;
  });
  const markers = { rows: Uint32Array.from(mk), keys: mk.map((i) => variants[i]!), positions: new Float64Array(2 * mk.length) };
  mk.forEach((i, k) => {
    markers.positions[2 * k] = b.lng[i]!;
    markers.positions[2 * k + 1] = b.lat[i]!;
  });
  const data: PictureData = { variants, dotRows: Uint32Array.from(dots), vehicles, models, stems: { top: Float64Array.from(stemTop), ground: Float64Array.from(stemGround) }, markers, bunched: Float64Array.from(bunched) };
  cache.set(b, { names, modelKey, data });
  return data;
}

/** Picture data already built for a batch (tooltips), or null. */
export function cachedPictureData(b: PointsBatch): PictureData | null {
  return cache.get(b)?.data ?? null;
}

const BUNCHED_COLOR: RGBA = [235, 104, 52, 255];

/** Bunched-bus rings, aircraft altitude lines, vehicles (flat and 3D) and markers for one tile (empty layers are skipped). */
export function pictureLayers(id: string, p: PictureData, atlas: { texture: Texture; mapping: IconMapping }, models: VehicleModels | null = null): Layer[] {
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
  if (p.stems.top.length) {
    out.push(
      new LineLayer({
        id: `${id}-stems`,
        data: {
          length: p.stems.top.length / 3,
          attributes: {
            getSourcePosition: { value: p.stems.top, size: 3 },
            getTargetPosition: { value: p.stems.ground, size: 3 },
          },
        },
        getColor: [90, 90, 110, 150],
        getWidth: 1,
        widthUnits: 'pixels',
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
            getPosition: { value: v.positions, size: 3 },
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
  for (const inst of p.models) {
    const scenegraph = models?.[inst.name];
    if (!scenegraph) continue;
    out.push(
      new ScenegraphLayer({
        id: `${id}-model-${inst.name}`,
        data: { length: inst.rows.length, attributes: { getPosition: { value: inst.positions, size: 3 }, getColor: { value: inst.colors, size: 4, normalized: true } } },
        scenegraph,
        getOrientation: (_: unknown, { index }: { index: number }) => modelOrientation(inst.headings[index]!),
        getScale: (_: unknown, { index }: { index: number }) => [inst.scales[3 * index]!, inst.scales[3 * index + 1]!, inst.scales[3 * index + 2]!],
        _lighting: 'pbr',
        pickable: true,
      } as ConstructorParameters<typeof ScenegraphLayer>[0]),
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
  const model = /-model-(\w+)$/.exec(layerId)?.[1];
  const rows = model
    ? p.models.find((m) => m.name === model)?.rows
    : layerId.endsWith('-vehicles')
      ? p.vehicles.rows
      : layerId.endsWith('-markers')
        ? p.markers.rows
        : layerId.endsWith('-points')
          ? p.dotRows
          : null;
  return rows && index >= 0 && index < rows.length ? rows[index]! : -1;
}
