import { expect, test, type Page } from '@playwright/test';
import { editor, setEditorText } from '../helpers/query';

const definition = (name: string) => ({
  name,
  kind: 'SELECT',
  query: `SELECT ?s WHERE { ?s <urn:${name}> ?o }`,
  version: { version: 1, digest: name },
});

async function chooseDataset(page: Page, name: string) {
  await page.locator('.scope .ds-button').click();
  await page.getByRole('option', { name: new RegExp(`^${name}\\s`) }).click();
  await expect(page.locator('.scope .ds-name')).toHaveText(name);
}

test('Back and refresh restore the dataset, branch, revision and draft together', async ({
  page,
}) => {
  // A restore in the shared mock can replace main while dev still belongs to the old dataset.
  // Supply a consistent pair and check that navigation requests the right selectors.
  await page.route(/\/foaf(?:@dev)?\/sparql\?/, (route) => {
    const url = new URL(route.request().url());
    if (!route.request().postData()?.includes('<urn:dev-draft>')) return route.fallback();
    const dev = url.pathname === '/foaf@dev/sparql';
    if (url.searchParams.get('at') !== (dev ? 'commit:60' : null)) return route.fallback();
    return route.fulfill({
      json: {
        queryType: 'SELECT',
        vars: ['s'],
        rows: [[{ type: 'uri', value: dev ? 'urn:dev' : 'urn:main' }]],
        meta: { commit: dev ? 60 : 58, totalRows: 1, sentRows: 1 },
      },
    });
  });
  await page.goto('/ui/query?ds=foaf&branch=dev&at=commit:60&against=main');
  await expect(editor(page)).toBeVisible();
  await expect(page).toHaveTitle(/foaf@dev · commit:60/);
  await setEditorText(page, 'SELECT ?s WHERE { ?s <urn:dev-draft> ?o }');
  await chooseDataset(page, 'org');
  await expect(editor(page)).not.toContainText('dev-draft');
  await expect(page).toHaveTitle(/ · org \|/);
  await expect(page).toHaveURL(/query\?ds=org$/);
  await page.goBack();
  await expect(page).toHaveTitle(/foaf@dev · commit:60/);
  await expect(editor(page)).toContainText('dev-draft');
  await expect(page).toHaveURL(/against=main/);
  await expect(page.getByRole('group', { name: 'Changes between the two commits' })).toContainText(
    /added\s*1\s*removed\s*1/,
  );
  await expect(page.getByRole('grid')).toContainText('urn:dev');
  await expect(page.getByRole('grid')).toContainText('urn:main');
  await page.reload();
  await expect(page).toHaveURL(/against=main/);
  await expect(editor(page)).toContainText('dev-draft');
  await expect(page).toHaveTitle(/foaf@dev · commit:60/);
  await page.getByRole('button', { name: /^Options/ }).click();
  await expect(page.getByRole('combobox', { name: 'Branch', exact: true })).toHaveValue('dev');
  await expect(page.locator('input[list="at-options"]')).toHaveValue('commit:60');
});

for (const change of ['revision', 'newer query']) {
  test(`a delayed saved query cannot replace a ${change} selection`, async ({ page }) => {
    const held = Promise.withResolvers<void>();
    await page.route('**/api/v1/datasets/foaf/stored-queries', (route) =>
      route.fulfill({
        json: { queries: [definition('slower'), definition('newer')] },
      }),
    );
    await page.route('**/api/v1/datasets/foaf/stored-queries/slower', async (route) => {
      await held.promise;
      await route.fulfill({ json: definition('slower') });
    });
    await page.route('**/api/v1/datasets/foaf/stored-queries/newer', (route) =>
      route.fulfill({ json: definition('newer') }),
    );
    const pending = page.waitForRequest('**/api/v1/datasets/foaf/stored-queries/slower');
    await page.goto('/ui/query?ds=foaf&branch=dev&saved=slower');
    await pending;
    const delivered = page.waitForResponse('**/api/v1/datasets/foaf/stored-queries/slower');
    try {
      if (change === 'revision') {
        await page.getByRole('button', { name: /^Options/ }).click();
        await page.locator('input[list="at-options"]').fill('commit:1');
        await expect(page).toHaveTitle(/foaf@dev · commit:1/);
      } else {
        await page.getByRole('button', { name: 'Library', exact: true }).click();
        await page.getByRole('menuitem', { name: /newer/ }).click();
        await expect(editor(page)).toContainText('urn:newer');
      }
    } finally {
      held.resolve();
    }
    await (await delivered).finished();
    await page.evaluate(() => new Promise(requestAnimationFrame));
    await expect(editor(page)).not.toContainText('urn:slower');
    await expect(
      page.getByLabel('Saved query parameters').filter({ hasText: 'slower' }),
    ).toHaveCount(0);
    if (change === 'newer query') await expect(editor(page)).toContainText('urn:newer');
  });
}

