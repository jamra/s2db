import { fileURLToPath } from 'node:url';
import type { Connect, Plugin } from 'vite';
import { createMockMiddleware } from './server.ts';
import { sampleScenes, timesSquare } from './scenes.ts';
import { World } from './world.ts';

export const ZONES_PATH = fileURLToPath(new URL('../../data/nyc_nta.geojson', import.meta.url));

/**
 * Dev-only Vite plugin (`--mode mock`): serves the whole /api from an in-process synthetic
 * NYC world, for `vite` (dev) and `vite preview` (to exercise the production bundle).
 */
export function mockApi(opts: { objects?: number } = {}): Plugin {
  const install = (server: {
    middlewares: Connect.Server;
    httpServer: { on(event: 'close', cb: () => void): unknown } | null;
    config: { logger: { info(msg: string): void } };
  }) => {
    const objects = opts.objects ?? Number(process.env.MOCK_OBJECTS ?? 50_000);
    const t0 = performance.now();
    // MOCK_MIDTOWN_TAXI=80000 adds a dense static taxi cluster at Times Square (see timesSquare).
    const midtownTaxi = Number(process.env.MOCK_MIDTOWN_TAXI ?? 0);
    const scene = midtownTaxi > 0 ? [...sampleScenes(), ...timesSquare(midtownTaxi)] : sampleScenes();
    const world = new World({ zonesPath: ZONES_PATH, objects, scene });
    world.start();
    server.config.logger.info(
      `  s2db mock API: ${objects} objects in ${world.zones.length} zones (${Math.round(performance.now() - t0)} ms)`,
    );
    server.httpServer?.on('close', () => world.stop());
    server.middlewares.use(createMockMiddleware(world));
  };
  return {
    name: 's2db-mock-api',
    configureServer: install,
    configurePreviewServer: install,
  };
}
