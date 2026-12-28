// The time slider against the mock backend (docs/specs/U01-time-slider.md, acceptance
// examples A1 to A6, A8 and A10 for Phase 1). The dataset `chrono` has three commits:
// 1 loads ex:alice ex:name "Alice" and ex:alice ex:knows ex:bob, 2 adds ex:bob ex:name "Bob",
// 3 replaces ex:alice ex:knows ex:bob with ex:alice ex:knows ex:carol. A snapshot s2 pins
// commit 2. The mock's seeded `foaf` history has no readable states, which is the gone case.

import {
  expect,
  test,
  type APIRequestContext,
  type Page,
  type Request,
  type Route,
} from '@playwright/test';
import { draftKey } from '../../src/lib/query-drafts';
import {
  atField,
  historySlider as slider,
  openHistorySlider,
  resultsGrid as grid,
  runQuery,
  seedQueryTab,
  sliderLeft as left,
  sliderRight as right,
} from '../helpers/query';

test.describe.configure({ mode: 'serial', timeout: 90_000 });

const QUERY = `PREFIX ex: <http://example.org/>
SELECT ?s ?o WHERE { ?s ex:knows ?o }`;

const update = (request: APIRequestContext, sparql: string, message: string, dataset = 'chrono') =>
  request
    .post(`/${dataset}/update`, {
      headers: { 'Content-Type': 'application/sparql-update', 'Sparkles-Commit-Message': message },
      data: `PREFIX ex: <http://example.org/> ${sparql}`,
    })
    .then((r) => expect(r.ok(), `update: ${message}`).toBe(true));

test.beforeAll(async ({ request }) => {
  const r = await request.post('/api/v1/datasets', {
    data: { dbName: 'chrono', dbType: 'persistent' },
  });
  if (r.status() === 409) return;
  expect(r.ok()).toBe(true);
  await update(
    request,
    'INSERT DATA { ex:alice ex:name "Alice" . ex:alice ex:knows ex:bob }',
    'Load Alice',
  );
  await update(request, 'INSERT DATA { ex:bob ex:name "Bob" }', 'Add Bob');
  await update(
    request,
    'DELETE DATA { ex:alice ex:knows ex:bob } ; INSERT DATA { ex:alice ex:knows ex:carol }',
    'Alice knows Carol now',
  );
  const s = await request.post('/api/v1/datasets/chrono/snapshots', {
    data: { name: 's2', at: 'commit:2' },
  });
  expect(s.ok()).toBe(true);
});

test.beforeEach(async ({ page }) => {
  await seedQueryTab(page, 'chrono', QUERY);
});

// Result labels and other lookups share the endpoint. Only the editor query
// participates in the slider's request ordering, cancellation and failure checks.
const isSliderQuery = (req: Request, dataset = 'chrono') =>
  req.method() === 'POST' &&
  new URL(req.url()).pathname === `/${dataset}/sparql` &&
  req.postData()?.trimEnd() === QUERY; // the mock formatter adds a final newline

async function holdFormat(page: Page) {
  let capture!: (route: Route) => void;
  const pending = new Promise<Route>((resolve) => (capture = resolve));
  await page.route(/\/api\/v1\/tools\/format$/, capture, { times: 1 });
  return { pending };
}

function refuseCommit(route: Route, commit: number) {
  return route.fulfill({
    status: 410,
    json: {
      error: 'gone',
      message: `commit ${commit} is no longer reconstructable`,
      code: 'history-gone',
      commit,
      head: 3,
      reconstructable: [{ from: commit + 1, to: 3 }],
    },
  });
}

const run = (page: Page) => runQuery(page, undefined, { button: /^Run/ });
const openSlider = (page: Page) => openHistorySlider(page, '/carol');

test('A1: stepping back with the keyboard reads the earlier commits', async ({ page }) => {
  await openSlider(page);
  await expect(right(page)).toHaveAttribute('aria-valuenow', '3');
  await right(page).focus();
  await page.keyboard.press('ArrowLeft');
  await expect(grid(page)).toContainText('/bob');
  await page.keyboard.press('ArrowLeft');
  await expect(right(page)).toHaveAttribute('aria-valuenow', '1');
  await expect(grid(page)).not.toContainText('/carol');
  await expect(grid(page)).toContainText('/bob');
  await expect(grid(page).getByRole('row')).toHaveCount(2);
  await expect(slider(page)).toContainText('commit 1');
  // the At field is the same state
  await expect(atField(page)).toHaveValue('commit:1');
  // End returns to the head
  await page.keyboard.press('End');
  await expect(grid(page)).toContainText('/carol');
  await expect(atField(page)).toHaveValue('');
});

