// Background requests: the UI polls only while the page is visible (lib/poll.ts), and an
// expired session sends the user to sign in once instead of bouncing between pages.

import { expect, test, type Page } from '@playwright/test';
import { holdStreams, snapshot } from './coedit-stream';

/** Lets the test hide and show the page (`document.visibilityState`). */
async function controlVisibility(page: Page) {
  await page.addInitScript(() => {
    let hidden = false;
    Object.defineProperty(Document.prototype, 'visibilityState', {
      configurable: true,
      get: () => (hidden ? 'hidden' : 'visible'),
    });
    Object.defineProperty(Document.prototype, 'hidden', {
      configurable: true,
      get: () => hidden,
    });
    (window as unknown as { setHidden: (h: boolean) => void }).setHidden = (h) => {
      hidden = h;
      document.dispatchEvent(new Event('visibilitychange'));
    };
  });
}

const setHidden = (page: Page, hidden: boolean) =>
  page.evaluate(
    (h) => (window as unknown as { setHidden: (h: boolean) => void }).setHidden(h),
    hidden,
  );

/** Counts the API requests (`/api/v1/…`) the page makes, by method and path. */
function countRequests(page: Page) {
  const counts = new Map<string, number>();
  page.on('request', (r) => {
    const path = new URL(r.url()).pathname;
    if (!path.startsWith('/api/v1/')) return;
    const key = `${r.method()} ${path}`;
    counts.set(key, (counts.get(key) ?? 0) + 1);
  });
  return {
    total: () => [...counts.values()].reduce((a, b) => a + b, 0),
    of: (key: string) => counts.get(key) ?? 0,
    reset: () => counts.clear(),
  };
}

test('a hidden page makes no requests, and refreshes once it is shown again', async ({ page }) => {
  await page.clock.install();
  await controlVisibility(page);
  const requests = countRequests(page);
  await page.goto('/ui/admin/server');
  await expect(page.getByRole('heading', { name: 'Tasks' })).toBeVisible();
  await page.clock.runFor(2000);

  await setHidden(page, true);
  requests.reset();
  await page.clock.runFor(10 * 60_000);
  expect(requests.total()).toBe(0);

  await setHidden(page, false);
  await expect.poll(() => requests.of('GET /api/v1/server/ready')).toBe(1);
  await expect.poll(() => requests.of('GET /api/v1/server/tasks')).toBe(1);
  await expect.poll(() => requests.of('GET /api/v1/server/live')).toBe(1);
});

test('an idle Backups page does not poll repositories or policies', async ({ page }) => {
  await page.clock.install();
  const requests = countRequests(page);
  await page.goto('/ui/admin/backups');
  await expect(page.getByRole('tab', { name: /Snapshots/ })).toBeVisible();
  await page.clock.runFor(2000);
  requests.reset();
  await page.clock.runFor(10 * 60_000);
  expect(requests.of('GET /api/v1/server/backups/repositories')).toBe(0);
  expect(requests.of('GET /api/v1/server/backups/policies')).toBe(0);
  expect(requests.of('GET /api/v1/server')).toBe(0);
  // the shared task poller backs off to once a minute while no task runs
  expect(requests.of('GET /api/v1/server/tasks')).toBeLessThanOrEqual(11);
});

test('an expired session goes to sign-in once, without bouncing back', async ({ page }) => {
  // The session ends right after the page loaded the caller: the UI still holds a signed-in
  // server admin, while the server answers like for an anonymous caller.
  const admin = {
    authEnabled: true,
    principal: { kind: 'oidc', name: 'e2e' },
    method: 'session',
    csrfToken: 'csrf',
    server: ['server-admin'],
    datasets: { foaf: 'admin' },
    canMintTokens: false,
    logout: true,
  };
  const anonymous = {
    authEnabled: true,
    principal: { kind: 'anonymous' },
    method: 'none',
    server: [],
    datasets: { foaf: 'read' },
    canMintTokens: false,
    logout: false,
  };
  let whoamis = 0;
  await page.route('**/api/v1/auth/me', (r) =>
    r.fulfill({ json: whoamis++ === 0 ? admin : anonymous }),
  );
  await page.route('**/api/v1/auth/config', (r) =>
    r.fulfill({ json: { enabled: true, methods: ['token'] } }),
  );
  await page.route('**/api/v1/server/backups/policies', (r) =>
    r.fulfill({ status: 401, json: { error: 'unauthenticated', message: 'Sign in' } }),
  );
  const requests = countRequests(page);

  await page.goto('/ui/admin/backups');
  await expect(page).toHaveURL(/\/ui\/login\?return_to=/);
  await expect(page.getByRole('heading', { name: 'Sign in' })).toBeVisible();
  await page.waitForTimeout(1500);
  await expect(page).toHaveURL(/\/ui\/login\?return_to=/);
  // one refused request, one reload of the caller, and no trip back to the Backups page
  expect(requests.of('GET /api/v1/server/backups/policies')).toBe(1);
  expect(requests.of('GET /api/v1/auth/me')).toBe(2);
});

