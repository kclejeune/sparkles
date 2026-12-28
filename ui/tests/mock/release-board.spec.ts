// The release board: the state of each stored answer per gate, the rows and the statements
// behind a change, the vocabulary lock comparison, and what the page shows when a read is
// late, refused, missing or out of date. The mock has no gates, stored query runs or lock
// proposals, so the tests answer those requests themselves.

import { createHash } from 'node:crypto';
import { expect, test, type Page, type Route } from '@playwright/test';
import { follow, hold, offline } from '../helpers/held';

test.describe.configure({ timeout: 90_000 });

const SUITE = 'urn:suite:release';
const uri = (value: string) => ({ type: 'uri', value });
const lit = (value: string) => ({ type: 'literal', value });

const textOf = (name: string) => `SELECT * { ?s <urn:${name}> ?o }`;
const textDigest = (name: string) =>
  `sha256:${createHash('sha256').update(textOf(name)).digest('hex')}`;

type World = {
  dev: number;
  merge: (source: string) => Record<string, unknown>;
  gate: (route: Route) => Promise<void>;
  proposals: unknown[];
  /** The changes of the gate run records between the two heads. */
  runRecords: number;
  catalog: Record<string, unknown>;
  /** The stored query runs, as `dataset name`. */
  runs: string[];
};

const query = (name: string, over: Record<string, unknown> = {}) => ({
  name,
  kind: 'SELECT',
  mcp: false,
  version: {
    version: 1,
    created: '2026-01-01T00:00:00Z',
    digest: `digest-${name}`,
  },
  ...over,
});

const QUERIES = [
  query('no-orphans'),
  query('open-items'),
  query('team-list', { description: 'Everyone by team' }),
  query('headcount'),
  query('my-notes', { visibility: 'private', owner: 'user:ana' }),
  query('retire', { kind: 'UPDATE' }),
  query('by-city', { parameters: { city: { type: 'iri' } } }),
];

const preview = (source: string, seq: number, over: Record<string, unknown> = {}) => ({
  merged: false,
  upToDate: false,
  fastForward: true,
  source: { branch: source, seq },
  target: { branch: 'main', seq: 4 },
  base: { branch: 'main', seq: 4 },
  changes: { inserted: 2, deleted: 1 },
  conflicts: { found: 0, resolved: 0 },
  gate: {
    passed: false,
    source: { branch: source, branchId: 'id-dev', seq },
    target: { branch: 'main', branchId: 'id-main', seq: 4 },
    suites: [
      {
        suite: SUITE,
        passed: false,
        blocked: ['urn:check:orphans'],
        revision: 'r1',
        report: {
          results: [
            {
              check: 'urn:check:orphans',
              type: 'QueryCheck',
              severity: 'violation',
              status: 'failed',
              blocks: true,
              findings: 1,
              messages: ['the query returned 1 solutions'],
              notes: [],
            },
            {
              check: 'urn:check:open',
              type: 'QueryCheck',
              status: 'passed',
              blocks: false,
            },
            {
              check: 'urn:check:shapes',
              type: 'ShaclCheck',
              status: 'passed',
              blocks: false,
            },
          ],
        },
      },
    ],
  },
  ...over,
});

const sha = (c: string) => c.repeat(64);
const lock = (version: string, c: string, dep: string) => ({
  kind: 'import-lock',
  format: 1,
  root: { pin: { resource: 'org-vocab', version }, sha256: sha(c) },
  imports: [
    { pin: { resource: 'time', version: dep }, sha256: sha(dep) },
    { pin: { resource: 'units', version: '1' }, sha256: sha('9') },
  ],
});
const PROPOSAL = {
  kind: 'vocabulary-lock-proposal',
  format: 1,
  base: lock('1.0', 'a', '3'),
  proposed: lock('2.0', 'b', '4'),
  added: [],
  removed: [],
  gates: { lockVerified: true, termsAccepted: false, redistribution: 'warn' },
};

/** The rows of a stored query on main and on the source. */
const ANSWERS: Record<string, [string[][], string[][]]> = {
  'no-orphans': [[], [['urn:lost']]],
  'open-items': [[], []],
  'team-list': [
    [
      ['urn:ana', 'urn:core'],
      ['urn:lea', 'urn:checkout'],
    ],
    [
      ['urn:ana', 'urn:core'],
      ['urn:lea', 'urn:payments'],
    ],
  ],
  headcount: [[['urn:two']], [['urn:two']]],
  'my-notes': [[], []],
};