test('A2 and A3: compare marks the rows and a link restores them', async ({ page }) => {
  await openSlider(page);
  await right(page).focus();
  await page.keyboard.press('c');
  await expect(left(page)).toBeVisible();
  await expect(right(page)).toHaveAttribute('aria-valuenow', '3');
  // the left handle starts one commit back, commit 2; ex:alice knows ex:bob still held then
  await expect(left(page)).toHaveAttribute('aria-valuenow', '2');
  const added = grid(page).getByRole('row').filter({ hasText: '/carol' });
  await expect(added.getByRole('gridcell', { name: 'added' })).toHaveText('+');
  const removed = grid(page).getByRole('row').filter({ hasText: '/bob' });
  await expect(removed.getByRole('gridcell', { name: 'removed' })).toHaveText('−');
  await expect(slider(page).getByRole('status')).toHaveText('Commit 3: 1 row added, 1 removed');
  // the chips filter the rows
  const chips = page.getByRole('group', { name: 'Changes between the two commits' });
  await chips.getByRole('button', { name: /^added/ }).click();
  await expect(grid(page)).toContainText('/carol');
  await expect(grid(page)).not.toContainText('/bob');
  await chips.getByRole('button', { name: /^removed/ }).click();
  await expect(grid(page)).toContainText('/bob');
  await expect(grid(page)).not.toContainText('/carol');
  await chips.getByRole('button', { name: /^all/ }).click();
  // the address names the state
  const url = new URL(page.url());
  expect(url.searchParams.get('from')).toBe('commit:2');
  expect(url.searchParams.get('ds')).toBe('chrono');
  // reloading the link restores compare mode and the same table
  await page.reload();
  await expect(left(page)).toHaveAttribute('aria-valuenow', '2');
  await expect(right(page)).toHaveAttribute('aria-valuenow', '3');
  await expect(
    grid(page)
      .getByRole('row')
      .filter({ hasText: '/carol' })
      .getByRole('gridcell', { name: 'added' }),
  ).toBeVisible();
  await expect(
    grid(page)
      .getByRole('row')
      .filter({ hasText: '/bob' })
      .getByRole('gridcell', { name: 'removed' }),
  ).toBeVisible();
});

test('A4: S moves to the next named snapshot and the caption names it', async ({ page }) => {
  await openSlider(page);
  await right(page).focus();
  await page.keyboard.press('Home');
  await expect(right(page)).toHaveAttribute('aria-valuenow', '0');
  await page.keyboard.press('ArrowRight');
  await expect(right(page)).toHaveAttribute('aria-valuenow', '1');
  await page.keyboard.press('s');
  await expect(right(page)).toHaveAttribute('aria-valuenow', '2');
  await expect(slider(page)).toContainText('snapshot:s2');
  await page.keyboard.press('Shift+S');
  // there is no earlier snapshot, so the handle stays
  await expect(right(page)).toHaveAttribute('aria-valuenow', '2');
});

test('A10: every handle names its commit', async ({ page }) => {
  await openSlider(page);
  await right(page).focus();
  await page.keyboard.press('ArrowLeft');
  await expect(right(page)).toHaveAttribute(
    'aria-valuetext',
    /^commit 2, .+Add Bob|^commit 2, .+SPARQL update/,
  );
  await expect(right(page)).toHaveAttribute('aria-valuemin', '0');
  await expect(right(page)).toHaveAttribute('aria-valuemax', '3');
});

test('A8: Play visits the commits in order, one read at a time, and stops at the head', async ({
  page,
}) => {
  await page.clock.install();
  await page.addInitScript(() => localStorage.setItem('sparkles.formatOnRun', 'true'));
  await openSlider(page);
  const seen: string[] = [];
  let inFlight = 0;
  let overlap = false;
  page.on('request', (req) => {
    if (isSliderQuery(req)) {
      inFlight++;
      if (inFlight > 1) overlap = true;
      seen.push(new URL(req.url()).searchParams.get('at') ?? 'head');
    }
  });
  page.on('requestfinished', (req) => {
    if (isSliderQuery(req)) inFlight--;
  });
  await right(page).focus();
  await page.keyboard.press('Home');
  await expect(right(page)).toHaveAttribute('aria-valuenow', '0');
  await expect(slider(page).getByRole('status')).toHaveText(/Commit 0:/);
  seen.length = 0;
  const format = await holdFormat(page);
  await slider(page).getByRole('combobox', { name: 'Play speed' }).selectOption('4');
  await slider(page).getByRole('button', { name: 'Play' }).click();
  const first = await format.pending;
  // Several 4× ticks pass while the first step is still preparing.
  await page.clock.fastForward(2000);
  await expect(right(page)).toHaveAttribute('aria-valuenow', '1');
  expect(seen).toEqual([]);
  await first.continue();
  await expect(right(page)).toHaveAttribute('aria-valuenow', '3', { timeout: 15_000 });
  await expect(slider(page).getByRole('button', { name: 'Play' })).toBeVisible();
  expect(seen).toEqual(['commit:1', 'commit:2', 'head']);
  expect(overlap).toBe(false);
});

