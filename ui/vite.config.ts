import { fileURLToPath } from 'node:url';
import adapter from '@sveltejs/adapter-static';
import { sveltekit } from '@sveltejs/kit/vite';
import { vitePreprocess } from '@sveltejs/vite-plugin-svelte';
import tailwindcss from '@tailwindcss/vite';
import type { ProxyOptions } from 'vite';
import { defineConfig } from 'vitest/config';
import { licenses, licensesWorker } from './scripts/licenses.js';

// Where the Sparkles backend (or `pnpm mock`) is listening.
const target = process.env.SPARKLES_API ?? 'http://localhost:3030';

// Everything that is not the UI itself (/ui/...) or Vite internals goes to the backend:
// the admin API at /$/... and every dataset endpoint at /{ds}[/...]. The backend refuses
// unsafe requests from other origins, so they arrive with its own `Host` and `Origin`.
const proxy: Record<string, ProxyOptions> = {
  '^/(?!ui(/|$)|@|node_modules|src/|\\.svelte-kit|__vite|favicon).+': {
    target,
    changeOrigin: true,
    headers: { origin: new URL(target).origin },
  },
};

export default defineConfig({
  // licenses.txt: the license notices of the npm packages in the bundle
  plugins: [
    tailwindcss(),
    sveltekit({
      preprocess: vitePreprocess(),
      // The Rust server embeds ui/build and serves it under /ui/ (and redirects / → /ui/).
      // Dataset endpoints live at the root (/{ds}/sparql), so the UI must stay under a prefix.
      adapter: adapter({ pages: 'build', assets: 'build', fallback: 'index.html', strict: false }),
      paths: { base: '/ui', relative: false },
      // nothing reads `updated`, so an open tab does not poll the server for a new build
      version: { pollInterval: 0 },
    }),
    licenses(),
  ],
  // the same aliases are in tsconfig.json
  resolve: {
    alias: {
      $lib: fileURLToPath(new URL('./src/lib', import.meta.url)),
      $components: fileURLToPath(new URL('./src/lib/components', import.meta.url)),
    },
  },
  // the workers' packages go into the same notices
  worker: { format: 'es', plugins: () => [licensesWorker()] },
  server: { port: 5173, proxy },
  preview: { port: 4173, proxy },
  // Unit tests (`pnpm test`): the pure modules under src/lib and the build scripts run in
  // Node, and `*.dom.test.ts` mounts components with Svelte's client build in happy-dom.
  test: {
    projects: [
      {
        extends: true,
        test: {
          name: 'unit',
          include: ['src/**/*.test.ts', 'scripts/**/*.test.ts'],
          exclude: ['src/**/*.dom.test.ts'],
          environment: 'node',
        },
      },
      {
        extends: true,
        resolve: { conditions: ['browser'] },
        test: { name: 'dom', include: ['src/**/*.dom.test.ts'], environment: 'happy-dom' },
      },
    ],
  },
});
