// The Storage page: sizes, compaction, generations and branches come from four reads, and a
// failure of one shows in its own panel.

import { expect, test, type Page, type Route } from '@playwright/test';
import { follow, hold, offline } from '../helpers/held';

test.describe.configure({ timeout: 60_000 });

const STATS = {
  name: 'uni',
  quads: 1200,
  baseQuads: 1000,
  deltaInserts: 150,
  deltaDeletes: 50,
  terms: 300,
  graphs: [],
  predicates: [],
  classes: [],
  diskBytes: 3 * 1024 * 1024,
  cache: { entries: 0, bytes: 0, hits: 0, misses: 0 },
  quota: {
    maxBytes: 10 * 1024 * 1024,
    source: 'dataset',
    defaultMaxBytes: null,
    usedBytes: 9.5 * 1024 * 1024,
  },
};
const HISTORY = {
  dataset: 'uni',
  datasetId: 'd',
  head: 9,
  oldestReconstructable: 1,
  reconstructable: [],
  bytes: 2048,
  generations: [
    { name: 'gen-0001', baseSeq: 0, endSeq: 4, bytes: 2048, current: false, heldBy: ['retention'] },
    { name: 'gen-0002', baseSeq: 4, endSeq: 9, bytes: 4096, current: true, heldBy: ['head'] },
  ],
  retention: {},
  snapshots: 0,
  changeLog: { enabled: true, segments: 1, bytes: 1024, maxBytes: 256 * 1024 * 1024 },
};
const branch = (name: string, ownBytes: number, over = {}) => ({
  name,
  id: `id-${name}`,
  ordinal: 1,
  head: 9,
  modified: '2026-10-01T10:00:00.000Z',
  from: null,
  upstream: name === 'main' ? null : 'main',
  mergeBase: null,
  ahead: 2,
  behind: 1,
  protected: false,
  note: null,
  created: '2026-10-01T10:00:00.000Z',
  storage: { linked: name !== 'main', ownBytes, heldBytes: 1024, generation: 'gen-0002' },
  broken: false,
  ...over,
});
const BRANCHES = {
  dataset: 'uni',
  datasetId: 'd',
  branches: [
    branch('main', 4096),
    branch('small', 1024),
    branch('large', 8192),
    branch('hurt', 0, { broken: true, head: null, modified: null }),
  ],
};
const COMPACTION = {
  dataset: 'uni',
  enabled: true,
  serverEnabled: true,
  policy: {},
  own: {},
  state: 'deferred',
  deferred: 'disk',
  measures: {
    generation: 'gen-0002',
    baseQuads: 1000,
    deltaQuads: 200,
    deltaBytes: 512,
    walBytes: 2048,
    idleSeconds: 1,
    oldestChangeSeconds: 5,
    threshold: 100,
  },
  automaticRuns: 3,
  failures: 2,
};

const TIERING = {
  dataset: 'uni',
  configured: true,
  state: 'deferred',
  deferred: 'compaction',
  generation: 'gen-0002',
  tieredRanges: 3,
  tieredBytes: 6 * 1024 * 1024,
  pendingRanges: 2,
  pendingBytes: 1024 * 1024,
  oversizedRanges: 0,
  oversizedBytes: 0,
  failures: 0,
  last: {
    startedAt: '2026-10-01T10:00:00.000Z',
    finishedAt: '2026-10-01T10:00:02.000Z',
    seconds: 2,
    outcome: 'done',
    ranges: 3,
    bytes: 6 * 1024 * 1024,
  },
  cache: {
    backend: '5b0e6a5c-2f0f-4c37-9d3a-3c8a4c7f7d10',
    capacityBytes: 64 * 1024 * 1024,
    usedBytes: 2 * 1024 * 1024,
    reservedBytes: 0,
    files: 1,
    fills: 4,
    cancelled: 0,
    failed: 0,
  },
};

type Source = 'stats' | 'history' | 'branches' | 'compaction' | 'tiering';
type Reply = (route: Route) => Promise<void>;
const ok =
  (body: unknown): Reply =>
  (route) =>
    route.fulfill({ json: body });

async function serve(page: Page) {
  const replies: Record<Source, Reply> = {
    stats: ok(STATS),
    history: ok(HISTORY),
    branches: ok(BRANCHES),
    compaction: ok(COMPACTION),
    tiering: ok(TIERING),
  };
  const asked: Record<Source, number> = {
    stats: 0,
    history: 0,
    branches: 0,
    compaction: 0,
    tiering: 0,
  };
  const routes: Record<Source, string> = {
    stats: '**/api/v1/datasets/uni/stats',
    history: '**/api/v1/datasets/uni/settings/retention',
    branches: '**/api/v1/datasets/uni/branches',
    compaction: '**/api/v1/datasets/uni/settings/compaction',
    tiering: '**/api/v1/datasets/uni/tiering',
  };
  for (const source of Object.keys(replies) as Source[])
    await page.route(routes[source], (route) => {
      asked[source]++;
      return replies[source](route);
    });
  return { replies, asked };
}

