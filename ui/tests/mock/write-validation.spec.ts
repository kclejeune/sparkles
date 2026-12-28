import { expect, test } from '@playwright/test';
import { validationResultsTable, writeValidationPanel } from '../helpers/datasets';
import { resultsRegion, selectDataset, setEditorText } from '../helpers/query';

const shapes =
  '@prefix sh: <http://www.w3.org/ns/shacl#> . <urn:S> a sh:NodeShape; sh:targetClass <urn:Person>; sh:property [ sh:path <urn:name>; sh:minCount 1 ] .';
test('configure, edit and disable a write guard', async ({ page, request }) => {
  expect(
    (
      await request.post('/api/v1/datasets', { data: { dbName: 'validation-form', dbType: 'mem' } })
    ).ok(),
  ).toBe(true);
  await page.goto('/ui/datasets/validation-form');
  const panel = writeValidationPanel(page);
  await panel.getByRole('button', { name: 'Configure validation', exact: true }).click();
  await panel.getByRole('textbox', { name: 'Shapes', exact: true }).fill(shapes);
  await panel.getByText('Baseline, limits and inferences').click();
  await panel.getByRole('spinbutton', { name: 'Report limit' }).fill('12');
  await panel.getByRole('button', { name: 'Save validation' }).click();
  await expect(panel).toContainText('warn');
  await panel.getByRole('button', { name: 'Configure', exact: true }).click();
  // a guard that changes a default opens the disclosure by itself
  await expect(panel.getByRole('spinbutton', { name: 'Report limit' })).toHaveValue('12');
  await panel.getByRole('combobox', { name: 'Shapes or schema source' }).selectOption('keep');
  await panel.getByRole('combobox', { name: 'Mode', exact: true }).selectOption('reject');
  await panel.getByRole('button', { name: 'Save validation' }).click();
  await expect(panel).toContainText('reject');
  await panel.getByRole('button', { name: 'Disable', exact: true }).click();
  await expect(panel).toContainText('Writes are not validated.');
  const response = await request.get('/api/v1/datasets/validation-form/settings/validation');
  expect((await response.json()).config).toBeNull();
});

for (const language of ['shacl', 'shex'] as const) {
  test(`query updates display structured ${language} rejection results`, async ({ page }) => {
    await selectDataset(page, 'validation-form');
    const results =
      language === 'shacl'
        ? [
            {
              focusNode: { type: 'uri', value: 'urn:focus' },
              sourceShape: { type: 'uri', value: 'urn:Shape' },
              resultPath: { type: 'uri', value: 'urn:name' },
              messages: ['Missing required name'],
            },
          ]
        : [
            {
              node: { type: 'uri', value: 'urn:focus' },
              shape: { type: 'start' },
              reason: 'Missing required name',
            },
          ];
    await page.route('**/validation-form/update**', (route) =>
      route.fulfill({
        status: 422,
        contentType: 'application/json',
        body: JSON.stringify({
          error: 'Validation refused the update',
          validation: { language, blocking: 3, total: 3, truncated: true, results },
        }),
      }),
    );
    await page.goto('/ui/query');
    await setEditorText(page, 'INSERT DATA { <urn:focus> a <urn:Person> }');
    await page.getByRole('button', { name: 'Run update' }).click();
    const table = validationResultsTable(page);
    await expect(table).toContainText('Missing required name');
    await expect(table).toContainText('urn:focus');
    if (language === 'shex') await expect(table).toContainText('START');
    await expect(resultsRegion(page)).toContainText('3 blocking results');
    await expect(resultsRegion(page)).toContainText('first 1 results');
    const search = page.getByLabel('Filter write findings');
    await search.fill('absent');
    await expect(table.locator('tbody tr')).toHaveCount(0);
    await search.fill('required name');
    await expect(table.locator('tbody tr')).toHaveCount(1);
  });
}

test('branch changes hide the prior validation configuration until the selected status loads', async ({
  page,
  request,
}) => {
  const name = 'validation-race';
  expect(
    (await request.post('/api/v1/datasets', { data: { dbName: name, dbType: 'mem' } })).ok(),
  ).toBe(true);
  expect(
    (
      await request.put(`/api/v1/datasets/${name}/settings/validation`, {
        data: { mode: 'warn', shapes: { inline: shapes, syntax: 'text/turtle' } },
      })
    ).ok(),
  ).toBe(true);
  expect(
    (await request.post(`/api/v1/datasets/${name}/branches`, { data: { name: 'other' } })).ok(),
  ).toBe(true);
  expect(
    (await request.delete(`/api/v1/datasets/${name}/settings/validation?branch=other`)).ok(),
  ).toBe(true);
  await page.goto(`/ui/datasets/${name}`);
  const panel = writeValidationPanel(page);
  await panel.getByRole('button', { name: 'Configure', exact: true }).click();
  await expect(panel.getByRole('form', { name: 'Write validation configuration' })).toBeVisible();
  let release!: () => void;
  let requested!: () => void;
  const pending = new Promise<void>((resolve) => {
    release = resolve;
  });
  const started = new Promise<void>((resolve) => {
    requested = resolve;
  });
  await page.route(`**/api/v1/datasets/${name}/settings/validation?branch=other`, async (route) => {
    requested();
    await pending;
    await route.continue();
  });
  try {
    await page.getByRole('combobox', { name: 'Branch', exact: true }).selectOption('other');
    await started;
    await expect(panel).toContainText('Loading…');
    await expect(panel.getByRole('button', { name: /^Configure/ })).toHaveCount(0);
    await expect(panel.getByRole('button', { name: 'Disable', exact: true })).toHaveCount(0);
    await expect(panel.getByRole('form', { name: 'Write validation configuration' })).toHaveCount(
      0,
    );
  } finally {
    release();
  }
  await expect(panel).toContainText('Writes are not validated.');
  await panel.getByRole('button', { name: 'Configure validation', exact: true }).click();
  await expect(panel.getByRole('textbox', { name: 'Shapes', exact: true })).toHaveValue('');
});

test('a combined guard saves both sources in one request', async ({ page, request }) => {
  const dbName = 'validation-both';
  expect((await request.post('/api/v1/datasets', { data: { dbName, dbType: 'mem' } })).ok()).toBe(
    true,
  );
  await page.goto('/ui/datasets/' + dbName);
  const panel = writeValidationPanel(page);
  await panel.getByRole('button', { name: 'Configure validation', exact: true }).click();
  await panel.getByRole('textbox', { name: 'Shapes', exact: true }).fill(shapes);
  await panel.getByRole('button', { name: 'Add ShEx guard' }).click();
  const schema = '<urn:S> { <urn:name> . }';
  await panel.getByRole('textbox', { name: 'Schema', exact: true }).fill(schema);
  await panel.getByRole('textbox', { name: /Shape map/ }).fill('<urn:a>@<urn:S>');
  const put = page.waitForRequest(
    (r) =>
      r.method() === 'PUT' && r.url().endsWith(`/api/v1/datasets/${dbName}/settings/validation`),
  );
  await panel.getByRole('button', { name: 'Save validation' }).click();
  expect((await put).postDataJSON()).toMatchObject({
    format: 4,
    guards: [
      { language: 'shacl', shapes: { inline: shapes } },
      { language: 'shex', schema: { inline: schema } },
    ],
  });
});