const table = (rows: unknown[][], vars: string[]) => ({
  queryType: 'SELECT',
  vars,
  rows,
  meta: { totalRows: rows.length, sentRows: rows.length },
});

async function world(page: Page, over: Partial<World> = {}): Promise<World> {
  const w: World = {
    dev: 7,
    merge: (source) => preview(source, source === 'dev' ? w.dev : 9),
    gate: (route) =>
      route.fulfill({
        json: {
          branch: 'main',
          suites: [{ suite: SUITE, revision: 'r1', state: 'current' }],
        },
      }),
    proposals: [PROPOSAL],
    runRecords: 0,
    catalog: { queries: QUERIES },
    runs: [],
    ...over,
  };
  await page.route(/\/api\/v1\/datasets\/rel2?\/branches$/, (route) =>
    route.fulfill({
      json: {
        dataset: 'rel',
        datasetId: 'id-main',
        branches: [
          { name: 'main', id: 'id-main', head: 4 },
          { name: 'dev', id: 'id-dev', head: w.dev },
          { name: 'next', id: 'id-next', head: 9 },
        ],
      },
    }),
  );
  await page.route(/\/api\/v1\/datasets\/rel2?\/merge$/, (route) => {
    const body = JSON.parse(route.request().postData() ?? '{}') as { source?: string };
    return route.fulfill({
      json: { dryRun: true, merge: w.merge(body.source!) },
    });
  });
  await page.route(/\/api\/v1\/datasets\/rel2?\/branches\/main\/gate$/, (route) => w.gate(route));
  await page.route(/\/api\/v1\/datasets\/rel2?\/stored-queries$/, (route) =>
    route.fulfill({ json: { dataset: 'rel', ...w.catalog } }),
  );
  await page.route(/\/api\/v1\/datasets\/rel2?\/stored-queries\/[\w-]+\?version=1$/, (route) => {
    const name = new URL(route.request().url()).pathname.split('/').pop()!;
    return route.fulfill({ json: { ...query(name), query: textOf(name) } });
  });
  await page.route(/\/rel2?(@\w+)?\/sparql(\?|$)/, async (route) => {
    const text = route.request().postData() ?? '';
    const source = /@/.test(new URL(route.request().url()).pathname);
    if (text.includes('storedQueryVersion')) {
      const row = (check: string, type: string, name?: string) => [
        uri(SUITE),
        uri(`urn:check:${check}`),
        uri(`urn:x-sparkles:checks#${type}`),
        null,
        name ? lit(name) : null,
        name ? lit('1') : null,
        name ? lit(textDigest(name)) : null,
      ];
      return route.fulfill({
        json: table(
          [
            row('open', 'QueryCheck', 'open-items'),
            row('orphans', 'QueryCheck', 'no-orphans'),
            row('shapes', 'ShaclCheck'),
          ],
          ['suite', 'check', 'type', 'label', 'name', 'version', 'digest'],
        ),
      });
    }
    if (text.includes('vocabularyLockProposal'))
      return route.fulfill({
        json: table(
          source
            ? w.proposals.slice(0, 51).map((p, i) => [uri(`urn:uuid:${i}`), lit(JSON.stringify(p))])
            : w.proposals.length > 50
              ? w.proposals.slice(0, 50).map((_, i) => [uri(`urn:uuid:${i}`), null])
              : [],
          ['id', 'doc'],
        ),
      });
    return route.fulfill({ json: table([], ['x']) });
  });
  await page.route(/\/api\/v1\/datasets\/(rel2?)\/stored-queries\/([^/]+)\/run/, async (route) => {
    const url = new URL(route.request().url());
    const [, ds, name] = /^\/api\/v1\/datasets\/(rel2?)\/stored-queries\/([^/]+)\/run$/.exec(
      url.pathname,
    )!;
    const branch = url.searchParams.get('branch');
    const target = branch ? `${ds}@${branch}` : ds;
    w.runs.push(`${target} ${name}`);
    const rows = ANSWERS[name][branch ? 1 : 0];
    await route.fulfill({
      headers: {
        'Sparkles-Query-Digest': `digest-${name}`,
        'Sparkles-Query-Version': '1',
      },
      json: table(
        rows.map((r) => r.map(uri)),
        name === 'team-list' ? ['who', 'team'] : ['x'],
      ),
    });
  });
  await page.route(/\/api\/v1\/datasets\/rel2?\/diff\?/, (route) => {
    if (new URL(route.request().url()).searchParams.get('graph') === 'urn:x-sparkles:checks:runs')
      return route.fulfill({ json: { added: w.runRecords, removed: 0 } });
    return route.fulfill({
      json: {
        added: 1,
        removed: 1,
        quads: [
          {
            op: '-',
            subject: '<urn:lea>',
            predicate: '<urn:in>',
            object: '<urn:checkout>',
            graph: null,
          },
          {
            op: '+',
            subject: '<urn:lea>',
            predicate: '<urn:in>',
            object: '<urn:payments>',
            graph: null,
          },
        ],
      },
    });
  });
  return w;
}

