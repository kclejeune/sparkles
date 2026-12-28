import { expect, test, type Page } from '@playwright/test';

let datasetId: string;
let branchId: string;
let mainId: string;
const first = '2026-01-01T00:00:00Z';
const second = '2026-02-01T00:00:00Z';

test.beforeAll(async ({ request }) => {
  const create = await request.post('/api/v1/datasets', {
    data: { dbName: 'd', dbType: 'persistent' },
  });
  if (create.status() !== 409) {
    expect(create.ok()).toBe(true);
    const update = await request.post('/d/update', {
      headers: { 'Content-Type': 'application/sparql-update' },
      data: 'INSERT DATA { <urn:c> a <urn:Claim> }',
    });
    expect(update.ok()).toBe(true);
    expect(
      (await request.post('/api/v1/datasets/d/branches', { data: { name: 'work' } })).ok(),
    ).toBe(true);
  }
  const list = await (await request.get('/api/v1/datasets/d/branches')).json();
  datasetId = list.datasetId;
  mainId = list.branches.find((b: { name: string }) => b.name === 'main').id;
  branchId = list.branches.find((b: { name: string }) => b.name === 'work').id;
});

function link(path: 'query' | 'explore', validAt = first) {
  const params = new URLSearchParams({
    ds: 'd',
    branch: 'work',
    datasetId,
    branchId,
    at: 'commit:1',
    profile: '1',
    profileDigest: 'profile',
    candidate: 'claims',
    candidateVersion: '1',
    candidateDigest: 'claims',
    parameters: '{}',
    verdictPolicy: 'all',
    validAt,
  });
  if (path === 'explore') params.set('tab', 'schema');
  return '/ui/' + path + '?' + params;
}

test.beforeEach(async ({ page }) => {
  await page.route('**/api/v1/datasets/d/stored-queries', (route) =>
    route.fulfill({
      json: {
        queries: ['claims', 'other'].map((name) => ({
          name,
          kind: 'SELECT',
          version: { version: 1, digest: name },
        })),
      },
    }),
  );
  await page.route(
    (url) => url.pathname.endsWith('/temporal/select'),
    (route) => {
      const { candidate, datasetId, branchId, validAt } = route.request().postDataJSON();
      const header = {
        datasetId,
        branchId,
        candidate,
        candidateDigest: candidate.digest,
        commit: 1,
        profile: 1,
        profileDigest: 'profile',
      };
      const row = { bindings: { claim: validAt }, temporalVerdict: 'unknown' };
      return route.fulfill({
        contentType: 'application/x-ndjson',
        body: JSON.stringify(header) + '\n' + JSON.stringify(row) + '\n',
      });
    },
  );
});

const table = (page: Page) => page.getByRole('table', { name: 'Claim validity' });

test('Schema history and valid time use the same non-main branch', async ({ page }) => {
  const posted = page.waitForRequest((req) =>
    new URL(req.url()).pathname.endsWith('/temporal/select'),
  );
  await page.goto(link('explore'));
  const postedUrl = new URL((await posted).url());
  expect(postedUrl.pathname).toBe('/api/v1/datasets/d/temporal/select');
  expect(postedUrl.searchParams.get('branch')).toBe('work');
  await expect(page.getByRole('region', { name: 'Schema history time slider' })).toContainText(
    'd@work',
  );
  await expect(table(page)).toContainText(first);
});

test('Query drops the linked projection when the reader switches branches', async ({ page }) => {
  await page.goto(link('query'));
  await expect(table(page)).toContainText(first);
  await page.getByRole('button', { name: /^Options/ }).click();
  await page.getByRole('combobox', { name: 'Branch', exact: true }).selectOption('');
  await expect(page).not.toHaveURL(/branch=work/);
  await expect(page).not.toHaveURL(
    /validAt|candidate|branchId|datasetId|profile|parameters|verdictPolicy/,
  );
  await expect(table(page)).toHaveCount(0);
  await page.getByRole('button', { name: /^Options/ }).click();
  await page
    .locator('summary')
    .filter({ hasText: /^Valid time$/ })
    .click();
  await page.getByLabel('Instant with offset').fill(second);
  const posted = page.waitForRequest(
    (req) => new URL(req.url()).pathname === '/api/v1/datasets/d/temporal/select',
  );
  await page.getByRole('button', { name: 'Check validity' }).click();
  expect((await posted).postDataJSON()).toMatchObject({
    datasetId,
    branchId: mainId,
    validAt: second,
  });
});

test('switching datasets removes the projection and Back restores it', async ({ page }) => {
  await page.goto(link('query'));
  await expect(table(page)).toContainText(first);
  await page.locator('.scope .ds-button').click();
  await page.getByRole('option', { name: /^org\s/ }).click();
  await expect(page).toHaveURL(/query\?ds=org$/);
  await expect(table(page)).toHaveCount(0);
  await page.goBack();
  await expect(table(page)).toContainText(first);
});

test('Query restores valid time on same-scope navigation, Back and Forward', async ({ page }) => {
  await page.goto(link('query'));
  await expect(table(page)).toContainText(first);
  // A normal internal link reuses the SvelteKit page and the same history slider.
  await page.evaluate(
    (href) => {
      const a = document.createElement('a');
      a.href = href;
      document.body.append(a);
      a.click();
    },
    link('query', second),
  );
  await expect(table(page)).toContainText(second);
  await page.goBack();
  await expect(table(page)).toContainText(first);
  await page.goForward();
  await expect(table(page)).toContainText(second);
});

test('reopening Valid time preserves the selected candidate after fetching the catalog', async ({
  page,
}) => {
  await page.goto(link('query'));
  const select = page.getByRole('combobox', { name: 'Candidate SELECT' });
  await select.selectOption({ label: 'other · v1' });
  const toggle = page.locator('summary').filter({ hasText: /^Valid time$/ });
  await toggle.click();
  const refreshed = page.waitForResponse('**/api/v1/datasets/d/stored-queries');
  await toggle.click();
  await (await refreshed).finished();
  await expect(select.locator('option:checked')).toHaveText('other · v1');
  const posted = page.waitForRequest((req) =>
    new URL(req.url()).pathname.endsWith('/temporal/select'),
  );
  await page.getByRole('button', { name: 'Check validity' }).click();
  expect((await posted).postDataJSON().candidate.name).toBe('other');
});
