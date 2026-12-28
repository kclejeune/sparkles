// Reads that fail. Each view says so and reads again on request, instead of showing an empty
// list, an endless "Loading…" or the look of a server without the feature.

import { expect, test, type Page } from '@playwright/test';
import { pathsPanel } from '../helpers/explore';
import { hold, offline } from '../helpers/held';
import { classesTree, ontologyUrl, openEntityHistory } from '../helpers/workbench';

test.describe.configure({ timeout: 90_000 });

const UNI = 'http://example.org/uni#';
const term = (name: string) => `/ui/browse?ds=uni&iri=${encodeURIComponent(UNI + name)}`;

/** Fail the requests that match `url` until the returned switch is turned off. */
async function failing(page: Page, url: string | RegExp | ((url: URL) => boolean)) {
  const state = { on: true, asked: 0 };
  await page.route(url, (route) => {
    if (!state.on) return route.fallback();
    state.asked++;
    return offline(route);
  });
  return state;
}

/** Set the order of the label languages, which reads the entity's names again. */
async function languages(page: Page, order: string) {
  await page.getByRole('button', { name: 'Display', exact: true }).click();
  await page.getByRole('menuitem', { name: /Languages & rendering/ }).click();
  const dialog = page.getByRole('dialog', { name: 'Rendering preferences' });
  await dialog.getByRole('textbox', { name: 'Language order' }).fill(order);
  await dialog.getByRole('button', { name: 'Apply', exact: true }).click();
}

test('the Hierarchy card says that its read failed and reads again', async ({ page }) => {
  const read = await failing(page, '**/api/v1/datasets/uni/ontology/hierarchy?*');
  await page.goto(term('Professor'));
  const card = page.getByRole('complementary', { name: 'Hierarchy', exact: true });
  await expect(card.getByRole('alert')).toContainText('offline', { timeout: 30_000 });
  await expect(card).not.toContainText('Loading…');
  read.on = false;
  await card.getByRole('button', { name: 'Retry' }).click();
  await expect(card.getByRole('list', { name: 'Lineage' })).toBeVisible();
  await expect(card.getByRole('alert')).toHaveCount(0);
});

test('Show more of the incoming links says why it failed', async ({ page }) => {
  const type = 'http://www.w3.org/1999/02/22-rdf-syntax-ns#type';
  await page.route(/\/api\/v1\/datasets\/uni\/ontology\/term\?/, async (route) => {
    const res = await route.fetch();
    const t = await res.json();
    t.incoming = [{ property: type, count: 3, more: true, subjects: [`${UNI}x0`] }];
    await route.fulfill({ response: res, json: t });
  });
  let down = true;
  await page.route(/\/uni\/sparql/, async (route) => {
    const q = route.request().postData() ?? '';
    if (!q.includes(`?s <${type}> <${UNI}Professor>`)) return route.fallback();
    if (down) return offline(route);
    await route.fulfill({ json: { vars: ['s'], rows: [[{ type: 'uri', value: `${UNI}x1` }]] } });
  });
  await page.goto(term('Professor'));
  const grp = page.locator('.grp', { has: page.getByRole('heading', { name: /Instances/ }) });
  await grp.getByRole('button', { name: /Show more/ }).click();
  await expect(grp.getByRole('alert')).toContainText('offline');
  down = false;
  await grp.getByRole('button', { name: /Show more/ }).click();
  await expect(grp.getByRole('link')).toHaveCount(2);
  await expect(grp.getByRole('alert')).toHaveCount(0);
});

test('the watch button does not claim that an unread entity is not watched', async ({ page }) => {
  const read = await failing(page, '**/api/v1/server/watches?*');
  await page.goto(ontologyUrl({ ds: 'uni', iri: `${UNI}Professor` }));
  const button = page.getByRole('button', { name: 'Watches not read' });
  await expect(button).toBeVisible({ timeout: 30_000 });
  await expect(button).not.toHaveAttribute('aria-pressed');
  await button.click();
  const dialog = page.getByRole('dialog', { name: 'Watch this entity' });
  await expect(dialog.getByRole('alert')).toContainText('offline');
  read.on = false;
  await dialog.getByRole('button', { name: 'Retry' }).click();
  await expect(dialog.getByRole('alert')).toHaveCount(0);
  await dialog.getByRole('button', { name: 'Done' }).click();
  await expect(page.getByRole('button', { name: 'Watch', exact: true })).toHaveAttribute(
    'aria-pressed',
    'false',
  );
});