const URL_DEV = '/ui/datasets/rel/releases?source=dev&target=main';
const state = (page: Page, name: string) =>
  page.getByRole('button', { name: new RegExp(`^${name}: `) });
const evidence = (page: Page) => page.locator('#release-evidence');

test('the board shows every state by gate and audience', async ({ page }) => {
  const w = await world(page);
  await page.goto(URL_DEV);
  const gate = page.getByRole('region', { name: SUITE });
  const free = page.getByRole('region', { name: 'Answers without a gate' });
  await expect(gate.getByRole('button', { name: 'no-orphans: Blocked' })).toBeVisible({
    timeout: 30_000,
  });
  await expect(gate.getByRole('button', { name: 'open-items: Unchanged' })).toBeVisible();
  await expect(gate).toContainText('Refuses the merge');
  await expect(gate).toContainText('1 other check pins no stored answer');
  await expect(free.getByRole('button', { name: 'team-list: Changed' })).toBeVisible();
  await expect(free.getByRole('button', { name: 'headcount: Unchanged' })).toBeVisible();
  await expect(free.getByRole('button', { name: 'retire: Unsupported' })).toBeVisible();
  await expect(free.getByRole('button', { name: 'by-city: Unsupported' })).toBeVisible();
  await expect(free.getByRole('row', { name: /my-notes/ })).toContainText('Private to user:ana');
  const counts = page.getByRole('list', { name: 'Answers by state' });
  await expect(counts.locator('[data-count=blocked]')).toHaveText('1 blocked');
  await expect(counts.locator('[data-count=changed]')).toHaveText('1 changed');
  await expect(counts.locator('[data-count=unsupported]')).toHaveText('2 unsupported');
  // an update or a query without its values is never sent
  expect(w.runs.some((r) => /retire|by-city/.test(r))).toBe(false);
});

test('a changed answer opens its rows and the statements behind one', async ({ page }) => {
  await world(page);
  await page.goto(URL_DEV);
  const cell = state(page, 'team-list');
  await expect(cell).toHaveText('Changed', { timeout: 30_000 });
  await cell.click();
  await expect(evidence(page).getByRole('heading', { level: 2 })).toBeFocused();
  const rows = evidence(page).getByRole('table', {
    name: 'Changed rows of team-list',
  });
  await expect(rows.getByRole('row')).toHaveCount(3);
  await expect(rows.getByRole('row').nth(1)).toContainText('added');
  await expect(rows.getByRole('row').nth(1)).toContainText('payments');
  await expect(rows.getByRole('row').nth(2)).toContainText('removed');
  await expect(evidence(page)).toContainText('dev@7');

  const asked = page.waitForRequest(/\/api\/v1\/datasets\/rel\/diff\?/);
  await rows.getByRole('button', { name: 'Changed statements for row 1' }).click();
  const params = new URL((await asked).url()).searchParams;
  expect(params.get('fromBranch')).toBe('main');
  expect(params.get('from')).toBe('commit:4');
  expect(params.get('toBranch')).toBe('dev');
  expect(params.get('to')).toBe('commit:7');
  expect(params.getAll('term')).toEqual(['<urn:lea>', '<urn:payments>']);
  await expect(evidence(page)).toContainText('2 changed statements name a term of this row');
  await evidence(page).getByRole('button', { name: 'N-Quads' }).click();
  await expect(evidence(page)).toContainText('+ <urn:lea> <urn:in> <urn:payments>');
});

