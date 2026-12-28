import { expect, test, type Page, type APIRequestContext } from '@playwright/test';
const iri = 'http://example.org/uni#Teacher';

async function openRepair(page: Page, request: APIRequestContext) {
  const branches = async () =>
    (await (await request.get('/api/v1/datasets/uni/branches')).json()).branches;
  const before = await branches();
  const main = before.find((b: { name: string }) => b.name === 'main');
  await page.route('**/ontology/uni/dl-query', async (route) => {
    const text = route.request().postDataJSON().expression;
    if (text === 'Teacher')
      return route.fulfill({
        status: 400,
        json: {
          code: 'invalid-manchester',
          error: 'Ambiguous name',
          reason: 'ambiguous',
          start: 0,
          end: 7,
          candidates: [iri, 'urn:other'].map((iri) => ({ iri, kind: 'Class', label: 'Teacher' })),
        },
      });
    expect(text).toBe('<' + iri + '>');
    const response = await route.fetch();
    await route.fulfill({
      json: {
        ...(await response.json()),
        satisfiable: false,
        expression: { json: iri, manchester: 'Teacher', ofn: text },
      },
    });
  });
  await page.route('**/reason/uni/justify', (route) => {
    const body = route.request().postDataJSON();
    expect(body.at).toBe(String(main.head));
    expect(body.class).toBe(iri);
    return route.fulfill({
      json: {
        commit: main.head,
        complete: true,
        results: [
          {
            class: iri,
            holds: true,
            complete: true,
            justifications: ['urn:first', 'urn:second'].map((o) => ({
              facts: [
                {
                  role: 'schema',
                  graph: 'default',
                  triple: [iri, 'urn:p', o].map((value) => ({ type: 'uri', value })),
                },
              ],
            })),
          },
        ],
      },
    });
  });
  const writes: string[] = [];
  await page.route('**/patch?*', (route) => {
    writes.push(decodeURIComponent(route.request().url()));
    expect(route.request().postData()).toContain('<urn:second>');
    return route.fulfill({
      json: { dryRun: true, outcome: 'commit', wouldCommit: true, changes: { total: 1 } },
    });
  });
  await page.goto('/ui/workbench/ontology?ds=uni&tab=dlquery&dl=Teacher');
  await page.getByRole('button', { name: 'Teacher · ' + iri }).click();
  await page.getByRole('button', { name: 'Why?', exact: true }).click();
  await page
    .getByRole('region', { name: 'Justification 2' })
    .getByText('Remove on a branch')
    .click();
  return { branches, before, writes };
}

test('review an alternative support for an ambiguous class and close without deleting any branch', async ({
  page,
  request,
}) => {
  const { branches, before, writes } = await openRepair(page, request);
  const deletes: string[] = [];
  page.on('request', (r) => {
    if (r.method() === 'DELETE') deletes.push(r.url());
  });
  await page.getByText('Create branch and preview').click();
  await expect(page.getByText('Apply removal on branch')).toBeEnabled();
  expect(writes).toHaveLength(1);
  expect(writes[0]).toMatch(/uni@support-.*\/patch\?dryRun=true/);
  const modal = page.getByRole('dialog', { name: 'Remove a support fact on a branch' });
  await expect(modal).toContainText('cannot delete the branch');
  await expect(modal.getByRole('button', { name: /discard|delete/i })).toHaveCount(0);
  const draft = await modal.getByRole('link', { name: /^support-/ }).innerText();
  await modal.getByText('Close', { exact: true }).click();
  await expect(modal).toHaveCount(0);
  const after = await branches();
  expect(after).toHaveLength(before.length + 1);
  expect(after.filter((b: { name: string }) => b.name !== draft)).toEqual(before);
  expect(deletes).toEqual([]);
});

test('an unexpected draft origin stays visible without allowing a patch', async ({
  page,
  request,
}) => {
  const { writes } = await openRepair(page, request);
  await page.route('**/api/v1/datasets/uni/branches', (route) => {
    if (route.request().method() !== 'POST') return route.continue();
    return route.fulfill({
      json: {
        name: route.request().postDataJSON().name,
        head: 19,
        from: { branch: 'other', seq: 12 },
      },
    });
  });
  await page.getByText('Create branch and preview').click();
  const modal = page.getByRole('dialog', { name: 'Remove a support fact on a branch' });
  await expect(modal).toContainText(
    /unexpected branch support-\S+ at head 19\s+from other at commit 12/,
  );
  await modal.getByRole('combobox').selectOption('rdfs');
  await expect(modal).toContainText('No removal was attempted');
  await expect(modal.getByRole('button', { name: /apply|preview|create/i })).toHaveCount(0);
  expect(writes).toEqual([]);
});

test('unsatisfiable classes past the first hundred stay reachable without claiming a cause', async ({
  page,
}) => {
  await page.route('**/api/v1/auth/me', (route) =>
    route.fulfill({
      json: {
        authEnabled: true,
        principal: { kind: 'token', name: 'reader' },
        method: 'bearer',
        server: [],
        datasets: { uni: 'read' },
        canMintTokens: false,
        logout: false,
      },
    }),
  );
  await page.route('**/reason/uni/justify', (route) => {
    const query = route.request().postDataJSON();
    return route.fulfill({
      json: {
        commit: Number(query.at),
        complete: true,
        results: [
          {
            class: query.class,
            holds: true,
            complete: true,
            justifications: [
              {
                facts: [
                  {
                    role: 'schema',
                    graph: 'default',
                    triple: [query.class, 'urn:p', 'urn:object'].map((value) => ({
                      type: 'uri',
                      value,
                    })),
                  },
                ],
              },
            ],
          },
        ],
      },
    });
  });
  await page.route('**/ontology/uni/classify*', async (route) => {
    const r = await route.fetch();
    await route.fulfill({
      json: {
        ...(await r.json()),
        unsatisfiableCount: 101,
        unsatisfiable: Array.from(
          { length: 101 },
          (_, i) => 'urn:bad' + String(i).padStart(3, '0'),
        ),
      },
    });
  });
  await page.goto('/ui/workbench/ontology?ds=uni&inferred=1');
  await page.getByText('Classify tree', { exact: true }).click();
  const box = page.getByTestId('unsat-debugger');
  await expect(box).not.toContainText('root cause');
  await box.getByText('Next').click();
  await box.getByText('Next').click();
  await expect(box).toContainText('urn:bad100');
  await box.getByText('Why?').click();
  const drawer = page.getByTestId('why-drawer');
  await expect(drawer.getByText('Justification 1', { exact: true })).toBeVisible();
  await expect(drawer.getByText('Remove on a branch')).toHaveCount(0);
  await page.keyboard.press('Escape');
  await box.getByText('Previous').click();
  await expect(box).toContainText('51–100');
});
