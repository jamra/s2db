// Loads each vehicle model once. The parsed glTF objects are shared by every tile's layers, so
// a model is fetched and parsed once per type however many layers draw it.
import { load } from '@loaders.gl/core';
import { GLTFLoader } from '@loaders.gl/gltf';
import { MODEL_NAMES, modelUrl, type ModelName } from '../icons/models';

export type VehicleModels = Partial<Record<ModelName, unknown>>;

/** All models that load; a missing or broken one is logged and its vehicles stay flat pictures. */
export async function loadVehicleModels(): Promise<VehicleModels> {
  const out: VehicleModels = {};
  await Promise.all(
    MODEL_NAMES.map(async (name) => {
      try {
        out[name] = await load(modelUrl(name), GLTFLoader);
      } catch (err) {
        console.error(`Vehicle model ${name} unavailable; drawing flat pictures.`, err);
      }
    }),
  );
  return out;
}