const open = (page: Page) => page.goto('/ui/admin/storage?ds=uni');
const panel = (page: Page, name: string) => page.getByRole('region', { name, exact: true });
const figure = (page: Page, name: string) =>
  page.locator('.figures > div').filter({ has: page.getByText(name, { exact: true }) });

test('shows the sizes, the compaction, the generations and the branches', async ({ page }) => {
  await serve(page);
  await open(page);
  await expect(figure(page, 'On disk')).toContainText('9.5 MiB');
  await expect(figure(page, 'Quota')).toContainText('95% used');
  await expect(figure(page, 'Current index')).toContainText('3.0 MiB');
  await expect(figure(page, 'Uncompacted changes')).toContainText('200');

  const compaction = panel(page, 'Compaction');
  await expect(compaction.getByTestId('compaction-state')).toHaveText('waiting');
  await expect(compaction).toContainText('waiting for free disk space');
  await expect(compaction).toContainText('2 automatic compactions in a row failed.');

  const generations = panel(page, 'Generations');
  await expect(generations.locator('tbody tr')).toHaveCount(2);
  await expect(generations.locator('tbody tr').first()).toContainText('gen-0002');
  await expect(generations).toContainText('1.0 KiB of its 256 MiB cap');

  const rows = panel(page, 'Branches').locator('tbody tr');
  await expect(rows.locator('td:first-child')).toHaveText([/^main/, /^large/, /^small/, /^hurt/]);
  await expect(rows.nth(1)).toContainText('Shares files of main');
  await expect(rows.nth(3)).toContainText('Unknown');
});

test('shows what is in the segment tier and what waits', async ({ page }) => {
  await serve(page);
  await open(page);
  const tier = panel(page, 'Segment tier');
  await expect(tier.getByTestId('tiering-state')).toHaveText('waiting');
  await expect(tier).toContainText('Waiting for a compaction.');
  await expect(tier).toContainText('Last transfer moved 3 ranges (6.0 MiB) in 2.00 s.');
  await expect(figure(page, 'In the bucket')).toContainText('6.0 MiB');
  await expect(figure(page, 'Still to move')).toContainText('1.0 MiB');
  await expect(tier).toContainText('holds 2.0 MiB of its 64 MiB for all datasets');
});

test('a server without a segment tier, or without its route, says so', async ({ page }) => {
  const s = await serve(page);
  s.replies.tiering = ok({
    dataset: 'uni',
    configured: false,
    state: 'off',
    tieredRanges: 0,
    tieredBytes: 0,
    pendingRanges: 0,
    pendingBytes: 0,
    oversizedRanges: 0,
    oversizedBytes: 0,
    failures: 0,
  });
  await open(page);
  const tier = panel(page, 'Segment tier');
  await expect(tier.getByTestId('tiering-state')).toHaveText('off');
  await expect(tier).toContainText('This server keeps every index file on local disk.');
  await expect(tier.locator('.figures')).toHaveCount(0);

  s.replies.tiering = (route) =>
    route.fulfill({ status: 404, json: { error: 'no such dataset: /$' } });
  await page.reload();
  await expect(tier.locator('[data-phase]')).toHaveAttribute('data-phase', 'unsupported');
  await expect(panel(page, 'Compaction').getByTestId('compaction-state')).toBeVisible();
});

test('cuts a long branch list with a count and a way to the rest', async ({ page }) => {
  const s = await serve(page);
  const many = Array.from({ length: 70 }, (_, i) => branch(`b${i}`, i));
  s.replies.branches = ok({ ...BRANCHES, branches: [branch('main', 1), ...many] });
  await open(page);
  const branches = panel(page, 'Branches');
  await expect(branches.locator('tbody tr')).toHaveCount(50);
  await expect(branches).toContainText('Showing 50 of 71.');
  await branches.getByRole('button', { name: 'Show all' }).click();
  await expect(branches.locator('tbody tr')).toHaveCount(71);
});

test('each panel reports its own failed, refused or missing read', async ({ page }) => {
  const s = await serve(page);
  s.replies.stats = (route) => route.fulfill({ status: 403, json: { error: 'read needed' } });
  s.replies.history = (route) =>
    route.fulfill({ status: 404, json: { error: 'no such dataset: /$' } });
  s.replies.branches = offline;
  await open(page);
  await expect(panel(page, 'Footprint').locator('[data-phase]')).toHaveAttribute(
    'data-phase',
    'unauthorized',
  );
  await expect(panel(page, 'Generations').locator('[data-phase]')).toHaveAttribute(
    'data-phase',
    'unsupported',
  );
  const branches = panel(page, 'Branches');
  await expect(branches.getByRole('alert')).toContainText('Could not read the branches. offline');
  await expect(branches.getByRole('table')).toHaveCount(0);
  await expect(panel(page, 'Compaction').getByTestId('compaction-state')).toBeVisible();

  s.replies.branches = ok(BRANCHES);
  await branches.getByRole('button', { name: 'Retry' }).click();
  await expect(branches.locator('tbody tr')).toHaveCount(4);
});

