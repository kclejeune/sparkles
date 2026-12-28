// The Quality card's states against the mock server, which keeps no record: the tests
// answer the record's routes (docs/specs/U07-data-quality-and-schema-diagram.md §2).
import { expect, test, type Page } from '@playwright/test';
import { historyPanel, qualityCard, writeValidationPanel } from '../helpers/datasets';

const NAME = 'quality-states';
const SHAPES =
  '@prefix sh: <http://www.w3.org/ns/shacl#> . <urn:S> a sh:NodeShape; sh:targetClass <urn:P>; sh:property [ sh:path <urn:name>; sh:minCount 1 ] .';
const GROUP = {
  shape: 'urn:S',
  component: 'http://www.w3.org/ns/shacl#MinCountConstraintComponent',
  path: 'urn:name',
};
const entry = (commit: number, violation: number, introducedCount: number | null, more = {}) => ({
  commit,
  time: `2026-12-0${commit}T10:00:00Z`,
  kind: 'update',
  bySeverity: { violation, warning: 0, info: 0 },
  introducedCount,
  resolvedCount: 0,
  introducedByGroup: introducedCount ? [{ group: 0, count: introducedCount }] : [],
  truncated: false,
  ...more,
});
const TIMELINE = {
  dataset: NAME,
  language: 'shacl',
  head: 7,
  current: true,
  revision: '1-1',
  firstCommit: 3,
  recordedFrom: 3,
  more: false,
  groups: [GROUP],
  entries: [
    entry(3, 2, null, { start: true }),
    { commit: 4, time: '2026-12-04T10:00:00Z', kind: 'update', gap: 'bypassed' },
    entry(6, 5, 3, { base: 3 }),
  ],
};
const RESULTS = {
  dataset: NAME,
  language: 'shacl',
  head: 7,
  commit: 7,
  validated: 6,
  origin: 3,
  conforms: false,
  bySeverity: { violation: 5, warning: 0, info: 0 },
  truncated: false,
  groups: [
    {
      ...GROUP,
      count: 5,
      severity: 'violation',
      introducedIn: [{ commit: 6, count: 3, kind: 'update' }],
      introducedInOthers: 0,
      older: 2,
    },
  ],
};

type Answer = { status?: number; json: unknown };
async function record(page: Page, answers: Record<string, Answer | (() => Answer)>) {
  await page.route(`**/api/v1/datasets/${NAME}/validation/*`, (route) => {
    const what = new URL(route.request().url()).pathname.split('/').pop()!;
    const a = answers[what];
    const { status = 200, json } = typeof a === 'function' ? a() : a;
    return route.fulfill({ status, json });
  });
}

test.beforeEach(async ({ request }) => {
  await request.post('/api/v1/datasets', { data: { dbName: NAME, dbType: 'mem' } });
  await request.put(`/api/v1/datasets/${NAME}/settings/validation`, {
    data: { mode: 'warn', shapes: { inline: SHAPES } },
  });
});

test('no record and no access hide the card, and an error offers a retry', async ({ page }) => {
  await page.goto(`/ui/datasets/${NAME}`);
  // the first visit compiles the page
  await expect(writeValidationPanel(page)).toContainText('warn', { timeout: 15_000 });
  await expect(qualityCard(page)).toHaveCount(0);

  let answer: Answer = { status: 403, json: { error: 'limited to some graphs' } };
  const asked = page.waitForResponse((r) => r.url().includes('/timeline'));
  await record(page, { timeline: () => answer, results: { json: RESULTS } });
  await page.reload();
  await asked;
  await expect(writeValidationPanel(page)).toContainText('warn');
  await expect(qualityCard(page)).toHaveCount(0);

  answer = { status: 500, json: { error: 'the record cannot be read' } };
  await page.reload();
  await expect(qualityCard(page)).toContainText('the record cannot be read');
  answer = { json: TIMELINE };
  await qualityCard(page).getByRole('button', { name: 'Retry' }).click();
  await expect(qualityCard(page).getByRole('slider', { name: 'Commit' })).toBeVisible();
});

test('the chart, its keyboard and the table show the same commits', async ({ page }) => {
  await record(page, { timeline: { json: TIMELINE }, results: { json: RESULTS } });
  await page.goto(`/ui/datasets/${NAME}`);
  const card = qualityCard(page);
  await expect(
    card.getByRole('img', {
      name: 'Violations rose from 2 to 5 between commits 3 and 6, the largest jump at commit 6.',
    }),
  ).toBeVisible();
  await expect(card.getByRole('list', { name: 'Jumps' })).toContainText('commit 6');
  await expect(card).toContainText('commits without recorded results');
  const plot = card.getByRole('slider', { name: 'Commit' });
  await plot.focus();
  await expect(plot).toHaveAttribute('aria-valuetext', /^Commit 6 .* 5 violations · 3 introduced/);
  await plot.press('ArrowLeft');
  await expect(plot).toHaveAttribute('aria-valuetext', /^Commit 4 .*not validated/);
  await plot.press('Home');
  await expect(plot).toHaveAttribute('aria-valuetext', /^Commit 3 .*the record begins/);
  await plot.press('ArrowLeft');
  await expect(plot).toHaveAttribute('aria-valuenow', '0');
  await card.getByRole('combobox', { name: 'Axis' }).selectOption('time');
  await expect(plot).toBeVisible();

  await card.getByRole('button', { name: 'Table' }).click();
  const rows = card.getByRole('table', { name: 'Recorded commits' }).getByRole('row');
  await expect(rows).toHaveCount(4);
  await expect(rows.nth(1)).toContainText('5 violations');
  await expect(rows.nth(1)).toContainText('▲');
  await expect(rows.nth(2)).toContainText('Not validated');
});