test('a blocked answer opens the report of its check beside its rows', async ({ page }) => {
  await world(page);
  await page.goto(URL_DEV);
  await expect(state(page, 'no-orphans')).toHaveText('Blocked', {
    timeout: 30_000,
  });
  await state(page, 'no-orphans').click();
  await expect(evidence(page)).toContainText('urn:check:orphans');
  await expect(evidence(page)).toContainText('the query returned 1 solutions');
  await expect(
    evidence(page).getByRole('table', { name: 'Changed rows of no-orphans' }),
  ).toContainText('lost');
});

test('the keyboard moves through the states and gets its place back', async ({ page }) => {
  await world(page);
  await page.goto(URL_DEV);
  await expect(state(page, 'team-list')).toHaveText('Changed', {
    timeout: 30_000,
  });
  await state(page, 'open-items').focus();
  await page.keyboard.press('ArrowDown');
  await expect(state(page, 'no-orphans')).toBeFocused();
  await page.keyboard.press('ArrowDown');
  await expect(state(page, 'team-list')).toBeFocused();
  await page.keyboard.press('End');
  await expect(state(page, 'by-city')).toBeFocused();
  await page.keyboard.press('Home');
  await expect(state(page, 'open-items')).toBeFocused();
  await state(page, 'team-list').focus();
  await page.keyboard.press('Enter');
  await expect(evidence(page).getByRole('heading', { level: 2 })).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(evidence(page)).toHaveCount(0);
  await expect(state(page, 'team-list')).toBeFocused();
});

test('the upgrade view sets the locks side by side with their impact', async ({ page }) => {
  await world(page);
  await page.goto(`${URL_DEV}&tab=dependencies`);
  const locks = page.getByRole('table', { name: 'Locks of org-vocab' });
  await expect(locks).toBeVisible({ timeout: 30_000 });
  const root = locks.getByRole('row', { name: /org-vocab/ });
  await expect(root).toContainText(sha('a'));
  await expect(root).toContainText(sha('b'));
  await expect(root).toContainText('New version');
  await expect(locks.getByRole('row', { name: /time/ })).toContainText(sha('4'));
  await expect(page.getByText('1 pin is the same in both locks.')).toBeVisible();
  await expect(page.getByText('Terms not accepted')).toBeVisible();
  const impact = page.getByRole('table', { name: 'Impact by gate' });
  await expect(impact.getByRole('row', { name: new RegExp(SUITE) })).toContainText(
    'Refuses the merge',
  );
  await page
    .getByRole('list', { name: 'Affected answers' })
    .getByRole('button', { name: 'team-list: Changed' })
    .click();
  await expect(evidence(page).getByRole('heading', { level: 2 })).toBeFocused();
  await expect(evidence(page)).toContainText('team-list');
});

test('on a phone every panel fits the page', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 800 });
  await world(page);
  for (const tab of ['', '&tab=dependencies']) {
    await page.goto(URL_DEV + tab);
    await expect(page.getByRole('table').first()).toBeVisible();
    const panels = page.locator('section.panel');
    for (const panel of await panels.all()) {
      const box = (await panel.boundingBox())!;
      expect(box.x + box.width).toBeLessThanOrEqual(390);
    }
  }
});

test('a source without proposals says so, and an unknown format is named', async ({ page }) => {
  const w = await world(page, { proposals: [] });
  await page.goto(`${URL_DEV}&tab=dependencies`);
  await expect(page.getByText(/dev records no vocabulary lock proposal/)).toBeVisible({
    timeout: 30_000,
  });
  w.proposals = [{ ...PROPOSAL, format: 2 }];
  await page.getByRole('button', { name: 'Refresh', exact: true }).click();
  await expect(page.getByText('1 proposal has a format this page cannot read.')).toBeVisible();
});

