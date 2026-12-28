// Replies that arrive after the view moved on. Each test holds a request back, starts a newer
// one or leaves its scope, and then releases the old answer, which must not reach the page.

import { expect, test } from '@playwright/test';
import { choosePathEnd, pathsPanel } from '../helpers/explore';
import { selectDataset } from '../helpers/query';
import { follow, hold, offline } from '../helpers/held';
import { ontologyUrl } from '../helpers/workbench';

test.describe.configure({ timeout: 60_000 });

const UNI = 'http://example.org/uni#';

test('the Communities tab drops the failure of the dataset before', async ({ page }) => {
  const foaf = await hold(page, '**/api/v1/datasets/foaf/ai/graphrag', offline);
  const org = await hold(page, '**/api/v1/datasets/org/ai/graphrag', (r) => r.fallback());
  await page.goto('/ui/datasets/foaf?tab=communities');
  await foaf.asked;
  await follow(page, '/ui/datasets/org?tab=communities');
  await org.asked;
  await foaf.release();
  await expect(page.getByText('Could not load the communities')).toHaveCount(0);
  await org.release();
  await expect(page.getByText('Could not load the communities')).toHaveCount(0);
});

test('the locks dialog shows neither the error nor the locks of the repository before', async ({
  page,
}) => {
  const lock = {
    id: 'lock-of-local',
    kind: 'shared',
    operation: 'backup',
    holder: { host: 'host-of-local', pid: 1, version: '0' },
    created: '2026-01-01T00:00:00Z',
    lastModified: '2026-01-01T00:00:00Z',
    stale: false,
  };
  await page.goto('/ui/admin/backups?tab=repositories');
  const locks = page.getByRole('button', { name: 'Locks', exact: true });
  await expect(locks.nth(1)).toBeVisible();
  let asked = 0;
  await page.route('**/api/v1/server/backups/repositories/*/locks', (r) =>
    asked++ ? r.fulfill({ json: { locks: [] } }) : offline(r),
  );
  const dialog = page.getByRole('dialog', { name: /^Locks: / });
  await locks.nth(0).click();
  await expect(dialog.locator('.error-box')).toContainText('offline');
  await dialog.getByRole('button', { name: 'Close' }).last().click();

  // the second repository is still loading, so only the error of the first could show
  const second = await hold(page, '**/api/v1/server/backups/repositories/*/locks', (r) =>
    r.fallback(),
  );
  await locks.nth(1).click();
  await second.asked;
  await expect(dialog).toContainText('Loading…');
  await expect(dialog.locator('.error-box')).toHaveCount(0);
  await second.release();
  await expect(dialog).toContainText('No locks.');
  await dialog.getByRole('button', { name: 'Close' }).last().click();

  const late = await hold(page, '**/api/v1/server/backups/repositories/*/locks', (r) =>
    r.fulfill({ json: { locks: [lock] } }),
  );
  await locks.nth(0).click();
  await late.asked;
  await dialog.getByRole('button', { name: 'Close' }).last().click();
  await locks.nth(1).click();
  await expect(dialog).toContainText('No locks.');
  await late.release();
  await expect(dialog).toContainText('No locks.');
  await expect(dialog).not.toContainText('host-of-local');
});

test('a failed retention preview stays out of the next policy’s dialog', async ({ page }) => {
  await page.goto('/ui/admin/backups?tab=policies');
  const buttons = page.getByRole('row').getByRole('button', { name: 'Retention' });
  await expect(buttons.nth(1)).toBeVisible();
  await page.route('**/api/v1/server/backups/policies/*/retention?dryRun=true', (r) =>
    r.fulfill({ json: { dryRun: true, delete: [], keep: [] } }),
  );
  const late = await hold(
    page,
    '**/api/v1/server/backups/policies/*/retention?dryRun=true',
    offline,
  );
  await buttons.nth(0).click();
  await late.asked;
  const dialog = page.getByRole('dialog', { name: /^Retention of / });
  await dialog.getByRole('button', { name: 'Close' }).last().click();
  await buttons.nth(1).click();
  await expect(dialog).toContainText('Nothing to delete.');
  await late.release();
  await expect(dialog).toContainText('Nothing to delete.');
  await expect(dialog.locator('.error-box')).toHaveCount(0);
});