for (const editor of ['ontology?ds=uni', 'thesaurus?ds=thes']) {
  test(`${editor} says that branch protection is unknown`, async ({ page }) => {
    const read = await failing(page, /\/api\/v1\/datasets\/[^/]+\/branches/);
    await page.goto(`/ui/workbench/${editor}`);
    const alert = page.getByRole('alert').filter({ hasText: 'Could not read the branches' });
    await expect(alert).toContainText('cannot tell whether main is protected', { timeout: 30_000 });
    read.on = false;
    await alert.getByRole('button', { name: 'Retry' }).click();
    await expect(alert).toHaveCount(0);
    await expect(page.getByRole('combobox', { name: 'Branch', exact: true })).toBeVisible();
  });
}

test('the class tree shows a failed level and a failed next page on its rows', async ({ page }) => {
  let down = true;
  await page.route('**/api/v1/datasets/deep/ontology/hierarchy?*', (route) => {
    const q = new URL(route.request().url()).searchParams;
    return down && q.has('iri') ? offline(route) : route.fallback();
  });
  await page.goto('/ui/workbench/ontology?ds=deep');
  const tree = classesTree(page);
  await tree.getByRole('button', { name: 'Expand wide parent' }).click({ timeout: 30_000 });
  const row = tree.locator('.more-row');
  await expect(row).toContainText('Could not read the children. offline');
  down = false;
  await row.getByRole('button', { name: 'Retry' }).click();
  await expect(tree.getByRole('treeitem', { name: 'wide child 0000' })).toBeVisible();
  await expect(row).toHaveCount(0);

  down = true;
  await tree.focus();
  await page.keyboard.press('End');
  await row.getByRole('button', { name: 'Show more' }).click();
  await expect(row).toContainText('Could not read more. offline');
  down = false;
  await row.getByRole('button', { name: 'Retry' }).click();
  await expect(row).toHaveCount(0);
});

test('a commit whose changes failed to read reads them again when it reopens', async ({
  page,
  request,
}) => {
  const branch = 'failed-reads';
  const made = await request.post('/api/v1/datasets/uni/branches', { data: { name: branch } });
  expect(made.status()).toBe(201);
  try {
    const written = await request.post(`/uni@${branch}/update`, {
      headers: { 'Content-Type': 'application/sparql-update', 'Sparkles-Commit-Message': 'Note' },
      data: `INSERT DATA { <${UNI}Professor> <http://www.w3.org/2000/01/rdf-schema#comment> "Teaches"@en }`,
    });
    expect(written.ok()).toBe(true);
    const read = await failing(page, /\/diff\?/);
    const reopen = async () => {
      const commit = page.getByRole('button', { name: /^Note/ }).first();
      await commit.click();
      await expect(page.locator('.error-box').filter({ hasText: 'offline' })).toBeVisible();
      read.on = false;
      await commit.click();
      await commit.click();
      await expect(page.locator('.error-box')).toHaveCount(0);
      await expect(page.getByText('Teaches').first()).toBeVisible();
      read.on = true;
    };
    await openEntityHistory(page, { ds: 'uni', branch, iri: `${UNI}Professor` });
    await reopen();
    await page.goto(ontologyUrl({ ds: 'uni', branch, tab: 'history' }));
    await reopen();
  } finally {
    await request.delete(`/api/v1/datasets/uni/branches/${branch}?force=true`);
  }
});

test('Similar says that the entity’s vectors were not read, and searches after a retry', async ({
  page,
}) => {
  let down = true;
  let searches = 0;
  await page.route('**/foaf/sparql', (route) => {
    const q = route.request().postData() ?? '';
    if (q.includes('vectorSearch')) searches++;
    return down && q.includes('SELECT ?v WHERE') ? offline(route) : route.fallback();
  });
  await page.goto(
    `/ui/similar?ds=foaf&index=embedding&iri=${encodeURIComponent('http://example.org/resource/Ada_Lovelace')}`,
  );
  const form = page.getByRole('region', { name: 'Query' });
  await expect(form.getByRole('alert')).toContainText('offline');
  expect(searches).toBe(0);
  down = false;
  await form.getByRole('button', { name: 'Retry' }).click();
  await expect(
    page.getByRole('region', { name: 'Similar results' }).locator('tbody tr'),
  ).not.toHaveCount(0);
  await expect(form.getByRole('alert')).toHaveCount(0);
});

