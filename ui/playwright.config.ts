import { defineConfig, devices } from '@playwright/test';

// End-to-end smoke tests of the UI against a real `sparkles serve` (`pnpm e2e`, or
// `mise run ui:e2e`, which builds the UI and the server first). tests/e2e/global-setup.ts
// starts the server on a free port with a temporary data directory and stops it afterwards.
//
// With CI set, the run uses two workers, because each test drives its own page against the
// same two debug servers and a small runner has four cores. Waits get more time there, and
// a failed test runs once more and is reported as flaky when it then passes. A broken
// server or UI stops the run after 20 failures.
const ci = !!process.env.CI;

export default defineConfig({
  testDir: 'tests/e2e',
  globalSetup: './tests/e2e/global-setup.ts',
  fullyParallel: true,
  forbidOnly: ci,
  retries: ci ? 1 : 0,
  workers: ci ? 2 : undefined,
  maxFailures: ci ? 20 : 0,
  timeout: ci ? 60_000 : 30_000,
  expect: { timeout: ci ? 15_000 : 5_000 },
  reporter: ci
    ? [
        ['list'],
        ['html', { open: 'never' }],
        // annotates failed and flaky tests on the workflow run
        ...(process.env.GITHUB_ACTIONS ? [['github'] as ['github']] : []),
      ]
    : 'list',
  use: {
    // without this, a click on a missing element waits for the whole test's timeout
    actionTimeout: ci ? 30_000 : 15_000,
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
  },
  projects: [
    {
      name: 'chromium',
      use: {
        ...devices['Desktop Chrome'],
        // the full browser in headless mode (not the headless shell): it has WebGL 2,
        // which the maps need
        channel: 'chromium',
      },
    },
  ],
});