test('a failed refresh marks the panel stale and keeps its rows', async ({ page }) => {
  const s = await serve(page);
  await open(page);
  const branches = panel(page, 'Branches');
  await expect(branches.locator('tbody tr')).toHaveCount(4);
  s.replies.branches = offline;
  await page.getByRole('button', { name: 'Refresh', exact: true }).click();
  await expect(branches.locator('[data-phase="stale"]')).toContainText('offline');
  await expect(branches.locator('tbody tr')).toHaveCount(4);
  await expect(panel(page, 'Generations').locator('[data-phase]')).toHaveCount(0);
});

test('a late answer does not replace a newer one or the next dataset', async ({ page }) => {
  await serve(page);
  const old = { ...BRANCHES, branches: [branch('main', 1), branch('ghost', 1)] };
  const held = await hold(page, '**/api/v1/datasets/uni/branches', ok(old));
  await open(page);
  await held.asked;
  await page.getByRole('button', { name: 'Refresh', exact: true }).click();
  const branches = panel(page, 'Branches');
  await expect(branches.locator('tbody tr')).toHaveCount(4);
  await held.release();
  await expect(branches).not.toContainText('ghost');

  const next = await hold(page, '**/api/v1/datasets/uni/branches', ok(old));
  await page.getByRole('button', { name: 'Refresh', exact: true }).click();
  await next.asked;
  await follow(page, '/ui/admin/storage?ds=thes');
  await expect(page.getByText(/branches of thes/)).toBeVisible();
  await next.release();
  await expect(branches).not.toContainText('ghost');
});

test('opening the page reads each source once', async ({ page }) => {
  const s = await serve(page);
  await open(page);
  await expect(panel(page, 'Branches').locator('tbody tr')).toHaveCount(4);
  await page.waitForTimeout(1000);
  expect([s.asked.stats, s.asked.history, s.asked.branches]).toEqual([1, 1, 1]);
});

test('Compact asks first, then follows the task', async ({ page }) => {
  const s = await serve(page);
  let posts = 0;
  await page.route('**/api/v1/datasets/uni/compact', (route) => {
    posts++;
    return posts === 1
      ? route.fulfill({ status: 409, json: { error: 'a task is running' } })
      : route.fulfill({
          status: 202,
          json: {
            id: 'c1',
            kind: 'compact',
            dataset: 'uni',
            state: 'done',
            startedAt: '2026-10-01T10:00:00.000Z',
            message: 'merged',
          },
        });
  });
  await open(page);
  await expect(panel(page, 'Branches').locator('tbody tr')).toHaveCount(4);
  await page.getByRole('button', { name: 'Compact…' }).click();
  const dialog = page.getByRole('dialog', { name: 'Compact this dataset?' });
  await dialog.getByRole('button', { name: 'Cancel' }).click();
  expect(posts).toBe(0);
  await page.getByRole('button', { name: 'Compact…' }).click();
  await dialog.getByRole('button', { name: 'Compact', exact: true }).click();
  await expect(dialog.getByRole('alert')).toHaveText('a task is running');
  await dialog.getByRole('button', { name: 'Compact', exact: true }).click();
  await expect(dialog).toBeHidden();
  await expect(page.getByText('merged')).toBeVisible();
  // the finished task reads the sizes again
  await expect.poll(() => s.asked.stats).toBe(2);
});

test('an in-memory dataset has no file sizes', async ({ page }) => {
  const s = await serve(page);
  await page.route('**/api/v1/datasets', async (route) => {
    const res = await route.fetch();
    const body = await res.json();
    for (const d of body.datasets) if (d.name === 'uni') d.type = 'mem';
    await route.fulfill({ response: res, json: body });
  });
  s.replies.stats = ok({ ...STATS, diskBytes: 0, quota: null });
  await open(page);
  await expect(panel(page, 'Footprint')).toContainText('lives in memory and has no files');
  await expect(figure(page, 'On disk')).toHaveCount(0);
  await expect(panel(page, 'Branches').locator('tbody tr').first()).toContainText('In memory');
});

const compactTask = (id: string, dataset: string, message: string) => ({
  id,
  kind: 'compact',
  dataset,
  state: 'done',
  startedAt: '2026-10-01T10:00:00.000Z',
  message,
});