test('the memory settings report a failed maintenance read and hide a missing one', async ({
  page,
}) => {
  let status = 500;
  // the mock has no memory settings kind
  await page.route('**/api/v1/datasets/org/settings/memory', (route) =>
    route.fulfill({
      json: {
        dataset: 'org',
        kind: 'memory',
        effective: {},
        declared: {},
        runtime: {},
        sources: {},
        locked: [],
        overridden: [],
        status: { valid: true },
        etag: '"m1"',
      },
    }),
  );
  await page.route('**/api/v1/datasets/org/memory/maintenance', (route) =>
    route.fulfill({ status, json: { error: 'maintenance offline' } }),
  );
  await page.goto('/ui/datasets/org?tab=settings');
  const alert = page.getByRole('alert').filter({ hasText: 'maintenance offline' });
  await expect(alert).toContainText('Could not read the state of memory maintenance.');
  // an older server has no such route
  status = 404;
  await alert.getByRole('button', { name: 'Retry' }).click();
  await expect(alert).toHaveCount(0);
});

/** A planned automatic run: the panel polls a status like this one while it is on screen. */
const planned = {
  profile: 'rdfs',
  stale: true,
  commitsSince: 1,
  commit: 1,
  head: 2,
  staleReason: null,
  warnings: [],
  auto: {
    enabled: true,
    source: 'dataset',
    debounceSeconds: 5,
    scheduledAt: new Date(Date.now() + 600_000).toISOString(),
  },
};

/** Open the Reasoning panel of `org` with a planned run, polled until `state.down`. */
async function reasoningPanel(page: Page) {
  const state = { down: false };
  await page.route('**/api/v1/datasets/org/reasoning', (route) =>
    route.request().method() !== 'GET'
      ? route.fallback()
      : state.down
        ? offline(route)
        : route.fulfill({ json: planned }),
  );
  // the panel follows a status only once inferences were materialized
  await page.route('**/api/v1/datasets', async (route) => {
    const res = await route.fetch();
    const body = await res.json();
    const org = body.datasets.find((d: { name: string }) => d.name === 'org');
    if (org)
      org.reasoning = { profile: 'rdfs', inferred: 3, commit: 1, at: '2026-01-01T00:00:00Z' };
    await route.fulfill({ response: res, json: body });
  });
  await page.goto('/ui/datasets/org');
  const panel = page.locator('section').filter({
    has: page.getByRole('heading', { name: 'Reasoning', exact: true }),
  });
  await expect(panel).toContainText('next run in', { timeout: 30_000 });
  // the panel is polled only while it is on screen; the page may still be rendering it anew
  await expect(async () => {
    await panel.scrollIntoViewIfNeeded({ timeout: 1000 });
    await expect(panel).toBeInViewport({ timeout: 1000 });
  }).toPass();
  return { panel, state };
}

test('a failed reasoning status keeps the last one and is read again', async ({ page }) => {
  const { panel, state } = await reasoningPanel(page);
  state.down = true;
  await expect(panel.getByRole('alert')).toContainText('offline', { timeout: 15_000 });
  await expect(panel).toContainText('next run in');
  // the poller goes on by itself
  state.down = false;
  await expect(panel.getByRole('alert')).toHaveCount(0, { timeout: 20_000 });
});

test('a late poll does not replace the reasoning status of a retry', async ({ page }) => {
  const { panel, state } = await reasoningPanel(page);
  state.down = true;
  const retry = panel.getByRole('button', { name: 'Retry' });
  await expect(retry).toBeVisible({ timeout: 15_000 });
  const late = await hold(page, '**/api/v1/datasets/org/reasoning', (r) =>
    r.fulfill({
      json: { ...planned, auto: { ...planned.auto, enabled: false, scheduledAt: null } },
    }),
  );
  await late.asked;
  state.down = false;
  await retry.click();
  await expect(panel.getByRole('alert')).toHaveCount(0);
  await late.release();
  await expect(panel).toContainText('next run in');
});