test('A6: a commit the server can no longer read keeps the view and hatches the track', async ({
  page,
  request,
}) => {
  // the mock's demo history of a dataset made for this test: its commits before the head
  // are gone. The seeded `foaf` dataset cannot serve, because a backup restore in another
  // spec replaces its history with one that starts after commit 5.
  const made = await request.post('/api/v1/datasets', {
    data: { dbName: 'pruned', dbType: 'persistent', seedHistory: true },
  });
  expect(made.ok() || made.status() === 409).toBe(true);
  await page.addInitScript(() => {
    localStorage.setItem('sparkles.dataset', 'pruned');
    localStorage.setItem(
      'sparkles.queryTabs',
      JSON.stringify({
        tabs: [{ id: 't1', title: 'Query 1', query: 'SELECT ?s WHERE { ?s a ?t } LIMIT 3' }],
        active: 't1',
      }),
    );
  });
  await page.goto('/ui/query?at=commit%3A5');
  // the link reads commit 5, which the mock no longer holds: a toast names what is readable
  await expect(page.getByText('Commit 5 is no longer available')).toBeVisible();
  // the head of the dataset is the only commit that can be read
  const readable = page.getByText(/Available commits: \d+\./);
  await expect(readable).toBeVisible();
  const head = /Available commits: (\d+)\./.exec((await readable.textContent()) ?? '')?.[1];
  await expect(right(page)).toHaveAttribute('aria-valuenow', head ?? '');
  await expect(page.locator('input[list="at-options"]')).toHaveValue('');
  // the track marks the stretch as gone
  await expect(slider(page).getByText('gone')).toBeVisible();
});

test('A5: an entity history strip has a tick for each commit that changed the resource', async ({
  page,
}) => {
  await page.goto(`/ui/explore?ds=chrono&iri=${encodeURIComponent('http://example.org/alice')}`);
  const panel = page.getByRole('complementary', { name: 'Resource details' });
  await expect(panel.getByRole('table').first()).toContainText('carol');
  await panel.getByRole('button', { name: 'History', exact: true }).click();
  const bar = panel.getByRole('region', { name: 'Resource history time slider' });
  await expect(bar).toBeVisible();
  const handle = bar.getByRole('slider', { name: /^(Commit|Compared to)$/ });
  await expect(handle).toHaveAttribute('aria-valuemin', '1');
  await expect(handle).toHaveAttribute('aria-valuemax', '3');
  // commit 2 did not touch ex:alice, so the handle goes from commit 3 to commit 1
  await handle.focus();
  await page.keyboard.press('ArrowLeft');
  await expect(handle).toHaveAttribute('aria-valuenow', '1');
  await expect(panel.getByRole('table').first()).toContainText('bob');
  await expect(panel.getByRole('table').first()).not.toContainText('carol');
  // comparing lists the values added and removed, with the commit that changed them
  await page.keyboard.press('End');
  await page.keyboard.press('c');
  await expect(bar.getByRole('slider', { name: 'Compared from' })).toHaveAttribute(
    'aria-valuenow',
    '1',
  );
  const net = panel.getByRole('region', { name: 'Changes between the two commits' });
  await expect(net.locator('.net.add')).toContainText('carol');
  await expect(net.locator('.net.add')).toContainText('commit 3');
  await expect(net.locator('.net.add')).toContainText('Alice knows Carol now');
  await expect(net.locator('.net.remove')).toContainText('bob');
  await expect(net.locator('.net')).toHaveCount(2);
});

test('U2: a refused read in the middle of a scrub keeps the last result on screen', async ({
  page,
}) => {
  await openSlider(page);
  const reads: string[] = [];
  await page.route('**/chrono/sparql*', async (route) => {
    if (!isSliderQuery(route.request())) return route.continue();
    const at = new URL(route.request().url()).searchParams.get('at') ?? 'head';
    reads.push(at);
    if (at === 'commit:2') {
      // slow enough for the next move to supersede it
      await new Promise((r) => setTimeout(r, 1500));
      return route.continue().catch(() => {});
    }
    if (at === 'commit:1') return refuseCommit(route, 1);
    return route.continue();
  });
  await right(page).focus();
  await page.keyboard.press('ArrowLeft');
  await expect.poll(() => reads.includes('commit:2')).toBe(true);
  await page.keyboard.press('ArrowLeft');
  await expect(page.getByText('Commit 1 is no longer available')).toBeVisible();
  // the head's rows were put back without reading the head again
  await expect(right(page)).toHaveAttribute('aria-valuenow', '3');
  await expect(grid(page)).toContainText('/carol');
  await page.waitForTimeout(800);
  expect(reads).toEqual(['commit:2', 'commit:1']);
  await expect(grid(page)).toContainText('/carol');
});

