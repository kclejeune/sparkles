// The live plan of a running query (spec U04 §2 and §3.2) with a scripted progress stream:
// the tree with its states and the hot operator, **Stop** and **Stop and explain**, the
// connection that drops, the live counts on the pattern (A18), and the server page's list.

import { expect, test, type Page, type Route } from '@playwright/test';
import {
  editor,
  planOverlayOf,
  ranPatternPane,
  resultsRegion as results,
  runQuery,
} from '../helpers/query';

const QUERY = 'SELECT ?s ?o WHERE { ?s <http://example.org/p> ?o FILTER(?o != ?s) }';

const node = (id: string, operator: string, children: object[] = [], more: object = {}) => ({
  id,
  operator: {
    operator,
    description: '',
    columns: ['s', 'o'],
    sortedOn: [],
    estimatedRows: 100,
    estimatedCost: 1,
    actualRows: -1,
    timeMs: 0,
    cached: false,
    children: [],
    ...more,
  },
  materializes: false,
  fullInputBeforeOutput: false,
  growingState: false,
  complete: false,
  children,
});
const PLAN = node('0', 'Project', [
  node('0.0', 'Filter', [node('0.0.0', 'IndexScan', [], { patterns: [0] })]),
]);
const op = (id: string, state: string, rows: number, selfMs: number, totalMs: number) => ({
  id,
  state,
  rows,
  batches: 1,
  selfMs,
  totalMs,
});
const COUNTS = {
  elapsedMs: 1500,
  rowsSent: 12,
  operatorMemoryBytes: 4096,
  nodes: [
    op('0', 'running', 12, 10, 1500),
    op('0.0', 'running', 12, 1400, 1490),
    { ...op('0.0.0', 'running', 2000, 90, 90), fraction: 0.4, overEstimate: 20 },
  ],
  hotspots: [{ id: '0.0', operator: 'Filter', selfMs: 1400, share: 0.93, hot: true }],
};
const frame = (event: string, data: object) => `event: ${event}\ndata: ${JSON.stringify(data)}\n\n`;
const sse = (route: Route, body: string) =>
  route.fulfill({ contentType: 'text/event-stream', body });

/**
 * A server whose query runs until it is cancelled. The first stream drops after the counts,
 * and the next one waits for the end, which comes `lag` ms after the query's response. The
 * end of a query with a lag has rows of the scan that no event before it had.
 */
async function serve(page: Page, lag: number) {
  const seen = { id: '', header: '', streams: 0, cancelled: '' };
  let end = () => {};
  const ended = new Promise<void>((done) => (end = done));
  await page.route('**/uni/sparql', async (route) => {
    const sent = route.request().headers();
    if (route.request().method() !== 'POST' || !sent['sparkles-progress']) return route.fallback();
    seen.header = sent['sparkles-progress'];
    seen.id = sent['x-request-id'] ?? '';
    await ended;
    // the page may have given up the request by now
    await route
      .fulfill({ status: 499, json: { error: 'the query was cancelled', code: 'cancelled' } })
      .catch(() => {});
  });
  await page.route('**/api/v1/server/queries/**', async (route) => {
    const url = new URL(route.request().url());
    expect(url.pathname).toBe(`/api/v1/server/queries/${seen.id}`);
    if (route.request().method() === 'DELETE') {
      seen.cancelled = url.searchParams.get('registration') ?? '';
      end();
      return route.fulfill({ status: 202, json: {} });
    }
    const plan = frame('plan', { id: seen.id, registration: 'r1', plan: PLAN });
    if (++seen.streams === 1) return sse(route, plan + frame('progress', COUNTS));
    await ended;
    await new Promise((done) => setTimeout(done, lag));
    const nodes = COUNTS.nodes.map((n) => (lag && n.id === '0.0.0' ? { ...n, rows: 3456 } : n));
    const last = { ...COUNTS, nodes, id: seen.id, outcome: 'cancelled', rowsSent: 14, plan: PLAN };
    await sse(route, plan + frame('end', last)).catch(() => {});
  });
  return seen;
}

async function start(page: Page, lag = 0) {
  const seen = await serve(page, lag);
  await page.goto('/ui/query?ds=uni&at=');
  await expect(editor(page)).toBeVisible({ timeout: 30_000 });
  await runQuery(page, QUERY, { clear: true });
  const live = results(page).getByRole('region', { name: 'Live plan' });
  await expect(live).toBeVisible();
  return { seen, live };
}