test('a late save of the automatic re-runs does not replace a newer status', async ({ page }) => {
  const { panel } = await reasoningPanel(page);
  const late = await hold(page, '**/api/v1/datasets/org/settings/reason-auto', (r) =>
    r.fulfill({
      json: { ...planned, auto: { ...planned.auto, enabled: false, scheduledAt: null } },
    }),
  );
  await panel.getByRole('button', { name: 'Turn auto re-run off' }).click();
  await late.asked;
  // the poll reads the status that another writer set meanwhile
  await page.waitForResponse('**/api/v1/datasets/org/reasoning');
  await late.release();
  await expect(panel.getByRole('button', { name: 'Turn auto re-run off' })).toBeEnabled();
  await expect(panel).toContainText('next run in');
});

test('a failed refresh of the names leaves the Hierarchy card as it was', async ({ page }) => {
  await page.goto(term('Professor'));
  const card = page.getByRole('complementary', { name: 'Hierarchy', exact: true });
  await expect(card.getByRole('list', { name: 'Lineage' })).toBeVisible({ timeout: 30_000 });
  await failing(page, /\/api\/v1\/datasets\/uni\/ontology\/term\?/);
  await languages(page, 'fr, en');
  await expect(
    page.locator('.toast').filter({ hasText: 'Could not refresh the entity names' }),
  ).toBeVisible();
  await expect(card.getByRole('list', { name: 'Lineage' })).toBeVisible();
  await expect(card).not.toContainText('Loading…');
});

test('a failed refresh of the names reads the hierarchy it interrupted', async ({ page }) => {
  const late = await hold(page, '**/api/v1/datasets/uni/ontology/hierarchy?*', (r) => r.fallback());
  await page.goto(term('Professor'));
  await late.asked;
  await failing(page, /\/api\/v1\/datasets\/uni\/ontology\/term\?/);
  await languages(page, 'fr, en');
  const card = page.getByRole('complementary', { name: 'Hierarchy', exact: true });
  await expect(card.getByRole('list', { name: 'Lineage' })).toBeVisible();
  await late.release();
});

test('a retry of the hierarchy does not replace the one read after a commit', async ({
  page,
  request,
}) => {
  const branch = 'retry-hierarchy';
  const made = await request.post('/api/v1/datasets/uni/branches', { data: { name: branch } });
  expect(made.status()).toBe(201);
  try {
    const read = await failing(page, /\/ontology\/uni[^/]*\/hierarchy\?/);
    await page.goto(`${term('Professor')}&branch=${branch}&edit=1`);
    const card = page.getByRole('complementary', { name: 'Hierarchy', exact: true });
    const retry = card.getByRole('button', { name: 'Retry' });
    await expect(retry).toBeVisible({ timeout: 30_000 });
    read.on = false;
    const late = await hold(page, /\/ontology\/uni[^/]*\/hierarchy\?/, async (route) => {
      const res = await route.fetch();
      const h = await res.json();
      h.children = [{ ...h.node, iri: `${UNI}BeforeCommit` }];
      h.total = 1;
      await route.fulfill({ response: res, json: h });
    });
    await retry.click();
    await late.asked;
    const written = await request.post(`/uni@${branch}/update`, {
      headers: { 'Content-Type': 'application/sparql-update' },
      data: `INSERT DATA { <${UNI}Emeritus> a <http://www.w3.org/2002/07/owl#Class> ; <http://www.w3.org/2000/01/rdf-schema#subClassOf> <${UNI}Professor> }`,
    });
    expect(written.ok()).toBe(true);
    await expect(card.locator('a[href*="Emeritus"]')).toBeVisible({ timeout: 30_000 });
    await late.release();
    await expect(card.locator('a[href*="Emeritus"]')).toBeVisible();
    await expect(card.locator('a[href*="BeforeCommit"]')).toHaveCount(0);
  } finally {
    await request.delete(`/api/v1/datasets/uni/branches/${branch}?force=true`);
  }
});