for (const [button, dialogName, path, field, run] of [
  ['Compare', 'Compare the schema with an earlier state', 'diff', 'From', 'Compare'],
  ['Draft shapes', 'Draft shapes from the data', 'shapes', 'Support', 'Draft'],
] as const) {
  test(`a superseded run of ${button} leaves the newer one busy`, async ({ page }) => {
    await page.goto('/ui/explore?ds=foaf&tab=schema');
    await page.getByRole('button', { name: button, exact: true }).click();
    const dialog = page.getByRole('dialog', { name: dialogName });
    const input = dialog.getByLabel(field);
    if (field === 'From') await input.fill('1');
    const url = (u: URL) => u.pathname === `/api/v1/datasets/foaf/schema/${path}`;
    const newer = await hold(page, url, offline);
    const older = await hold(page, url, (r) => r.fallback());
    await input.press('Enter');
    await older.asked;
    await input.press('Enter');
    await newer.asked;
    await older.release();
    const go = dialog.getByRole('button', { name: run, exact: true });
    await expect(go).toBeDisabled();
    await expect(go.locator('.spinner')).toBeVisible();
    await newer.release();
    await expect(go).toBeEnabled();
  });
}

test('opening a second class of the overview keeps its spinner', async ({ page }) => {
  await page.goto('/ui/explore?ds=org');
  const overview = page.getByTestId('overview');
  await expect(overview).toBeVisible();
  await page.keyboard.press('Shift+O');
  const open = overview.getByRole('table').getByRole('button', { name: /^Open/ });
  await expect(open.nth(1)).toBeVisible();
  const newer = await hold(page, '**/api/v1/datasets/org/graph/groups', (r) => r.fallback());
  const older = await hold(page, '**/api/v1/datasets/org/graph/groups', (r) => r.fallback());
  await open.nth(0).click();
  await older.asked;
  await open.nth(1).click();
  await newer.asked;
  await older.release();
  await expect(overview.getByLabel('Opening')).toBeVisible();
  await newer.release();
  await expect(overview.getByLabel('Opening')).toHaveCount(0);
});

test('Show more of the top classes drops a page of the graph before', async ({ page }) => {
  const term = (iri: string) => ({
    iri,
    label: iri.split('#')[1],
    labelLang: null,
    shortForm: null,
    kinds: ['class'],
    deprecated: false,
    children: 0,
    parents: 0,
  });
  await page.route('**/api/v1/datasets/uni/ontology/hierarchy?*', async (route) => {
    const q = new URL(route.request().url()).searchParams;
    const other = q.get('graph') === 'urn:other';
    const name = `${other ? 'Other' : 'Default'}${Number(q.get('offset') ?? 0)}`;
    if (q.get('offset') === '1' && !other && failNext) return offline(route);
    await route.fulfill({
      json: {
        dataset: 'uni',
        commit: 1,
        kind: 'class',
        node: null,
        children: [term(UNI + name)],
        total: 2,
        offset: Number(q.get('offset') ?? 0),
        limit: 50,
        next: q.get('offset') ? null : 1,
        order: 'label',
      },
    });
  });
  let failNext = true;
  await page.goto('/ui/browse?ds=uni');
  const top = page.getByRole('region', { name: 'Top classes' });
  await expect(top).toContainText('Default0');
  await top.getByRole('button', { name: 'Show more' }).click();
  await expect(page.locator('.toast')).toContainText('offline');
  await expect(top.getByRole('button', { name: 'Show more' })).toBeEnabled();

  failNext = false;
  const late = await hold(page, /hierarchy\?.*offset=1/, (r) => r.fallback());
  await top.getByRole('button', { name: 'Show more' }).click();
  await late.asked;
  await follow(page, `/ui/browse?ds=uni&graph=${encodeURIComponent('urn:other')}`);
  await expect(top).toContainText('Other0');
  await late.release();
  await expect(top).not.toContainText('Default');
  await expect(top.getByRole('button', { name: 'Show more' })).toBeEnabled();
});

test('the schema graph selector keeps the graphs of the dataset shown', async ({ page }) => {
  await selectDataset(page, 'foaf');
  const stats = (graph: string) => (r: import('@playwright/test').Route) =>
    r.fulfill({ json: { graphs: [{ name: graph, count: 1 }] } });
  await page.route(/\/api\/v1\/datasets\/org\/stats(\?|$)/, stats('urn:graph-of-org'));
  await page.route(/\/api\/v1\/datasets\/foaf\/stats(\?|$)/, stats('urn:graph-of-foaf'));
  const late = await hold(page, /\/stats\/foaf(\?|$)/, (r) => r.fallback());
  await page.goto('/ui/explore?ds=foaf&tab=schema');
  await late.asked;
  await follow(page, '/ui/explore?ds=org&tab=schema');
  const select = page.getByRole('combobox', { name: 'Graph', exact: true });
  await expect(select.locator('option', { hasText: 'graph-of-org' })).toHaveCount(1);
  await late.release();
  await expect(select.locator('option', { hasText: 'graph-of-org' })).toHaveCount(1);
  await expect(select.locator('option', { hasText: 'graph-of-foaf' })).toHaveCount(0);
});