const visitor = {
  authEnabled: true,
  principal: { kind: 'anonymous' },
  method: 'none',
  server: [],
  datasets: { foaf: 'read' },
  canMintTokens: false,
  logout: false,
};

for (const expired of [true, false]) {
  test(`a slow caller check outlasts the metrics poll (expired=${expired})`, async ({ page }) => {
    const reader = {
      ...visitor,
      principal: { kind: 'user', name: 'sam' },
      method: 'session',
      server: ['metrics'],
      logout: true,
    };
    const release = Promise.withResolvers<void>();
    const extra = Promise.withResolvers<void>();
    let reads = 0;
    let metrics = 0;
    let released = false;
    await page.clock.install();
    await page.route('**/api/v1/auth/config', (route) =>
      route.fulfill({ json: { enabled: true, methods: ['password'] } }),
    );
    await page.route('**/api/v1/auth/me', async (route) => {
      if (++reads === 1) return route.fulfill({ json: reader });
      await (reads === 2 ? release : extra).promise;
      return route.fulfill({
        json: expired
          ? visitor
          : { ...reader, principal: { ...reader.principal, displayName: 'Sam Reader' } },
      });
    });
    await page.route('**/api/v1/server/metrics?format=json', (route) => {
      if (++metrics > 1 && !expired && released) return route.continue();
      return route.fulfill({ status: 401, json: { error: 'Metrics refused' } });
    });
    try {
      await page.goto('/ui/admin/server');
      await expect(page.getByText(/Metrics refused/)).toBeVisible();
      await expect.poll(() => reads).toBe(2);
      // The status poll is due every ten seconds. A new 401 here would discard
      // the caller result every time the server takes longer than that.
      await page.clock.runFor(12_000);
      released = true;
      release.resolve();
      if (expired) {
        await expect(page).toHaveURL('/ui/login?return_to=%2Fui%2Fadmin%2Fserver');
        await expect(page.getByRole('heading', { name: 'Sign in' })).toBeVisible();
      } else {
        await expect(
          page.getByRole('button', { name: 'Account: Sam Reader', exact: true }),
        ).toBeVisible();
        expect(metrics).toBe(1);
        await page.clock.runFor(10_000);
        await expect.poll(() => metrics).toBe(2);
        await expect(page).toHaveURL('/ui/admin/server');
      }
      expect(reads).toBe(2);
    } finally {
      release.resolve();
      extra.resolve();
    }
  });
}

test('an anonymous visitor still reaches sign-in when the caller refresh fails', async ({
  page,
}) => {
  let reads = 0;
  await page.route('**/api/v1/auth/config', (route) =>
    route.fulfill({ json: { enabled: true, methods: ['password'] } }),
  );
  await page.route('**/api/v1/auth/me', (route) =>
    ++reads === 1
      ? route.fulfill({ json: visitor })
      : route.fulfill({ status: 503, json: { error: 'Caller unavailable' } }),
  );
  await page.route('**/api/v1/auth/tokens', (route) =>
    route.fulfill({ status: 401, json: { error: 'Sign in' } }),
  );
  await page.goto('/ui/admin/tokens');
  await expect(page).toHaveURL('/ui/login?return_to=%2Fui%2Fadmin%2Ftokens');
  await expect(page.getByRole('heading', { name: 'Sign in' })).toBeVisible();
  expect(reads).toBe(2);
});

const editor = {
  ...visitor,
  principal: { kind: 'user', name: 'sam' },
  method: 'session',
  server: ['server-admin'],
  datasets: { uni: 'admin' },
  logout: true,
};