async function promoteSuggestion(page: Page, waitForCheck?: Promise<void>) {
  await page.route('**/api/v1/datasets/foaf/query-suggestions', (route) =>
    route.fulfill({
      json: {
        suggestions: [{ id: 'one', by: 'ana', question: 'Who knows whom?', query: 'SELECT * {}' }],
      },
    }),
  );
  await page.route('**/api/v1/datasets/foaf/sparql/check', async (route) => {
    await waitForCheck;
    await route.fulfill({ json: { terms: [] } });
  });
  await page.goto('/ui/query?ds=foaf');
  await page.getByRole('button', { name: 'Library', exact: true }).click();
  const pending = page.waitForRequest('**/api/v1/datasets/foaf/sparql/check');
  await page
    .getByRole('group', { name: 'Suggestions' })
    .getByRole('button', { name: 'Promote' })
    .click();
  await pending;
}

test('a delayed promotion cannot open an example on another dataset', async ({ page }) => {
  const held = Promise.withResolvers<void>();
  await promoteSuggestion(page, held.promise);
  const delivered = page.waitForResponse('**/api/v1/datasets/foaf/sparql/check');
  try {
    await chooseDataset(page, 'org');
  } finally {
    held.resolve();
  }
  await (await delivered).finished();
  await page.evaluate(() => new Promise(requestAnimationFrame));
  await expect(page.getByRole('dialog', { name: 'Save as example' })).toHaveCount(0);
});

test('a promotion saved during navigation removes only the original suggestion', async ({
  page,
}) => {
  const held = Promise.withResolvers<void>();
  const url = '**/api/v1/datasets/foaf/stored-queries/who-knows-whom';
  await page.route(url, async (route) => {
    await held.promise;
    await route.fulfill({ json: { ...definition('who-knows-whom'), changed: true } });
  });
  await page.route('**/api/v1/datasets/*/query-suggestions?id=one', (route) =>
    route.fulfill({ status: 204 }),
  );
  await promoteSuggestion(page);
  const dialog = page.getByRole('dialog', { name: 'Save as example' });
  await expect(dialog).toContainText('/foaf');
  const put = page.waitForRequest(url);
  await dialog.getByRole('button', { name: 'Save' }).click();
  expect((await put).method()).toBe('PUT');
  const removed = page.waitForRequest('**/api/v1/datasets/*/query-suggestions?id=one');
  try {
    await dialog.getByRole('button', { name: 'Cancel' }).click();
    await chooseDataset(page, 'org');
  } finally {
    held.resolve();
  }
  const request = await removed;
  expect(request.method()).toBe('DELETE');
  expect(new URL(request.url()).pathname).toBe('/api/v1/datasets/foaf/query-suggestions');
});

test('a Memory search cannot publish after switching away and back', async ({ page }) => {
  const held = Promise.withResolvers<void>();
  await page.route('**/api/v1/datasets/org/memory/recall', async (route) => {
    await held.promise;
    await route.fulfill({ json: { entities: [] } });
  });
  await page.goto('/ui/memory?ds=org');
  const box = page.getByRole('searchbox', { name: 'Search memory' });
  await box.fill('payments');
  const sent = page.waitForRequest('**/api/v1/datasets/org/memory/recall');
  await box.press('Enter');
  await sent;
  try {
    await chooseDataset(page, 'foaf');
    await expect(box).toHaveValue('');
    await page.goBack();
    await expect(page.locator('.scope .ds-name')).toHaveText('org');
  } finally {
    held.resolve();
  }
  await expect(page.getByRole('region', { name: 'Agents' })).toContainText('agent-7');
  await expect(page.getByRole('search', { name: 'Search memory' }).locator('.spinner')).toHaveCount(
    0,
  );
  await expect(page.getByRole('region', { name: 'Memory search results' })).toHaveCount(0);
});

test('resource memory uses the branch and commit from the Explore link', async ({ page }) => {
  const recall = page.waitForRequest('**/api/v1/datasets/foaf/memory/recall?*branch=dev*');
  await page.goto('/ui/explore?ds=foaf&branch=dev&at=commit:60&iri=urn%3Aperson&view=memory');
  expect((await recall).postDataJSON()).toMatchObject({ at: 'commit:60', seeds: ['urn:person'] });
});

for (const parent of [31, null]) {
  test(`an update receipt on a fork uses the reported predecessor (${parent})`, async ({
    page,
  }) => {
    await page.route('**/foaf@dev/update**', (route) =>
      route.fulfill({
        json: {
          dataset: 'foaf',
          datasetId: 'owner',
          committed: true,
          inserted: 1,
          deleted: 0,
          operations: 1,
          commit: { seq: 103, parent, branch: 'dev', inserted: 1, deleted: 0, quads: 17 },
        },
      }),
    );
    await page.goto('/ui/query?ds=foaf&branch=dev');
    await setEditorText(page, 'INSERT DATA { <urn:s> <urn:p> 1 }');
    await page.getByRole('button', { name: 'Run update' }).click();
    const results = page.getByRole('region', { name: 'Results' });
    await expect(results).toContainText('commit 103');
    const graph = results.getByRole('link', { name: 'Show on graph' });
    if (parent == null) await expect(graph).toHaveCount(0);
    else {
      const params = new URL((await graph.getAttribute('href'))!, page.url()).searchParams;
      expect(params.get('diffFrom')).toBe('commit:31');
      expect(params.get('diffBranch')).toBe('dev');
    }
  });
}