for (const what of ['term', 'hierarchy']) {
  test(`a failed refresh of the names reads the ${what} after a commit that it interrupted`, async ({
    page,
    request,
  }) => {
    const branch = `interrupted-${what}`;
    const made = await request.post('/api/v1/datasets/uni/branches', { data: { name: branch } });
    expect(made.status()).toBe(201);
    try {
      await page.goto(`${term('Professor')}&branch=${branch}&edit=1`);
      const card = page.getByRole('complementary', { name: 'Hierarchy', exact: true });
      await expect(card.getByRole('list', { name: 'Lineage' })).toBeVisible({ timeout: 30_000 });
      await expect(page.getByRole('button', { name: 'Preview' }).first()).toBeVisible();
      const late = await hold(page, new RegExp(`/ontology/uni[^/]*/${what}\\?`), (r) =>
        r.fallback(),
      );
      const written = await request.post(`/uni@${branch}/update`, {
        headers: { 'Content-Type': 'application/sparql-update' },
        data: `INSERT DATA { <${UNI}Emeritus> a <http://www.w3.org/2002/07/owl#Class> ; <http://www.w3.org/2000/01/rdf-schema#subClassOf> <${UNI}Professor> }`,
      });
      expect(written.ok()).toBe(true);
      await late.asked;
      // only the refresh of the names fails
      let failed = false;
      await page.route(/\/api\/v1\/datasets\/uni\/ontology\/term\?/, (route) => {
        if (failed) return route.fallback();
        failed = true;
        return offline(route);
      });
      await languages(page, 'fr, en');
      await expect(
        page.locator('.toast').filter({ hasText: 'Could not refresh the entity names' }),
      ).toBeVisible();
      await expect(card.locator('a[href*="Emeritus"]')).toBeVisible();
      await late.release();
    } finally {
      await request.delete(`/api/v1/datasets/uni/branches/${branch}?force=true`);
    }
  });
}

test('the hierarchy is read again when the entity’s read after a commit fails too', async ({
  page,
  request,
}) => {
  const branch = 'interrupted-both';
  const made = await request.post('/api/v1/datasets/uni/branches', { data: { name: branch } });
  expect(made.status()).toBe(201);
  try {
    const tree = await hold(page, /\/ontology\/uni[^/]*\/hierarchy\?/, (r) => r.fallback());
    await page.goto(`${term('Professor')}&branch=${branch}&edit=1`);
    await expect(page.getByRole('button', { name: 'Preview' }).first()).toBeVisible({
      timeout: 30_000,
    });
    await tree.asked;
    const entity = await hold(page, /\/ontology\/uni[^/]*\/term\?/, (r) => r.fallback());
    const written = await request.post(`/uni@${branch}/update`, {
      headers: { 'Content-Type': 'application/sparql-update' },
      data: `INSERT DATA { <${UNI}Emeritus> a <http://www.w3.org/2002/07/owl#Class> ; <http://www.w3.org/2000/01/rdf-schema#subClassOf> <${UNI}Professor> }`,
    });
    expect(written.ok()).toBe(true);
    await entity.asked;
    // the refresh of the names interrupts both reads, and every read of the entity fails
    await failing(page, /\/ontology\/uni[^/]*\/term\?/);
    await languages(page, 'fr, en');
    await expect(
      page.locator('.toast').filter({ hasText: 'Could not read the entity again' }),
    ).toBeVisible();
    const card = page.getByRole('complementary', { name: 'Hierarchy', exact: true });
    await expect(card.locator('a[href*="Emeritus"]')).toBeVisible();
    await expect(card).not.toContainText('Loading…');
    await entity.release();
    await tree.release();
  } finally {
    await request.delete(`/api/v1/datasets/uni/branches/${branch}?force=true`);
  }
});

test('a label search that fails does not offer the hits of the one before', async ({ page }) => {
  await page.goto('/ui/explore?ds=foaf');
  await expect(page.getByPlaceholder('Find a resource in foaf by label or IRI')).toBeEnabled();
  await page.keyboard.press('Shift+P');
  const from = pathsPanel(page).getByRole('combobox', { name: 'From' });
  await from.fill('Ada');
  const options = pathsPanel(page).getByRole('listbox').getByRole('option');
  await expect(options.first()).toContainText('Ada');
  await failing(page, (u) => u.pathname.startsWith('/foaf/'));
  await from.fill('Adam');
  await expect(pathsPanel(page).getByRole('listbox')).toContainText('offline');
  await expect(options).toHaveCount(0);
});
