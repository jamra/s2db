import { defineConfig } from 'vitest/config';
import { mockApi } from './mock/plugin.ts';

export default defineConfig(({ mode }) => {
  const mock = mode === 'mock';
  return {
    plugins: mock ? [mockApi()] : [],
    server: {
      port: 5173,
      // In mock mode the plugin answers /api itself; otherwise forward to the Rust server.
      proxy: mock ? undefined : { '/api': { target: 'http://localhost:8080', changeOrigin: true } },
    },
    build: {
      outDir: 'dist',
      target: 'es2022',
      chunkSizeWarningLimit: 1500,
    },
    test: {
      include: ['src/**/*.test.ts', 'test/**/*.test.ts'],
      environment: 'node',
    },
  };
});