// Hold the read of 2 while another tab or a drag takes over the shared slider.
async function holdSecond(page: Page, cacheFull = false) {
  let capture!: (route: Route) => void;
  const second = new Promise<Route>((resolve) => (capture = resolve));
  await page.route('**/chrono/sparql*', (route) => {
    if (!isSliderQuery(route.request())) return route.continue();
    const at = new URL(route.request().url()).searchParams.get('at');
    if (at === 'commit:2') return capture(route);
    if (at === 'commit:1') {
      if (!cacheFull) return refuseCommit(route, 1);
      // A cache refusal leaves 1 readable. Stepping back from 3 would mask a wrong left handle.
      return route.fulfill({ status: 507, json: { error: 'full', budget: 'history-memory' } });
    }
    return route.continue();
  });
  return { second };
}

async function expectSecond(page: Page) {
  await expect(right(page)).toHaveAttribute('aria-valuenow', '2');
  await expect(atField(page)).toHaveValue('commit:2');
  await expect(page).toHaveURL(/[?&]at=commit%3A2(&|$)/);
  await expect(grid(page)).toContainText('/bob');
  await expect(grid(page)).not.toContainText('/carol');
}

const historyButton = (page: Page) => page.getByRole('button', { name: 'History', exact: true });

test('U2: hiding History during a refusal restores At before the slider remounts', async ({
  page,
}) => {
  await openSlider(page);
  const { second } = await holdSecond(page);
  await right(page).press('ArrowLeft');
  const held = await second;
  await historyButton(page).click();
  await expect(slider(page)).toBeHidden();
  await expect(atField(page)).toHaveValue('commit:2');
  await refuseCommit(held, 2);
  await expect(page.getByText('Available commits: 3.')).toBeVisible();
  await expect(grid(page)).toContainText('/carol');
  await expect(atField(page)).toHaveValue('');
  await historyButton(page).click();
  await expect(right(page)).toHaveAttribute('aria-valuenow', '3');
  await expect(slider(page).getByText('gone')).toBeVisible();
  expect(new URL(page.url()).searchParams.get('at')).toBeNull();
});

test('U2: reopening History after a refusal can step to a newer commit', async ({
  page,
  request,
}, testInfo) => {
  // This dataset can advance without changing the three-commit fixture for other tests.
  const dataset = `chrono-advance-${testInfo.repeatEachIndex}-${testInfo.retry}`;
  const created = await request.post('/api/v1/datasets', {
    data: { dbName: dataset, dbType: 'persistent' },
  });
  expect(created.ok()).toBe(true);
  await update(request, 'INSERT DATA { ex:alice ex:knows ex:carol }', 'Load Alice', dataset);
  await update(request, 'INSERT DATA { ex:alice ex:name "Alice" }', 'Name Alice', dataset);
  await update(request, 'INSERT DATA { ex:carol ex:name "Carol" }', 'Name Carol', dataset);
  await page.route(`**/${dataset}/sparql*`, (route) => {
    const req = route.request();
    if (isSliderQuery(req, dataset) && new URL(req.url()).searchParams.get('at') === 'commit:2')
      return refuseCommit(route, 2);
    return route.continue();
  });
  // The shared legacy draft belongs to chrono. This fixture has its own scope.
  await page.addInitScript(
    ([key, query]) =>
      localStorage.setItem(
        key,
        JSON.stringify({
          tabs: [{ id: 't1', title: 'Query 1', query }],
          active: 't1',
        }),
      ),
    [draftKey(dataset, ''), QUERY],
  );
  await page.goto(`/ui/query?ds=${dataset}&at=`);
  await expect(grid(page)).toContainText('/carol');
  await expect(right(page)).toHaveAttribute('aria-valuenow', '3');
  await right(page).press('ArrowLeft');
  const notice = page.getByText('Commit 2 is no longer available', { exact: true });
  await expect(notice).toBeVisible();
  await page
    .locator('.toast')
    .filter({ has: notice })
    .getByRole('button', { name: 'Dismiss' })
    .click();
  await historyButton(page).click();
  await expect(slider(page)).toBeHidden();
  await update(request, 'INSERT DATA { ex:alice ex:knows ex:dina }', 'Alice knows Dina', dataset);
  await update(request, 'DELETE DATA { ex:alice ex:knows ex:dina }', 'Remove Dina', dataset);
  await historyButton(page).click();
  await expect(right(page)).toHaveAttribute('aria-valuenow', '5');
  await expect(
    slider(page)
      .locator('svg title')
      .filter({ hasText: /Commits? (?:\d+–)?2 (?:is|are) no longer available/ }),
  ).toHaveCount(1);
  await expect(notice).toHaveCount(0);
  const next = page.waitForRequest((req) => isSliderQuery(req, dataset));
  await right(page).press('ArrowLeft');
  expect(new URL((await next).url()).searchParams.get('at')).toBe('commit:4');
  await expect(grid(page)).toContainText('/dina');
  await expect(atField(page)).toHaveValue('commit:4');
});