async function holdCaller(page: Page, refreshed: object = visitor) {
  const release = Promise.withResolvers<void>();
  const extra = Promise.withResolvers<void>();
  let reads = 0;
  await page.clock.install();
  await page.route('**/api/v1/auth/config', (route) =>
    route.fulfill({ json: { enabled: true, methods: ['password'] } }),
  );
  await page.route('**/api/v1/auth/me', async (route) => {
    if (++reads === 1) return route.fulfill({ json: editor });
    await (reads === 2 ? release : extra).promise;
    return route.fulfill({ json: refreshed });
  });
  return { reads: () => reads, release: release.resolve, extra: extra.resolve };
}

for (const source of ['heartbeat', 'reconnect']) {
  for (const expired of [true, false]) {
    test(`a co-edit ${source} cannot starve a caller check (expired=${expired})`, async ({
      page,
    }) => {
      const caller = await holdCaller(
        page,
        expired
          ? visitor
          : {
              ...editor,
              principal: { ...editor.principal, displayName: 'Sam Editor' },
            },
      );
      await holdStreams(page);
      const ready = Promise.withResolvers<void>();
      const denied = { status: 401, json: { error: 'Session expired' } };
      const rooms: string[] = [];
      let streams = 0;
      let released = false;
      await page.route('**/coedit/presence*', async (route) => {
        if (route.request().method() === 'DELETE') return route.fulfill({ status: 204 });
        await ready.promise;
        rooms.push(route.request().postDataJSON().sessionId);
        return route.fulfill(
          source === 'heartbeat' && (expired || !released) ? denied : { json: { editors: [] } },
        );
      });
      await page.route('**/coedit/stream*', async (route) => {
        await ready.promise;
        streams++;
        return route.fulfill(source === 'reconnect' && (expired || !released) ? denied : snapshot);
      });
      try {
        await page.goto(
          '/ui/workbench/ontology?ds=uni&iri=http%3A%2F%2Fexample.org%2Funi%23Professor',
        );
        await expect(page.getByRole('button', { name: 'Account: sam' })).toBeVisible();
        await expect(page.locator('.frame[data-iri]')).toContainText('Employee');
        const current = new URL(page.url());
        ready.resolve();
        await expect.poll(caller.reads).toBe(2);
        // Cross the independent 20 s heartbeat and the stream's first reconnect.
        await page.clock.runFor(22_000);
        released = true;
        caller.release();
        if (expired) {
          await expect(page).toHaveURL(
            '/ui/login?return_to=' + encodeURIComponent(current.pathname + current.search),
          );
          await expect(page.getByRole('heading', { name: 'Sign in' })).toBeVisible();
          await page.clock.runFor(22_000);
          expect(rooms).toHaveLength(source === 'heartbeat' ? 1 : 0);
          expect(streams).toBe(1);
        } else {
          await expect(page.getByRole('button', { name: 'Account: Sam Editor' })).toBeVisible();
          expect(rooms).toHaveLength(source === 'heartbeat' ? 1 : 0);
          expect(streams).toBe(1);
          await page.clock.runFor(20_000);
          await expect.poll(() => rooms.length).toBeGreaterThan(source === 'heartbeat' ? 1 : 0);
          if (source === 'reconnect') await expect.poll(() => streams).toBe(2);
          expect(new Set(rooms).size).toBe(1);
        }
        expect(caller.reads()).toBe(2);
      } finally {
        ready.resolve();
        caller.release();
        caller.extra();
      }
    });
  }
}

test('a stalled caller check leaves unrelated polling live', async ({ page }) => {
  const caller = await holdCaller(page);
  const requests = countRequests(page);
  await page.route('**/api/v1/server/metrics?format=json', (route) =>
    route.fulfill({ status: 401, json: { error: 'Metrics refused' } }),
  );
  try {
    await page.goto('/ui/admin/server');
    await expect(page.getByText(/Metrics refused/)).toBeVisible();
    await expect.poll(caller.reads).toBe(2);
    await expect.poll(() => requests.of('GET /api/v1/server/live')).toBe(1);
    await page.clock.runFor(32_000);
    await expect.poll(() => requests.of('GET /api/v1/server/live')).toBe(2);
    expect(caller.reads()).toBe(2);
  } finally {
    caller.release();
    caller.extra();
  }
});