test('a source with proposals past the limit is not called free of them', async ({ page }) => {
  await world(page, { proposals: Array.from({ length: 60 }, () => PROPOSAL) });
  await page.goto(`${URL_DEV}&tab=dependencies`);
  await expect(page.getByText(/dev records more proposals than the 50 read here/)).toBeVisible({
    timeout: 30_000,
  });
  await expect(page.getByText(/records no vocabulary lock proposal/)).toHaveCount(0);
});

test('heads with other gate run records are compared as heads', async ({ page }) => {
  await world(page, { runRecords: 4 });
  await page.goto(URL_DEV);
  await expect(page.locator('[data-heads-only]')).toContainText('not the merge candidate', {
    timeout: 30_000,
  });
  await expect(page.getByRole('row', { name: /headcount/ })).toContainText(
    'This compares the branch heads',
  );
});

test('a catalog the server could not read leaves no answer unchanged', async ({ page }) => {
  await world(page, {
    catalog: { queries: [], warning: 'queries.json is malformed' },
    merge: (s) => preview(s, 7, { upToDate: true, gate: undefined }),
  });
  await page.goto(URL_DEV);
  await expect(page.locator('[data-state=unavailable]')).toContainText(
    'queries.json is malformed',
    { timeout: 30_000 },
  );
  await expect(state(page, 'open-items')).toHaveText('Unavailable');
  await expect(page.locator('[data-count=unchanged]')).toContainText('0');
});

test('a diverged source claims nothing about its answers', async ({ page }) => {
  const w = await world(page, {
    merge: (s) => preview(s, 7, { fastForward: false }),
  });
  await page.goto(URL_DEV);
  await expect(state(page, 'no-orphans')).toHaveText('Blocked', {
    timeout: 30_000,
  });
  await expect(state(page, 'team-list')).toHaveText('Unavailable');
  await expect(page.getByRole('row', { name: /team-list/ })).toContainText('Merge main into dev');
  expect(w.runs).toEqual([]);
});

test('a new commit marks the board stale until it is read again', async ({ page }) => {
  await page.clock.install();
  const w = await world(page);
  await page.goto(URL_DEV);
  await expect(state(page, 'team-list')).toHaveText('Changed', {
    timeout: 30_000,
  });
  w.dev = 8;
  await page.clock.fastForward(16_000);
  const stale = page.locator('[data-phase=stale]');
  await expect(stale).toContainText('dev moved from commit 7 to 8.');
  await expect(state(page, 'team-list')).toHaveText('Changed');
  await stale.getByRole('button', { name: 'Refresh now' }).click();
  await expect(stale).toHaveCount(0);
  await expect(page.getByRole('heading', { name: 'dev@8 into main@4' })).toBeVisible();
});

test('a failed refresh keeps the board and marks it stale', async ({ page }) => {
  await world(page);
  await page.goto(URL_DEV);
  await expect(state(page, 'team-list')).toHaveText('Changed', {
    timeout: 30_000,
  });
  await page.route(/\/api\/v1\/datasets\/rel\/merge$/, offline, { times: 1 });
  await page.getByRole('button', { name: 'Refresh', exact: true }).click();
  await expect(page.locator('[data-phase=stale]')).toContainText('offline');
  await expect(state(page, 'team-list')).toHaveText('Changed');
});

for (const [phase, status, text] of [
  ['unauthorized', 403, 'You may not read this release.'],
  ['unsupported', 501, 'This server cannot preview a merge.'],
  ['unavailable', 500, 'The release could not be read.'],
] as const) {
  test(`a merge preview answered ${status} shows ${phase}`, async ({ page }) => {
    await world(page);
    const held = await hold(page, /\/api\/v1\/datasets\/rel\/merge$/, (r) =>
      r.fulfill({ status, json: { error: 'refused' } }),
    );
    await page.goto(URL_DEV);
    await held.asked;
    await expect(page.locator('[data-phase=loading]')).toBeVisible();
    await held.release();
    await expect(page.locator(`[data-phase=${phase}]`)).toContainText(text);
    await expect(page.getByRole('list', { name: 'Answers by state' })).toHaveCount(0);
  });
}