test('U2: switching tabs with History hidden restores the successful selector', async ({
  page,
}) => {
  await openSlider(page);
  await right(page).press('ArrowLeft');
  await expectSecond(page);
  await page.getByRole('button', { name: 'New query tab' }).click();
  await right(page).press('End');
  await historyButton(page).click();
  await expect(atField(page)).toHaveValue('');
  await page.getByRole('tab', { name: 'Query 1' }).click();
  await expect(atField(page)).toHaveValue('commit:2');
  await historyButton(page).click();
  await expectSecond(page);
});

test('U2: returning to a zoomed tab draws its handle on the selected tick', async ({ page }) => {
  await page.route('**/api/v1/datasets/chrono/commits?*', (route) =>
    route.fulfill({
      json: {
        head: 11,
        firstRetained: 0,
        next: null,
        commits: Array.from({ length: 12 }, (_, seq) => ({
          seq,
          kind: 'update',
          timestamp: new Date(1_700_000_000_000 + seq * 1000).toISOString(),
        })).reverse(),
      },
    }),
  );
  await openSlider(page);
  const ticks = slider(page).locator('.tick-line');
  await expect(right(page)).toHaveAttribute('aria-valuenow', '11');
  await slider(page).getByRole('button', { name: 'Zoom in' }).click();
  await expect(ticks).toHaveCount(8);
  await page.getByRole('button', { name: 'New query tab' }).click();
  await right(page).press('Home');
  await expect(right(page)).toHaveAttribute('aria-valuenow', '0');
  await page.getByRole('tab', { name: 'Query 1' }).click();
  await expect(right(page)).toHaveAttribute('aria-valuenow', '11');
  await expect(ticks).toHaveCount(8);
  const tickX = await ticks.last().evaluate((el) => el.getBoundingClientRect().x);
  const handleX = await right(page).evaluate((el) => {
    const box = el.getBoundingClientRect();
    return box.left + box.width / 2;
  });
  expect(Math.abs(handleX - tickX)).toBeLessThan(1);
  await right(page).click();
  await expect(right(page)).toHaveAttribute('aria-valuenow', '11');
  await expect(atField(page)).toHaveValue('');
});

for (const background of ['succeeds', 'is refused', 'exceeds the cache'] as const) {
  test(`U2: a read that ${background} in another tab keeps that tab's own selection`, async ({
    page,
  }) => {
    await openSlider(page);
    const { second } = await holdSecond(page);
    await right(page).press('ArrowLeft');
    const held = await second;
    const tab = page.getByRole('tab', { name: 'Query 1' });
    await expect(tab.locator('.spinner')).toBeVisible();
    await page.getByRole('button', { name: 'New query tab' }).click();
    if (background === 'succeeds') {
      await held.continue();
    } else {
      // The blank tab moves independently and sends no read.
      await right(page).press('ArrowLeft');
      await expect(atField(page)).toHaveValue('commit:1');
      if (background === 'is refused') await refuseCommit(held, 2);
      else
        await held.fulfill({
          status: 507,
          json: { error: 'full', budget: 'history-memory', limit: 1024 },
        });
    }
    await expect(tab.locator('.spinner')).toBeHidden();
    const notice = page.getByText(/Commit 2 is no longer available|needs more history cache/);
    await expect(notice).toHaveCount(0);
    await expect(slider(page).getByText('gone')).toHaveCount(0);
    const expected = background === 'succeeds' ? '2' : '1';
    await expect(right(page)).toHaveAttribute('aria-valuenow', expected);
    await expect(atField(page)).toHaveValue(`commit:${expected}`);
    await tab.click();
    if (background !== 'succeeds') {
      await expect(right(page)).toHaveAttribute('aria-valuenow', '3');
      await expect(atField(page)).toHaveValue('');
      await expect(grid(page)).toContainText('/carol');
      await expect(notice).toBeVisible();
      if (background === 'is refused') {
        await expect(page.getByText('Available commits: 3.')).toBeVisible();
        await expect(slider(page).getByText('gone')).toBeVisible();
      } else {
        await expect(page.getByText('The limit is 1.0 KiB.')).toBeVisible();
        await expect(slider(page).getByText('gone')).toHaveCount(0);
      }
      await page
        .locator('.toast')
        .filter({ has: notice })
        .getByRole('button', { name: 'Dismiss' })
        .click();
      await page.getByRole('tab', { name: 'Query 2' }).click();
      await expect(slider(page).getByText('gone')).toHaveCount(0);
      await tab.click();
      await expect(notice).toHaveCount(0);
      if (background === 'is refused') {
        await expect(slider(page).getByText('gone')).toBeVisible();
        const next = page.waitForRequest(isSliderQuery);
        await right(page).press('ArrowLeft');
        expect(new URL((await next).url()).searchParams.get('at')).toBeNull();
        await expect(right(page)).toHaveAttribute('aria-valuenow', '3');
      }
      return;
    }
    await expectSecond(page);
    await right(page).press('ArrowLeft');
    await expect(page.getByText('Commit 1 is no longer available')).toBeVisible();
    await expectSecond(page);
  });
}

