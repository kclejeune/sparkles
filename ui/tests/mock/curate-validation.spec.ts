import { test, expect } from '@playwright/test';
import { readFile } from 'node:fs/promises';
const uri = (value: string) => ({ type: 'uri', value });
const finding = (n: number, severity = 'Violation') => ({
  focusNode: uri('urn:person' + n),
  resultPath: null,
  value: null,
  sourceShape: uri('urn:shape'),
  sourceConstraintComponent: uri('urn:constraint'),
  severity: uri('http://www.w3.org/ns/shacl#' + severity),
  messages: ['Issue ' + n],
});

test('late SHACL results keep their scope, page and filter, and saved JSON never reruns validation', async ({
  page,
}) => {
  let release!: () => void;
  const hold = new Promise<void>((resolve) => (release = resolve));
  const graphs: string[] = [];
  await page.route('**/foaf/shacl*', async (route) => {
    const graph = new URL(route.request().url()).searchParams.get('graph')!;
    graphs.push(graph);
    if (graphs.length === 1) await hold;
    if (route.request().headers().accept === 'text/turtle')
      return route.fulfill({ body: '# fresh', contentType: 'text/turtle' });
    await route.fulfill({
      json: { conforms: false, results: Array.from({ length: 52 }, (_, i) => finding(i)) },
    });
  });
  await page.goto('/ui/datasets/foaf#validate');
  const validate = page.getByRole('button', { name: 'Validate', exact: true });
  await validate.click();
  await expect.poll(() => graphs.length).toBe(1);
  await page.getByLabel('Data graph', { exact: true }).selectOption('union');
  release();
  await expect(page.getByText(/report used different inputs/)).toBeVisible();
  const nav = page.getByRole('navigation', { name: 'SHACL findings' });
  await nav.getByText('Next').click();
  await expect(page.getByText('Issue 51', { exact: true })).toBeVisible();
  await page.getByLabel('Filter SHACL findings').fill('person43');
  await expect(page.getByText('Issue 43', { exact: true })).toBeVisible();
  const saved = page.waitForEvent('download');
  await page.getByText('Download saved report (.json)').click();
  const json = JSON.parse(await readFile(await (await saved).path(), 'utf8'));
  expect(json.options.graph).toBe('default');
  expect(json.report.results).toHaveLength(52);
  expect(graphs).toEqual(['default']);
  const fresh = page.waitForEvent('download');
  await page.getByText('Revalidate and download (.ttl)').click();
  expect(await readFile(await (await fresh).path(), 'utf8')).toBe('# fresh');
  expect(graphs).toEqual(['default', 'union']);
  await validate.click();
  await expect(page.getByText(/report used different inputs/)).toHaveCount(0);
  await page.getByLabel('Report history').selectOption({ index: 1 });
  await expect(page.getByText(/report used different inputs/)).toBeVisible();
});

test('SKOS counts hidden information without declaring a filtered queue conformant', async ({
  page,
}) => {
  await page.route('**/thes/shacl*', (route) =>
    route.fulfill({ json: { conforms: false, results: [finding(1, 'Info')] } }),
  );
  await page.goto('/ui/workbench/thesaurus?ds=thes&tab=validation');
  await expect(page.getByText(/0 visible of 1 SKOS/)).toContainText('does not conform');
  await page.getByLabel('Information too').check();
  await expect(page.getByText(/1 visible of 1 SKOS/)).toBeVisible();
  await expect(page.getByRole('list', { name: 'Check results' })).toContainText('Issue 1');
  await page.getByLabel('Filter SKOS findings').fill('absent');
  await expect(page.getByText(/0 visible of 1 SKOS/)).toContainText('does not conform');
});

test('failed vocabulary discovery can retry to a genuinely empty list', async ({ page }) => {
  let fail = true;
  await page.route('**/api/v1/datasets/org/vocabularies', (route) =>
    fail
      ? route.fulfill({ status: 503, json: { error: 'offline' } })
      : route.fulfill({ json: { vocabularies: [] } }),
  );
  await page.route('**/api/v1/datasets/org/change-requests*', (route) =>
    route.fulfill({ json: { changeRequests: [], next: null } }),
  );
  await page.goto('/ui/workbench/change-requests?ds=org');
  await expect(page.getByText(/Vocabulary discovery failed/)).toBeVisible();
  await expect(page.getByText(/No vocabulary of/)).toHaveCount(0);
  fail = false;
  await page.getByRole('button', { name: 'Retry', exact: true }).click();
  await expect(page.getByText(/No vocabulary of/)).toBeVisible();
});

test('ShEx distinguishes failed discovery and keeps a late shape map tied to submitted inputs', async ({
  page,
}) => {
  await page.route('**/api/v1/datasets', async (route) => {
    const r = await route.fetch();
    const json = await r.json();
    for (const d of json.datasets) d.endpoints.shex = '/' + d.name + '/shex';
    await route.fulfill({ json });
  });
  await page.route('**/api/v1/datasets/foaf/schema*', (route) =>
    route.fulfill({ status: 503, json: { error: 'schema unavailable' } }),
  );
  let release!: () => void;
  const wait = new Promise<void>((resolve) => (release = resolve));
  await page.route('**/api/v1/datasets/foaf/validation/shex*', async (route) => {
    await wait;
    await route.fulfill({
      json: {
        conforms: true,
        counts: { conformant: 1, nonconformant: 0 },
        warnings: [],
        millis: 1,
        results: [{ node: uri('urn:a'), shape: uri('urn:S'), status: 'conformant' }],
      },
    });
  });
  await page.goto('/ui/datasets/foaf#validate');
  await page.getByRole('button', { name: 'ShEx', exact: true }).click();
  await expect(page.getByText(/Could not discover vocabulary classes/)).toBeVisible();
  await expect(page.getByText(/No vocabulary classes/)).toHaveCount(0);
  const map = page.getByRole('textbox', { name: 'Shape map' });
  await page.getByRole('textbox', { name: 'ShEx schema' }).click();
  await page.keyboard.press('ControlOrMeta+A');
  await page.keyboard.insertText('<urn:S> {}');
  await map.fill('<urn:a>@<urn:S>');
  const sent = page.waitForRequest('**/api/v1/datasets/foaf/validation/shex*');
  await page.getByRole('button', { name: 'Validate', exact: true }).click();
  await sent;
  await map.fill('<urn:b>@<urn:S>');
  release();
  await expect(page.getByText(/report used different inputs/)).toBeVisible();
  await page.getByText('Submitted shapes and shape map').click();
  await expect(page.locator('pre').filter({ hasText: '<urn:a>@<urn:S>' })).toBeVisible();
  await expect(page.locator('.shex-results')).toContainText('urn:a');
});