test('a head without results says what records them', async ({ page }) => {
  await record(page, {
    timeline: { json: { ...TIMELINE, current: false } },
    results: { status: 404, json: { error: 'not recorded', code: 'not-recorded' } },
  });
  await page.goto(`/ui/datasets/${NAME}`);
  await expect(qualityCard(page)).toContainText('The next validated write records its results');
});

test('a long search and a backfill run as tasks', async ({ page }) => {
  const task = (id: string, state: string, more = {}) => ({
    id,
    kind: 'introduced',
    dataset: NAME,
    state,
    startedAt: '2026-12-07T10:00:00Z',
    ...more,
  });
  const found = {
    head: 7,
    validations: 14,
    more: false,
    results: [
      { key: 'a', commit: 2, exact: true, source: 'search' },
      { key: 'b', commit: 1, after: null, exact: false, source: 'search' },
    ],
  };
  await record(page, {
    timeline: { json: TIMELINE },
    results: { json: RESULTS },
    introduced: { status: 202, json: task('find-1', 'running') },
    backfill: {
      status: 409,
      json: { error: 'no commit can be read', code: 'nothing-to-backfill' },
    },
  });
  let polls = 0;
  await page.route('**/api/v1/server/tasks/find-1', (route) =>
    route.fulfill({
      json: polls++
        ? task('find-1', 'done', { finishedAt: '2026-12-07T10:00:01Z', detail: found })
        : task('find-1', 'running'),
    }),
  );
  await page.goto(`/ui/datasets/${NAME}`);
  const card = qualityCard(page);
  await expect(card).toContainText('2 older than the record');
  await card.getByRole('button', { name: /^Find the commits/ }).click();
  await expect(card).toContainText('1 in commit 2');
  await expect(card).toContainText('1 in commit 1 or before');
  await expect(card).toContainText('Commits before 3 are not validated.');
  await card.getByRole('button', { name: 'Backfill' }).click();
  await expect(page.getByText('no commit can be read')).toBeVisible();
  await expect(historyPanel(page)).toBeVisible();
});

test('two entries of one commit, a truncated head and an uncertain commit', async ({ page }) => {
  await record(page, {
    timeline: {
      json: {
        ...TIMELINE,
        entries: [
          entry(3, 2, null, { start: true }),
          entry(6, 5, 3, { base: 3, after: 3 }),
          entry(6, 40, 35, { base: 6, reconfigured: true }),
        ],
      },
    },
    results: {
      json: {
        ...RESULTS,
        truncated: true,
        groups: [],
        bySeverity: { violation: 300000, warning: 0, info: 0 },
      },
    },
  });
  await page.goto(`/ui/datasets/${NAME}`);
  const card = qualityCard(page);
  await expect(card).toContainText('300,000 violations');
  await expect(card).not.toContainText('No results at the head');
  await expect(card.getByRole('list', { name: 'Jumps' }).getByRole('listitem')).toHaveCount(1);
  await expect(card.getByRole('list', { name: 'Jumps' })).toContainText(
    'after commit 3, by commit 6',
  );
  await card.getByRole('button', { name: 'Table' }).click();
  const rows = card.getByRole('table', { name: 'Recorded commits' }).getByRole('row');
  await expect(rows).toHaveCount(4);
  await expect(rows.nth(1)).toContainText('new validation configuration');
});

test('an answer for an earlier choice of commits is dropped', async ({ page }) => {
  await record(page, { timeline: { json: TIMELINE }, results: { json: RESULTS } });
  let release = () => {};
  const held = new Promise<void>((done) => (release = done));
  let asked = '';
  await page.route(`**/api/v1/datasets/${NAME}/validation/results?*shape=*`, async (route) => {
    asked = new URL(route.request().url()).searchParams.get('at') ?? '';
    await held;
    // the page stopped the request
    await route.fulfill({ json: { ...RESULTS, total: 0, results: [] } }).catch(() => {});
  });
  await page.goto(`/ui/datasets/${NAME}`);
  const card = qualityCard(page);
  const group = card.getByRole('button', { name: /urn:S/ });
  await group.click();
  await expect.poll(() => asked).toBe('commit:7');
  await card.getByRole('combobox', { name: 'Range' }).selectOption({ label: 'Last 2,000 commits' });
  await expect(group).toHaveAttribute('aria-expanded', 'false');
  release();
  await expect(group).toHaveAttribute('aria-expanded', 'false');
  await expect(card.getByRole('list', { name: 'Results' })).toHaveCount(0);
});

test('a link removed during its lookup opens nothing', async ({ page }) => {
  await record(page, { timeline: { json: TIMELINE }, results: { json: RESULTS } });
  let release = () => {};
  const held = new Promise<void>((done) => (release = done));
  let asked = false;
  await page.route(`**/api/v1/datasets/${NAME}/commits?*before=7*`, async (route) => {
    asked = true;
    await held;
    await route.continue().catch(() => {});
  });
  await page.goto(`/ui/datasets/${NAME}`);
  await qualityCard(page).getByRole('link', { name: 'Changes of commit 6' }).click();
  await expect.poll(() => asked).toBe(true);
  await page.goBack();
  release();
  await expect(historyPanel(page).getByRole('textbox', { name: 'to', exact: true })).toHaveCount(0);
  await expect(page.getByText('Could not show commit 6')).toHaveCount(0);
});