for (const [kind, status] of [
  ['unauthorized', 403],
  ['unsupported', 404],
  ['unavailable', 500],
] as const) {
  test(`gate suites answered ${status} leave the answers with an ${kind} notice`, async ({
    page,
  }) => {
    await world(page, {
      gate: (r) => r.fulfill({ status, json: { error: 'refused' } }),
      merge: (s) => preview(s, 7, { gate: undefined }),
    });
    await page.goto(URL_DEV);
    await expect(state(page, 'team-list')).toHaveText('Changed', {
      timeout: 30_000,
    });
    await expect(page.locator(`[data-state=${kind}]`)).toContainText('The required gate suites');
    await expect(page.getByRole('region', { name: 'Answers with no known gate' })).toBeVisible();
  });
}

test('checks that could not be read are not said to pin nothing', async ({ page }) => {
  await world(page);
  await page.route(/\/rel(@\w+)?\/sparql(\?|$)/, (route) =>
    (route.request().postData() ?? '').includes('storedQueryVersion')
      ? route.fulfill({ status: 500, json: { error: 'refused' } })
      : route.fallback(),
  );
  await page.goto(URL_DEV);
  const gate = page.getByRole('region', { name: SUITE });
  await expect(gate).toContainText(
    '2 checks do not block the merge, but the board could not read what they pin.',
    { timeout: 30_000 },
  );
  await expect(gate).not.toContainText('no stored answer');
});

test('an answer that cannot be read is unavailable and can be read again', async ({ page }) => {
  await world(page);
  await page.route(
    /\/api\/v1\/datasets\/rel\/stored-queries\/team-list\/run\?.*branch=dev/,
    offline,
    { times: 1 },
  );
  await page.goto(URL_DEV);
  await expect(state(page, 'team-list')).toHaveText('Unavailable', {
    timeout: 30_000,
  });
  await state(page, 'team-list').click();
  await evidence(page).getByRole('button', { name: 'Compare again' }).click();
  await expect(state(page, 'team-list')).toHaveText('Changed');
});

test('late replies of another branch or dataset stay out of the board', async ({ page }) => {
  await world(page);
  const holdMerge = async (source: string, reply: (route: Route) => Promise<void>) => {
    const asked = Promise.withResolvers<void>();
    const gate = Promise.withResolvers<void>();
    const answered = Promise.withResolvers<void>();
    let first = true;
    await page.route(/\/api\/v1\/datasets\/rel\/merge$/, async (route) => {
      const body = JSON.parse(route.request().postData() ?? '{}') as { source?: string };
      if (!first || body.source !== source) return route.fallback();
      first = false;
      asked.resolve();
      await gate.promise;
      await reply(route).catch(() => {});
      answered.resolve();
    });
    return {
      asked: asked.promise,
      release: async () => {
        gate.resolve();
        await answered.promise;
        await page.evaluate(() => new Promise((r) => setTimeout(r, 100)));
      },
    };
  };
  const dev = await holdMerge('dev', (r) =>
    r.fulfill({ status: 403, json: { error: 'late refusal' } }),
  );
  await page.goto(URL_DEV);
  await dev.asked;
  await page.getByRole('combobox', { name: 'Source branch' }).selectOption('next');
  await expect(page.getByRole('heading', { name: 'next@9 into main@4' })).toBeVisible({
    timeout: 30_000,
  });
  await dev.release();
  await expect(page.getByText('late refusal')).toHaveCount(0);
  await expect(page.getByRole('heading', { name: 'next@9 into main@4' })).toBeVisible();

  const next = await holdMerge('next', (r) => r.fallback());
  await page.getByRole('button', { name: 'Refresh', exact: true }).click();
  await next.asked;
  await follow(page, '/ui/datasets/rel2/releases?source=dev&target=main');
  await expect(page.getByRole('heading', { name: 'dev@7 into main@4' })).toBeVisible();
  await next.release();
  await expect(page.getByRole('heading', { name: 'dev@7 into main@4' })).toBeVisible();
});

test('the merge page links to the board', async ({ page }) => {
  await world(page);
  await page.goto('/ui/datasets/rel/merge?source=dev&target=main');
  await page.getByRole('link', { name: 'Release board' }).click();
  await expect(page).toHaveURL(/\/ui\/datasets\/rel\/releases\?source=dev&target=main$/);
  await expect(page.getByRole('heading', { level: 1, name: 'Release board' })).toBeVisible();
});