for (const side of ['right', 'left', 'abandoned'] as const) {
  test(`U2: completing a read during a drag cannot accept the preview (${side})`, async ({
    page,
  }) => {
    await page.clock.install();
    await openSlider(page);
    const { second } = await holdSecond(page, side === 'left');
    await right(page).press(side === 'left' ? 'c' : 'ArrowLeft');
    const held = await second;
    const handle = side === 'left' ? left(page) : right(page);
    await expect(handle).toHaveAttribute('aria-valuenow', '2');
    // Freeze the 250 ms debounce. Chrono starts at 0, so its second tick is 1.
    const tick = slider(page).locator('.tick-line').nth(1);
    const x = await tick.evaluate((el) => el.getBoundingClientRect().x);
    await handle.hover();
    await page.clock.pauseAt(await page.evaluate(() => Date.now() + 1000));
    await page.mouse.down();
    await page.mouse.move(x, await handle.evaluate((el) => el.getBoundingClientRect().y + 8));
    await expect(handle).toHaveAttribute('aria-valuenow', '1');
    await expect(page).toHaveURL(side === 'left' ? /from=commit%3A2/ : /at=commit%3A2/);
    if (side === 'abandoned') {
      await refuseCommit(held, 2);
      await expect(page.getByRole('button', { name: 'Cancel', exact: true })).toBeHidden();
      await expect(handle).toHaveAttribute('aria-valuenow', '1');
      await page.keyboard.press('h');
      await expect(slider(page)).toBeHidden();
      await page.mouse.up();
      await page.clock.resume();
      await expect(atField(page)).toHaveValue('');
      await historyButton(page).click();
      await expect(right(page)).toHaveAttribute('aria-valuenow', '3');
      await expect(grid(page)).toContainText('/carol');
      await expect(page.getByText('Commit 2 is no longer available')).toHaveCount(0);
      return;
    }
    await held.continue();
    await expect(slider(page).getByRole('status')).toHaveText(
      side === 'left' ? /Commit 3: 1 row added, 1 removed/ : /Commit 2:/,
    );
    await expect(handle).toHaveAttribute('aria-valuenow', '1');
    await page.mouse.up();
    await page.clock.resume();
    if (side === 'right') {
      await expect(page.getByText('Commit 1 is no longer available')).toBeVisible();
      await expectSecond(page);
    } else {
      await expect(page.getByText(/needs more history cache/)).toBeVisible();
      await expect(left(page)).toHaveAttribute('aria-valuenow', '2');
      await expect(right(page)).toHaveAttribute('aria-valuenow', '3');
      await expect(atField(page)).toHaveValue('');
      await expect(page).toHaveURL(/[?&]from=commit%3A2(&|$)/);
      await expect(grid(page)).toContainText('/bob');
      await expect(grid(page)).toContainText('/carol');
    }
  });
}

for (const earlier of ['succeeds', 'is refused'] as const) {
  test(`U2: an earlier read that ${earlier} during formatting cannot move the new handle`, async ({
    page,
  }) => {
    await page.addInitScript(() => localStorage.setItem('sparkles.formatOnRun', 'true'));
    await openSlider(page);
    const reads: string[] = [];
    let capture!: (route: Route) => void;
    const pending = new Promise<Route>((resolve) => (capture = resolve));
    await page.route('**/chrono/sparql*', (route) => {
      if (!isSliderQuery(route.request())) return route.continue();
      const at = new URL(route.request().url()).searchParams.get('at') ?? 'head';
      reads.push(at);
      if (at === 'commit:2') return capture(route);
      if (at === 'commit:1') return refuseCommit(route, 1);
      return route.continue();
    });
    await right(page).press('ArrowLeft');
    const second = await pending;
    const format = await holdFormat(page);
    await right(page).press('ArrowLeft');
    const first = await format.pending;
    const cancel = page.getByRole('button', { name: 'Cancel', exact: true });
    await expect(cancel).toBeVisible();
    if (earlier === 'succeeds') await second.continue();
    else await refuseCommit(second, 2);
    await expect(cancel).toBeHidden();
    await expect(right(page)).toHaveAttribute('aria-valuenow', '1');
    await expect(grid(page)).toContainText('/carol');
    await first.continue();
    await expect(page.getByText('Commit 1 is no longer available')).toBeVisible();
    await expect(right(page)).toHaveAttribute('aria-valuenow', '3');
    await expect(atField(page)).toHaveValue('');
    await expect(grid(page)).toContainText('/carol');
    expect(reads).toEqual(['commit:2', 'commit:1']);
  });
}

