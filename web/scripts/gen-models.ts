// Regenerates the glTF models in public/models/ (checked in): npm run models
import { mkdirSync, writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { MODELS, buildModel, type ModelName } from './models/vehicles.ts';

const out = fileURLToPath(new URL('../public/models/', import.meta.url));
mkdirSync(out, { recursive: true });
for (const name of Object.keys(MODELS) as ModelName[]) {
  const bytes = buildModel(name);
  writeFileSync(`${out}${name}.glb`, bytes);
  console.log(`${name}.glb  ${bytes.length} bytes`);
}
