import { expect, test } from '@playwright/test';
const iri = 'http://example.org/uni#Teacher';

test('select an ambiguous DL class, review an alternative support and discard only its untouched branch', async ({
  page,
  request,
}) => {
  const branches = async () => (await (await request.get('/$/branches/uni')).json()).branches;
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
  await page.getByText('Create branch and preview').click();
  await expect(page.getByText('Apply removal on branch')).toBeEnabled();
  expect(writes).toHaveLength(1);
  expect(writes[0]).toMatch(/uni@support-.*\/patch\?dryRun=true/);
  await page.route(
    '**/$/branches/uni',
    async (route) => {
      const response = await route.fetch();
      const list = await response.json();
      for (const b of list.branches) if (b.name.startsWith('support-')) b.head++;
      await route.fulfill({ json: list });
    },
    { times: 1 },
  );
  await page.getByText('Discard unchanged draft').click();
  await expect(page.getByText(/draft changed or was replaced/)).toBeVisible();
  expect((await branches()).length).toBe(before.length + 1);
  await page.getByText('Discard unchanged draft').click();
  await expect(page.getByText('Discard unchanged draft')).toHaveCount(0);
  expect(await branches()).toEqual(before);
});

test('unsatisfiable classes past the first hundred stay reachable without claiming a cause', async ({
  page,
}) => {
  await page.route('**/$/whoami', (route) =>
    route.fulfill({
      json: {
        authEnabled: true,
        principal: { kind: 'token', name: 'writer' },
        method: 'bearer',
        server: [],
        datasets: { uni: 'write' },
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