test('U2: Play stops on a read that fails and leaves the handle on that commit', async ({
  page,
}) => {
  await openSlider(page);
  await page.getByRole('button', { name: 'New query tab' }).click();
  await runQuery(page, QUERY);
  await expect(grid(page)).toContainText('/carol');
  const reads: string[] = [];
  await page.route('**/chrono/sparql*', (route) => {
    if (!isSliderQuery(route.request())) return route.continue();
    const at = new URL(route.request().url()).searchParams.get('at') ?? 'head';
    reads.push(at);
    if (at !== 'commit:2') return route.continue();
    if (reads.length > 2) return refuseCommit(route, 2);
    return route.fulfill({
      status: 408,
      contentType: 'application/json',
      body: JSON.stringify({ error: 'timeout', message: 'the query timed out' }),
    });
  });
  await right(page).focus();
  await page.keyboard.press('Home');
  await expect(right(page)).toHaveAttribute('aria-valuenow', '0');
  await expect(slider(page).getByRole('status')).toHaveText(/Commit 0:/);
  reads.length = 0;
  await slider(page).getByRole('combobox', { name: 'Play speed' }).selectOption('4');
  await slider(page).getByRole('button', { name: 'Play' }).click();
  await expect(page.locator('.error-box')).toBeVisible();
  await expect(slider(page).getByRole('button', { name: 'Play' })).toBeVisible();
  // nothing steps on and overwrites the error
  await page.waitForTimeout(1500);
  expect(reads).toEqual(['commit:1', 'commit:2']);
  await expect(right(page)).toHaveAttribute('aria-valuenow', '2');
  await expect(page.locator('.error-box')).toBeVisible();
  await page.getByRole('tab', { name: 'Query 1' }).click();
  await expect(right(page)).toHaveAttribute('aria-valuenow', '3');
  await page.getByRole('tab', { name: 'Query 2' }).click();
  await expect(page.locator('.error-box')).toBeVisible();
  await expect(right(page)).toHaveAttribute('aria-valuenow', '2');
  await expect(atField(page)).toHaveValue('commit:2');
  await expect(page).toHaveURL(/[?&]at=commit%3A2(&|$)/);
  const retry = page.waitForRequest(isSliderQuery);
  await run(page);
  expect(new URL((await retry).url()).searchParams.get('at')).toBe('commit:2');
  await expect(page.getByText('Commit 2 is no longer available')).toBeVisible();
  // The timeout owned Retry. Commit 1 was the last state that actually produced rows.
  await expect(right(page)).toHaveAttribute('aria-valuenow', '1');
  await expect(atField(page)).toHaveValue('commit:1');
  await expect(grid(page)).toContainText('/bob');
});

test('U2: cancelling a timed-out retry restores the last successful selector and rows', async ({
  page,
}) => {
  await openSlider(page);
  await expect(right(page)).toHaveAttribute('aria-valuenow', '3');
  let capture!: (route: Route) => void;
  const pending = new Promise<Route>((resolve) => (capture = resolve));
  let timedOut = false;
  await page.route('**/chrono/sparql*', (route) => {
    const req = route.request();
    if (!isSliderQuery(req) || new URL(req.url()).searchParams.get('at') !== 'commit:2')
      return route.continue();
    if (timedOut) return capture(route);
    timedOut = true;
    return route.fulfill({ status: 408, json: { error: 'the query timed out' } });
  });
  await right(page).press('ArrowLeft');
  await expect(page.locator('.error-box')).toBeVisible();
  await expect(atField(page)).toHaveValue('commit:2');
  await run(page);
  const retry = await pending;
  expect(new URL(retry.request().url()).searchParams.get('at')).toBe('commit:2');
  const cancel = page.getByRole('button', { name: 'Cancel', exact: true });
  await cancel.click();
  await expect(cancel).toBeHidden();
  await retry.abort().catch(() => {});

  const expectHead = async () => {
    await expect(grid(page)).toContainText('/carol');
    await expect(slider(page).getByRole('status')).toHaveText('Commit 3: 1 row');
    await expect(right(page)).toHaveAttribute('aria-valuenow', '3');
    await expect(atField(page)).toHaveValue('');
    await expect(page).not.toHaveURL(/[?&]at=/);
  };
  await expectHead();
  await page.getByRole('button', { name: 'New query tab' }).click();
  await right(page).press('ArrowLeft');
  await expect(atField(page)).toHaveValue('commit:2');
  await page.getByRole('tab', { name: 'Query 1' }).click();
  await expectHead();
});

test('Escape closes History without moving the revision or reading head', async ({ page }) => {
  await openSlider(page);
  await right(page).focus();
  await page.keyboard.press('ArrowLeft');
  await expect(grid(page)).toContainText('/bob');
  await page.keyboard.press('Escape');
  await expect(slider(page)).toBeHidden();
  await expect(grid(page)).toContainText('/bob');
  const at = new URL(page.url()).searchParams.get('at');
  expect(at).toBeTruthy();
  await expect(page.locator('input[list="at-options"]')).toHaveValue(at!);
});