test('the schema graph selector drops an answer of an earlier visit to its dataset', async ({
  page,
}) => {
  await selectDataset(page, 'foaf');
  const stats = (graph: string) => (r: import('@playwright/test').Route) =>
    r.fulfill({ json: { graphs: [{ name: graph, count: 1 }] } });
  const options = page.getByRole('combobox', { name: 'Graph', exact: true }).locator('option');
  await page.route(/\/api\/v1\/datasets\/foaf\/stats(\?|$)/, stats('urn:graph-now'));
  const early = await hold(page, /\/stats\/foaf(\?|$)/, stats('urn:graph-before'));
  await page.goto('/ui/explore?ds=foaf&tab=schema');
  await early.asked;
  await page.route(/\/api\/v1\/datasets\/org\/stats(\?|$)/, stats('urn:graph-of-org'));
  await follow(page, '/ui/explore?ds=org&tab=schema');
  await expect(options.filter({ hasText: 'graph-of-org' })).toHaveCount(1);
  // the graphs of the dataset before go at once, not with the next answer
  const next = await hold(page, /\/stats\/foaf(\?|$)/, stats('urn:graph-now'));
  await follow(page, '/ui/explore?ds=foaf&tab=schema');
  await next.asked;
  await expect(options.filter({ hasText: 'graph-of-org' })).toHaveCount(0);
  await next.release();
  await expect(options.filter({ hasText: 'graph-now' })).toHaveCount(1);
  await early.release();
  await expect(options.filter({ hasText: 'graph-now' })).toHaveCount(1);
  await expect(options.filter({ hasText: 'graph-before' })).toHaveCount(0);
});

test('the watch button does not act on the watches of the entity before', async ({
  page,
  request,
}) => {
  expect((await request.delete('/api/v1/server/watches')).status()).toBe(204);
  const made = await request.post('/api/v1/server/watches', {
    data: { dataset: 'uni', branch: 'main', entity: `${UNI}Professor`, scope: 'entity' },
  });
  expect(made.ok(), await made.text()).toBe(true);
  try {
    await page.goto(ontologyUrl({ ds: 'uni', iri: `${UNI}Professor` }));
    await expect(page.getByRole('button', { name: 'Watching', exact: true })).toBeVisible({
      timeout: 30_000,
    });
    const late = await hold(
      page,
      (u) => u.pathname === '/api/v1/server/watches' && u.search.includes('Student'),
      (r) => r.fallback(),
    );
    await follow(page, ontologyUrl({ ds: 'uni', iri: `${UNI}Student` }));
    await late.asked;
    const button = page.getByRole('button', { name: 'Watch', exact: true });
    await expect(button).not.toHaveAttribute('aria-pressed');
    await button.click();
    const dialog = page.getByRole('dialog', { name: 'Watch this entity' });
    await expect(dialog).toContainText(`${UNI}Student`);
    await expect(dialog.getByRole('button', { name: 'Stop watching' })).toHaveCount(0);
    const watch = dialog.getByRole('button', { name: 'Watch', exact: true });
    await expect(watch).toBeDisabled();
    await late.release();
    await expect(watch).toBeEnabled();
  } finally {
    await request.delete('/api/v1/server/watches');
  }
});

test('a watch from an earlier visit leaves the dialog of the newer one alone', async ({
  page,
  request,
}) => {
  expect((await request.delete('/api/v1/server/watches')).status()).toBe(204);
  const posts = (u: URL) => u.pathname === '/api/v1/server/watches' && !u.search;
  const at = (name: string) => ontologyUrl({ ds: 'uni', iri: UNI + name });
  try {
    await page.goto(at('Professor'));
    const button = page.getByRole('button', { name: 'Watch', exact: true });
    await expect(button).toHaveAttribute('aria-pressed', 'false', { timeout: 30_000 });
    await button.click();
    const dialog = page.getByRole('dialog', { name: 'Watch this entity' });
    const watch = dialog.getByRole('button', { name: 'Watch', exact: true });
    const early = await hold(page, posts, offline);
    await watch.click();
    await early.asked;
    for (const name of ['Student', 'Professor']) {
      await follow(page, at(name));
      await expect(dialog.locator('.iri')).toHaveText(UNI + name);
      await expect(watch).toBeEnabled();
    }
    const newer = await hold(page, posts, (r) => r.fallback());
    await watch.click();
    await newer.asked;
    await early.release();
    await expect(watch).toBeDisabled();
    await expect(dialog.getByRole('alert')).toHaveCount(0);
    await newer.release();
    await expect(dialog).toBeHidden();
    await expect(page.getByRole('button', { name: 'Watching', exact: true })).toBeVisible();
  } finally {
    await request.delete('/api/v1/server/watches');
  }
});