test('a long query shows its operators, and Stop keeps them with the last counts', async ({
  page,
}) => {
  const { seen, live } = await start(page);
  expect(seen.header).toBe('true');
  expect(seen.id).not.toBe('');
  await expect(live.getByTestId('live-figures')).toContainText('12 rows sent');
  await expect(live.locator('.tr', { hasText: 'Filter' })).toContainText(
    'takes 93% of the time so far',
  );
  const scan = live.locator('.tr', { hasText: 'IndexScan' });
  await expect(scan).toContainText('2,000');
  await expect(scan.getByRole('progressbar')).toHaveAttribute('value', '0.4');
  await expect(live.locator('[aria-live="polite"]')).toHaveText(/Filter 0\.0 is running/);
  // the stream that dropped is opened again
  await expect.poll(() => seen.streams).toBeGreaterThan(1);
  await expect(live).toBeVisible();

  await live.getByRole('button', { name: 'Stop', exact: true }).click();
  await expect(results(page).getByText(/Stopped after .*The counts are partial\./)).toBeVisible();
  expect(seen.cancelled).toBe('r1');
  await expect(results(page).locator('.tr', { hasText: 'IndexScan' })).toContainText('2,000');
});

test('Stop waits for last counts that come after the response has failed', async ({ page }) => {
  const { seen, live } = await start(page, 400);
  await expect.poll(() => seen.streams).toBeGreaterThan(1);
  await live.getByRole('button', { name: 'Stop', exact: true }).click();
  await expect(results(page).getByText(/Stopped after .*The counts are partial\./)).toBeVisible();
  // the tree that stays has the counts of the end and not those from before it
  await expect(results(page).locator('.tr', { hasText: 'IndexScan' })).toContainText('3,456');
});

test('Stop and explain sends the plan with its counts to the explanation', async ({ page }) => {
  const { live } = await start(page);
  const sent = page.waitForRequest(
    (r) => new URL(r.url()).pathname === '/api/v1/datasets/uni/ai/query-explanations',
  );
  await live.getByRole('button', { name: 'Stop and explain' }).click();
  const body = (await sent).postDataJSON();
  expect(body).toMatchObject({ profile: 'given', query: QUERY });
  expect(body.error.code).toBe('cancelled');
  expect(body.plan.children[0]).toMatchObject({ operator: 'Filter', actualRows: 12 });
  await expect(results(page)).toContainText('Filter took');
});

test('A18: the pattern shows the live counts of the running query', async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem('sparkles.planOnPattern', 'true'));
  const { live } = await start(page);
  await page.getByRole('button', { name: 'Pattern', exact: true }).click();
  const canvas = page.getByRole('region', { name: 'Pattern', exact: true }).locator('.pcanvas');
  await expect
    .poll(async () => (await planOverlayOf(canvas))?.edges.map((e) => e[1]).join())
    .toContain('2,000');
  await expect(live).toBeVisible();
  await expect(ranPatternPane(page)).toHaveCount(0);
});

test('the server page lists running queries and opens the live plan of one', async ({ page }) => {
  let running = true;
  await page.route('**/api/v1/server/queries**', (route) => {
    const url = new URL(route.request().url());
    if (route.request().method() === 'DELETE') {
      expect(url.searchParams.get('registration')).toBe('r2');
      running = false;
      return route.fulfill({ status: 202, json: {} });
    }
    if (url.pathname === '/api/v1/server/queries')
      return route.fulfill({
        json: running
          ? [
              {
                registration: 'r2',
                id: 'slow',
                principal: 'alice',
                dataset: 'uni',
                branch: 'main',
                elapsedMs: 4200,
                state: 'running',
              },
            ]
          : [],
      });
    expect(url.pathname).toBe('/api/v1/server/queries/slow');
    expect(url.searchParams.get('registration')).toBe('r2');
    return sse(
      route,
      frame('plan', { id: 'slow', registration: 'r2', plan: PLAN }) +
        frame('end', { ...COUNTS, id: 'slow', outcome: 'ok', plan: PLAN }),
    );
  });
  await page.goto('/ui/admin/server');
  const card = page.getByRole('region', { name: 'Running queries' });
  await expect(card).toContainText('alice');
  await card.getByRole('button', { name: 'Live plan' }).click();
  const dialog = page.getByRole('dialog');
  await expect(dialog.getByRole('region', { name: 'Live plan' })).toContainText('Ended');
  await expect(dialog.locator('.tr', { hasText: 'IndexScan' })).toContainText('2,000');
  await page.keyboard.press('Escape');
  await card.getByRole('button', { name: 'Stop' }).click();
  await expect(card).toContainText('No running queries.');
});
