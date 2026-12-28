import { defineConfig, devices } from '@playwright/test';

// The frame times of the linked views on a GPU (docs/specs/U11-linked-views.md, A9), not part
// of any CI task: `mise run ui:perf:gpu`. It serves a production build of the UI against the
// mock backend with a projection of 50,000 points. The browser draws WebGL on the host's GPU,
// and tests/perf/linked-views.gpu.ts fails on a software renderer instead of measuring it.
//
// GPU_CHROMIUM names another Chromium, such as the system's. GPU_ANGLE picks ANGLE's back end
// (default `gl-egl` on Linux, `metal` on macOS). PERF_OUT is the directory for the JSON.
const mockPort = (process.env.MOCK_E2E_PORT ??= String(20000 + Math.floor(Math.random() * 20000)));
const uiPort = String(Number(mockPort) + 1);
const angle = process.env.GPU_ANGLE ?? (process.platform === 'darwin' ? 'metal' : 'gl-egl');

export default defineConfig({
  testDir: 'tests/perf',
  testMatch: '**/*.gpu.ts',
  workers: 1,
  fullyParallel: false,
  retries: 0,
  timeout: 5 * 60_000,
  reporter: 'list',
  projects: [
    {
      name: 'gpu',
      use: {
        ...devices['Desktop Chrome'],
        baseURL: `http://127.0.0.1:${uiPort}`,
        viewport: { width: 1440, height: 900 },
        ...(process.env.GPU_CHROMIUM ? {} : { channel: 'chromium' }),
        launchOptions: {
          ...(process.env.GPU_CHROMIUM ? { executablePath: process.env.GPU_CHROMIUM } : {}),
          args: [
            `--use-angle=${angle}`,
            '--enable-gpu',
            '--ignore-gpu-blocklist',
            '--disable-software-rasterizer',
          ],
        },
      },
    },
  ],
  webServer: [
    {
      command: 'node mock/server.mjs',
      url: `http://127.0.0.1:${mockPort}/api/v1/server/live`,
      env: { PORT: mockPort, MOCK_SHIPMENTS: '50000' },
      reuseExistingServer: false,
    },
    {
      command: `pnpm exec vite build --logLevel warn && pnpm exec vite preview --host 127.0.0.1 --port ${uiPort} --strictPort`,
      url: `http://127.0.0.1:${uiPort}/ui/`,
      env: { SPARKLES_API: `http://127.0.0.1:${mockPort}` },
      reuseExistingServer: false,
      timeout: 600_000,
    },
  ],
});
