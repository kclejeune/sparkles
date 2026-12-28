import { expect, test, type Page } from '@playwright/test';
import { holdStreams, snapshot } from './coedit-stream';

// This reader's only grant on uni is for a named branch. whoami lists main.
const reader = {
  authEnabled: true,
  principal: { kind: 'user', name: 'sam' },
  method: 'session',
  csrfToken: 'session',
  server: [],
  datasets: {},
  canMintTokens: false,
  logout: true,
};
const anonymous = {
  ...reader,
  principal: { kind: 'anonymous' },
  method: 'none',
  csrfToken: undefined,
  logout: false,
};
const professor = 'http://example.org/uni#Professor';
const peer = { sessionId: 'peer', displayName: 'Other Reader', mode: 'viewing' };

async function room(page: Page, branch: string, refresh?: object, initial: object = reader) {
  if (branch)
    expect(
      (await page.request.post('/api/v1/datasets/uni/branches', { data: { name: branch } })).ok(),
    ).toBe(true);
  const joins: { sessionId: string; mode: string }[] = [];
  const streams: string[] = [];
  const leaves: string[] = [];
  let reads = 0;
  const release = Promise.withResolvers<void>();
  let signedOut = false;
  await page.clock.install();
  await holdStreams(page);
  await page.route('**/api/v1/auth/config', (route) =>
    route.fulfill({ json: { enabled: true, methods: ['password'] } }),
  );
  await page.route('**/api/v1/auth/me', async (route) => {
    if (++reads === 1) return route.fulfill({ json: initial });
    if (signedOut) return route.fulfill({ json: anonymous });
    await release.promise;
    return route.fulfill({ json: refresh ?? reader });
  });
  await page.route('**/api/v1/auth/logout', (route) => {
    signedOut = true;
    return route.fulfill({ json: { redirect: null } });
  });
  await page.route('**/coedit/presence*', (route) => {
    const req = route.request();
    const params = new URL(req.url()).searchParams;
    expect(params.get('branch') ?? '').toBe(branch);
    if (req.method() === 'DELETE') {
      leaves.push(params.get('sessionId')!);
      return route.fulfill({ status: 204 });
    }
    joins.push(req.postDataJSON());
    return route.fulfill({ json: { editors: [peer] } });
  });
  await page.route('**/coedit/stream*', (route) => {
    const params = new URL(route.request().url()).searchParams;
    expect(params.get('branch') ?? '').toBe(branch);
    streams.push(params.get('sessionId')!);
    if (refresh && streams.length === 1)
      return route.fulfill({ status: 401, json: { error: 'Session expired' } });
    return route.fulfill(snapshot);
  });
  const path =
    '/ui/workbench/ontology?ds=uni&' +
    (branch ? 'branch=' + branch + '&' : '') +
    'iri=' +
    encodeURIComponent(professor);
  await page.goto(path);
  await expect(page.getByRole('button', { name: 'Account: sam' })).toBeVisible();
  return { joins, streams, leaves, reads: () => reads, release: release.resolve, path };
}

test('a reader limited to a named branch joins its room in viewing mode', async ({ page }) => {
  const r = await room(page, 'only-reader');
  await expect(page.locator('.frame[data-iri]')).toContainText('Employee');
  await expect.poll(() => r.streams[0]).toBeTruthy();
  await expect.poll(() => r.joins[0]).toBeTruthy();
  expect(r.joins[0]).toMatchObject({ sessionId: r.streams[0], mode: 'viewing' });
  await expect(page.locator('[data-coedit-presence]')).toContainText('Other Reader');
});

for (const branch of ['', 'denied']) {
  test(`no room without read access on ${branch || 'main'}`, async ({ page }) => {
    if (branch) {
      await page.route('**/api/v1/datasets/uni/ontology?*view=head*', (route) =>
        route.fulfill({ status: 404, json: { error: 'Branch is hidden' } }),
      );
    }
    // Even a reader of main needs a successful read of the named branch.
    const r = await room(
      page,
      branch,
      undefined,
      branch ? { ...reader, datasets: { uni: 'read' } } : reader,
    );
    if (branch)
      await expect(page.getByText('Branch is hidden', { exact: false }).first()).toBeVisible();
    else await expect(page.locator('.frame[data-iri]')).toContainText('Employee');
    await page.clock.runFor(22_000);
    expect([r.joins.length, r.streams.length]).toEqual([0, 0]);
  });
}

for (const outcome of ['retained', 'expired', 'logout']) {
  test(`a branch-only stream refusal waits for the caller (${outcome})`, async ({ page }) => {
    const branch = 'room-' + outcome;
    const refreshed = { ...reader, principal: { ...reader.principal, displayName: 'Sam Reader' } };
    const r = await room(page, branch, outcome === 'expired' ? anonymous : refreshed);
    try {
      await expect.poll(r.reads).toBe(2);
      await page.clock.runFor(22_000);
      expect([r.joins.length, r.streams.length]).toEqual([0, 1]);
      if (outcome === 'logout') {
        await page.getByRole('button', { name: 'Account: sam' }).click();
        await page.getByRole('menuitem', { name: 'Sign out' }).click();
        await expect(page).toHaveURL('/ui/login?return_to=%2Fui%2F');
      }
      r.release();
      if (outcome === 'retained') {
        await expect(page.getByRole('button', { name: 'Account: Sam Reader' })).toBeVisible();
        await page.clock.runFor(20_000);
        await expect.poll(() => r.streams.length).toBe(2);
        expect(r.streams[1]).toBe(r.streams[0]);
        await expect.poll(() => r.joins.length).toBeGreaterThan(0);
        expect(new Set(r.joins.map((j) => j.sessionId))).toEqual(new Set([r.streams[0]]));
        expect(r.leaves).toEqual([]);
      } else {
        await expect(page).toHaveURL(
          '/ui/login?return_to=' + encodeURIComponent(outcome === 'logout' ? '/ui/' : r.path),
        );
        await page.clock.runFor(22_000);
        expect(r.leaves).toEqual([]);
        expect([r.joins.length, r.streams.length]).toEqual([0, 1]);
      }
      expect(r.reads()).toBe(outcome === 'logout' ? 3 : 2);
    } finally {
      r.release();
    }
  });
}

test('a replacement session cannot reuse a successful branch read', async ({ page }) => {
  const r = await room(page, 'room-replacement', { ...reader, csrfToken: 'replacement' });
  try {
    await expect.poll(r.reads).toBe(2);
    await page.route('**/api/v1/datasets/uni/ontology?*view=head*', (route) =>
      route.fulfill({ status: 403, json: { error: 'No longer readable' } }),
    );
    r.release();
    await expect(page.getByText('No longer readable', { exact: false }).first()).toBeVisible();
    await page.clock.runFor(22_000);
    expect(r.leaves).toEqual([]);
    expect([r.joins.length, r.streams.length]).toEqual([0, 1]);
    expect(r.reads()).toBe(2);
  } finally {
    r.release();
  }
});