for (const outcome of ['success', 'failure'] as const)
  test(`a pending compaction stays with the view that asked for it: ${outcome}`, async ({
    page,
  }) => {
    await serve(page);
    await page.route('**/api/v1/datasets/uni/compact', (route) =>
      route.fulfill({ status: 202, json: compactTask('new', 'uni', 'the new task') }),
    );
    const held = await hold(page, '**/api/v1/datasets/uni/compact', (route) =>
      outcome === 'success'
        ? route.fulfill({ status: 202, json: compactTask('old', 'uni', 'the old task') })
        : offline(route),
    );
    // its answer comes after the old one, so the old cleanup could end its busy state
    const second = await hold(page, '**/api/v1/datasets/thes/compact', (route) =>
      route.fulfill({ status: 202, json: compactTask('t', 'thes', 'the thes task') }),
    );
    await open(page);
    const button = page.getByRole('button', { name: 'Compact…' });
    const dialog = page.getByRole('dialog', { name: 'Compact this dataset?' });
    const confirm = dialog.getByRole('button', { name: 'Compact', exact: true });
    await button.click();
    await confirm.click();
    await held.asked;

    // the next dataset is not busy with it
    await follow(page, '/ui/admin/storage?ds=thes');
    await expect(page.getByText(/branches of thes/)).toBeVisible();
    await expect(dialog).toBeHidden();
    await button.click();
    await expect(confirm).toBeEnabled();
    await confirm.click();
    await second.asked;

    // neither is a new view of the same dataset, which keeps its own task
    await follow(page, '/ui/admin/storage?ds=uni');
    await expect(page.getByText(/branches of uni/)).toBeVisible();
    await button.click();
    await expect(confirm).toBeEnabled();
    await confirm.click();
    await expect(page.getByText('the new task')).toBeVisible();
    await button.click();
    await held.release();
    await expect(
      page.getByText(outcome === 'success' ? 'Compaction of uni started' : 'Could not compact uni'),
    ).toBeVisible();
    await expect(page.getByText('the new task')).toBeVisible();
    await expect(page.getByText('the old task')).toHaveCount(0);
    await expect(dialog.getByRole('alert')).toHaveCount(0);
    await expect(confirm).toBeEnabled();
    await second.release();
    await expect(page.getByText('the thes task')).toHaveCount(0);
  });

test('an old compaction does not end the busy state of a newer one', async ({ page }) => {
  await serve(page);
  const newer = await hold(page, '**/api/v1/datasets/uni/compact', (route) =>
    route.fulfill({ status: 202, json: compactTask('new', 'uni', 'the new task') }),
  );
  // the route added last answers first
  const older = await hold(page, '**/api/v1/datasets/uni/compact', offline);
  await open(page);
  const button = page.getByRole('button', { name: 'Compact…' });
  const dialog = page.getByRole('dialog', { name: 'Compact this dataset?' });
  const confirm = dialog.getByRole('button', { name: 'Compact', exact: true });
  await button.click();
  await confirm.click();
  await older.asked;
  await follow(page, '/ui/admin/storage?ds=thes');
  await expect(page.getByText(/branches of thes/)).toBeVisible();
  await follow(page, '/ui/admin/storage?ds=uni');
  await expect(page.getByText(/branches of uni/)).toBeVisible();
  await button.click();
  await confirm.click();
  await newer.asked;
  await older.release();
  await expect(confirm).toBeDisabled();
  await newer.release();
  await expect(dialog).toBeHidden();
  await expect(page.getByText('the new task')).toBeVisible();
});

test('a dataset admin sees the sizes and cannot compact', async ({ page }) => {
  await serve(page);
  await page.route('**/api/v1/auth/me', (route) =>
    route.fulfill({
      json: {
        authEnabled: true,
        principal: { kind: 'user', name: 'keeper' },
        method: 'session',
        csrfToken: 'x',
        server: [],
        datasets: { uni: 'admin' },
        canMintTokens: false,
        logout: true,
      },
    }),
  );
  await open(page);
  await expect(panel(page, 'Branches').locator('tbody tr')).toHaveCount(4);
  await expect(page.getByText('Compacting needs the server-admin permission.')).toBeVisible();
  await expect(page.getByRole('button', { name: 'Compact…' })).toHaveCount(0);
});

test('a failed permission check offers no compaction until it succeeds', async ({ page }) => {
  await serve(page);
  let broken = true;
  await page.route('**/api/v1/auth/me', (route) => (broken ? offline(route) : route.fallback()));
  await open(page);
  await expect(panel(page, 'Branches').locator('tbody tr')).toHaveCount(4);
  await expect(page.getByText('Could not check your permissions.')).toBeVisible();
  const button = page.getByRole('button', { name: 'Compact…' });
  await expect(button).toHaveCount(0);
  broken = false;
  await page.getByRole('button', { name: 'Check again' }).click();
  await expect(button).toBeVisible();
});