test.describe('Memory', () => {
  const ANA = 'http://example.org/ana';
  const note = (request: APIRequestContext, sparql: string) =>
    request
      .post('/notes/update', {
        headers: { 'Content-Type': 'application/sparql-update' },
        data: `PREFIX ex: <http://example.org/> ${sparql}`,
      })
      .then((r) => expect(r.ok()).toBe(true));

  test.beforeAll(async ({ request }) => {
    const r = await request.post('/api/v1/datasets', {
      data: { dbName: 'notes', dbType: 'persistent' },
    });
    if (r.status() === 409) return;
    expect(r.ok()).toBe(true);
    await note(request, 'INSERT DATA { ex:ana ex:memberOf ex:platform }');
    await note(
      request,
      'DELETE DATA { ex:ana ex:memberOf ex:platform } ; INSERT DATA { ex:ana ex:memberOf ex:payments . ex:ana ex:email "ana@example.org" }',
    );
  });

  test('a recall that a later move supersedes is aborted', async ({ page, request }) => {
    await page.goto(`/ui/explore?ds=notes&iri=${encodeURIComponent(ANA)}&view=memory`);
    const memory = page.getByLabel('Memory', { exact: true });
    await expect(memory.getByRole('region', { name: /Facts about/ })).toContainText('payments');
    await memory.getByRole('button', { name: /^As of/ }).click();
    const bar = page.getByRole('region', { name: 'Memory time slider' });
    const handle = bar.getByRole('slider', { name: /^(Commit|Compared to)$/ });
    // hold the read of the earlier state, so that the move back to the head arrives while it runs
    await page.route('**/api/v1/datasets/notes/memory/recall', (route) =>
      route.continue({ url: `${route.request().url()}?mockDelay=3000` }).catch(() => {}),
    );
    await handle.focus();
    await page.keyboard.press('ArrowLeft');
    await page.waitForTimeout(700);
    await page.keyboard.press('End');
    await expect
      .poll(async () => {
        const aborted = (await (await request.get('/$/mock/aborted')).json()) as string[];
        return aborted.filter((r) => r.includes('/api/v1/datasets/notes/memory/recall')).length;
      })
      .toBeGreaterThan(0);
  });

  test('the as-of slider reads the facts at a commit and compare lists what changed', async ({
    page,
  }) => {
    await page.goto(`/ui/explore?ds=notes&iri=${encodeURIComponent(ANA)}&view=memory`);
    const memory = page.getByLabel('Memory', { exact: true });
    const facts = memory.getByRole('region', { name: /Facts about/ });
    await expect(facts).toContainText('payments');
    await memory.getByRole('button', { name: /^As of/ }).click();
    const bar = page.getByRole('region', { name: 'Memory time slider' });
    const handle = bar.getByRole('slider', { name: /^(Commit|Compared to)$/ });
    await handle.focus();
    await page.keyboard.press('ArrowLeft');
    await expect(facts).toContainText('platform');
    await expect(facts).not.toContainText('payments');
    await expect(memory).toContainText('Read at commit 1');
    // comparing marks the facts that were added and superseded
    await page.keyboard.press('End');
    await expect(facts).toContainText('payments');
    await page.keyboard.press('c');
    const changes = memory.getByRole('region', { name: 'Changed facts' });
    await expect(changes.getByText('added').first()).toBeVisible();
    await expect(changes.locator('.change.added')).toHaveCount(2);
    await expect(changes.locator('.change.superseded')).toContainText('platform');
    await expect(changes.locator('.change.superseded')).toContainText('Uncertain');
  });

  test('a missing entity and absent withdrawal history stay uncertain', async ({ page }) => {
    await page.route('**/api/v1/datasets/notes/memory/recall', async (route) => {
      const earlier = route.request().postDataJSON().at === 'commit:1';
      const subject = '<' + ANA + '>';
      await route.fulfill({
        json: {
          dataset: 'notes',
          commit: earlier ? 1 : 2,
          prefixes: {},
          truncated: false,
          conflicts: [],
          citations: earlier ? [{ id: 1, graph: 'g', reifier: 'r' }] : [],
          entities: earlier
            ? [
                {
                  iri: subject,
                  hop: 0,
                  types: [],
                  facts: [{ s: subject, p: '<urn:team>', o: '"removed"', citation: 1 }],
                },
              ]
            : [],
        },
      });
    });
    await page.goto(`/ui/explore?ds=notes&iri=${encodeURIComponent(ANA)}&view=memory`);
    const memory = page.getByLabel('Memory', { exact: true });
    await memory.getByRole('button', { name: /^As of/ }).click();
    const bar = page.getByRole('region', { name: 'Memory time slider' });
    const handle = bar.getByRole('slider', { name: /^(Commit|Compared to)$/ });
    await handle.focus();
    await page.keyboard.press('ArrowLeft');
    await expect(memory).toContainText('removed');
    await page.keyboard.press('End');
    await expect(memory).not.toContainText('removed');
    await page.keyboard.press('c');
    const changes = memory.getByRole('region', { name: 'Changed facts' });
    await expect(changes).toContainText('removed');
    await expect(changes).toContainText('Uncertain · no longer visible');
  });
});
