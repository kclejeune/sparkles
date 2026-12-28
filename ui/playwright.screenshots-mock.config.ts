import { defineConfig, devices } from '@playwright/test';

// The README's screenshots of branches, of the agent pages and of the GraphRAG communities (`mise run docs:screenshots`),
// not a test suite. The pages run against the mock backend, whose `org` dataset has agent
// memory and whose assistant (mock/assistant.mjs) scripts the ask pipeline without a model.
// It starts mock/server.mjs and `vite dev` on free ports, as playwright.mock.config.ts does,
// and the specs in tests/screenshots-mock write both dark (docs/images/*.png) and light
// (docs/images/light/*.png) variants.
const basePort = Number(
  (process.env.MOCK_SCREENSHOTS_PORT ??= String(20000 + Math.floor(Math.random() * 20000))),
);
const darkMockPort = String(basePort);
const darkUiPort = String(basePort + 1);
const lightMockPort = String(basePort + 2);
const lightUiPort = String(basePort + 3);

const desktopChrome = {
  ...devices['Desktop Chrome'],
  viewport: { width: 1440, height: 900 },
  deviceScaleFactor: 2,
  channel: 'chromium' as const,
};

export default defineConfig({
  testDir: 'tests/screenshots-mock',
  // one page at a time, in order: each theme project uses its own isolated mock server
  workers: 1,
  fullyParallel: false,
  retries: 0,
  timeout: 90_000,
  reporter: 'list',
  use: {
    baseURL: `http://127.0.0.1:${darkUiPort}`,
    viewport: { width: 1440, height: 900 },
    deviceScaleFactor: 2,
    colorScheme: 'dark',
    locale: 'en-GB',
    timezoneId: 'UTC',
  },
  projects: [
    {
      name: 'dark',
      use: {
        ...desktopChrome,
        baseURL: `http://127.0.0.1:${darkUiPort}`,
        colorScheme: 'dark',
      },
    },
    {
      name: 'light',
      use: {
        ...desktopChrome,
        baseURL: `http://127.0.0.1:${lightUiPort}`,
        colorScheme: 'light',
      },
    },
  ],
  webServer: [
    {
      command: 'node mock/server.mjs',
      url: `http://127.0.0.1:${darkMockPort}/api/v1/server/live`,
      env: { PORT: darkMockPort },
      reuseExistingServer: false,
    },
    {
      command: `pnpm exec vite dev --bypass-lock --host 127.0.0.1 --port ${darkUiPort} --strictPort`,
      url: `http://127.0.0.1:${darkUiPort}/ui/`,
      env: { SPARKLES_API: `http://127.0.0.1:${darkMockPort}`, VITE_FMT_WASM: 'off' },
      reuseExistingServer: false,
      timeout: 120_000,
    },
    {
      command: 'node mock/server.mjs',
      url: `http://127.0.0.1:${lightMockPort}/api/v1/server/live`,
      env: { PORT: lightMockPort },
      reuseExistingServer: false,
    },
    {
      command: `pnpm exec vite dev --bypass-lock --host 127.0.0.1 --port ${lightUiPort} --strictPort`,
      url: `http://127.0.0.1:${lightUiPort}/ui/`,
      env: { SPARKLES_API: `http://127.0.0.1:${lightMockPort}`, VITE_FMT_WASM: 'off' },
      reuseExistingServer: false,
      timeout: 120_000,
    },
  ],
});