test('a label search does not list its hits under an IRI pasted after it', async ({ page }) => {
  await page.goto(`/ui/explore?ds=foaf`);
  await expect(page.getByPlaceholder('Find a resource in foaf by label or IRI')).toBeEnabled();
  await page.keyboard.press('Shift+P');
  const from = pathsPanel(page).getByRole('combobox', { name: 'From' });
  const late = await hold(
    page,
    (u) => u.pathname.startsWith('/foaf/'),
    (r) => r.fallback(),
  );
  await from.fill('Ada');
  await late.asked;
  await from.fill('http://example.org/pasted');
  await late.release();
  const options = pathsPanel(page).getByRole('listbox').getByRole('option');
  await expect(options).toHaveCount(1);
  await expect(options).toContainText('pasted');
  // the search still works once the text is a label again
  await choosePathEnd(page, 'From', 'Ada', /Ada/);
});

test('the explanation of one query tab’s plan does not show beside another’s', async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem('sparkles.dataset', 'org'));
  await page.goto('/ui/query');
  const results = page.getByRole('region', { name: 'Results' });
  const run = async (query: string) => {
    await page.locator('.cm-content').click();
    await page.keyboard.press('ControlOrMeta+a');
    await page.keyboard.insertText(query);
    await page.getByRole('button', { name: /^Run\b/ }).click();
    await results.getByRole('tab', { name: 'Plan' }).click();
  };
  await run('SELECT ?s WHERE { ?s a <http://example.org/ontology#Team> }');
  await expect(page.getByRole('checkbox', { name: 'Explanation' })).toBeVisible();
  await page.getByRole('button', { name: 'New query tab' }).click();
  await run('SELECT ?s ?o WHERE { ?s <http://example.org/ontology#memberOf> ?o }');
  await expect(page.getByRole('checkbox', { name: 'Explanation' })).toBeVisible();

  const newer = await hold(page, '**/api/v1/datasets/org/ai/query-explanations', (r) =>
    r.fallback(),
  );
  const older = await hold(page, '**/api/v1/datasets/org/ai/query-explanations', offline);
  await page.getByRole('checkbox', { name: 'Explanation' }).check();
  await older.asked;
  await page.locator('.qtabs').getByRole('tab').first().click();
  await expect(page.getByRole('checkbox', { name: 'Explanation' })).toBeChecked();
  await newer.asked;
  await older.release();
  await expect(page.getByText('offline')).toHaveCount(0);
  await newer.release();
  const panel = page.getByRole('complementary', { name: 'Explanation' });
  await expect(panel.getByRole('region', { name: 'What it asks' })).toContainText('Finds');
});

test('a reload and Load older of the history do not leave each other busy', async ({ page }) => {
  const commit = (seq: number) => ({
    seq,
    id: `c${seq}`,
    parent: null,
    kind: 'update',
    time: '2026-01-01T00:00:00Z',
    message: `commit number ${seq}`,
    inserted: 1,
    deleted: 0,
    quads: seq,
  });
  await page.route('**/api/v1/datasets/foaf/commits?*', (route) => {
    const before = new URL(route.request().url()).searchParams.get('before');
    return route.fulfill({
      json: {
        dataset: 'foaf',
        datasetId: 'x',
        head: 9,
        firstRetained: 1,
        complete: true,
        commits: before ? [commit(7)] : [commit(9), commit(8)],
        next: '/api/v1/datasets/foaf/commits?before=7&limit=20',
      },
    });
  });
  await page.goto('/ui/datasets/foaf');
  const older = page.getByRole('button', { name: 'Load older' });
  const reload = page.getByRole('button', { name: 'Reload history' });
  await expect(older).toBeEnabled();

  // a reload supersedes the page of older commits, and clears its spinner
  const page1 = await hold(page, /commits\/foaf\?.*before=/, (r) => r.fallback());
  await older.click();
  await page1.asked;
  await reload.click();
  await expect(older).toBeEnabled();
  await page1.release();
  await expect(older).toBeEnabled();

  // and Load older waits for a reload that would replace its list
  const reloading = await hold(page, /commits\/foaf\?limit/, (r) => r.fallback());
  await reload.click();
  await reloading.asked;
  await expect(older).toBeDisabled();
  await reloading.release();
  await expect(older).toBeEnabled();
  await expect(reload).toBeEnabled();
});
