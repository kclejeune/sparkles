import { expect, test } from '@playwright/test';
import { seedQueryTab, runQuery } from '../helpers/query';

test('Diff is explicit and keeps the filtered hierarchy after a partial or cancelled comparison', async ({
  page,
}) => {
  let calls = 0;
  let release!: () => void;
  const gate = new Promise<void>((resolve) => (release = resolve));
  await page.route('**/ontology/uni/classify*', async (route) => {
    calls++;
    if (calls === 2) {
      const response = await route.fetch();
      const body = await response.json();
      if (body.classificationSource) delete body.classificationSource.inputFingerprint;
      return route.fulfill({ json: body });
    }
    if (calls === 3) await gate;
    await route.continue();
  });
  await page.goto('/ui/workbench/ontology?ds=uni');
  await page.getByRole('button', { name: 'Diff', exact: true }).click();
  const classify = page.getByRole('button', { name: 'Classify tree', exact: true });
  await expect(classify).toBeVisible();
  expect(calls).toBe(0);
  await classify.click();
  const tree = page.getByRole('tree', { name: /asserted vs inferred diff/ });
  await expect(tree).toBeVisible();
  await page.getByLabel('Filter', { exact: true }).fill('Professor');
  await expect(tree).toContainText('Professor');
  await expect(tree).not.toContainText('Course');
  await page.getByLabel('Allow partial').check();
  await page.getByLabel('Classification deadline in seconds').fill('0.1');
  await page.getByText('Re-classify', { exact: true }).click();
  await expect(page.getByText(/Partial run. Showing/)).toBeVisible();
  await expect(tree).toContainText('Professor');
  await page.getByText('Re-classify', { exact: true }).click();
  await page.getByText('Cancel classification', { exact: true }).click();
  release();
  await expect(page.getByText(/Cancelled. Showing/)).toBeVisible();
  await expect(tree).toContainText('Professor');
});

test('a previous query keeps its own rewrite profile after switching branches', async ({
  page,
}) => {
  await seedQueryTab(page, 'org', 'SELECT ?s WHERE { ?s ?p ?o }');
  await page.route('**/api/v1/datasets/*/settings/reason-query*', (route) =>
    route.fulfill({
      json: route.request().url().endsWith('/org/query')
        ? { profile: 'owl-ql', owlQl: { axioms: 12, outsideCount: 3 } }
        : { profile: 'rdfs' },
    }),
  );
  await page.route('**/org/sparql*', (route) =>
    route.fulfill({
      json: {
        queryType: 'SELECT',
        vars: ['s'],
        rows: [],
        meta: {
          sentRows: 0,
          totalRows: 0,
          plan: { operator: 'Reason', children: [], description: 'demand' },
        },
      },
    }),
  );
  const ready = page.waitForResponse('**/api/v1/datasets/org/settings/reason-query');
  await page.goto('/ui/query');
  await ready;
  await runQuery(page);
  const inspector = page.getByTestId('ql-rewrite-inspector');
  await expect(inspector).toContainText('3 outside QL');
  await page.getByRole('button', { name: /^Options/ }).click();
  const changed = page.waitForResponse(/datasets\/org\/settings\/reason-query.*scratch-s2/);
  await page.getByRole('combobox', { name: 'Branch', exact: true }).selectOption('scratch-s2');
  await (await changed).finished();
  await expect(page.getByRole('button', { name: /^Options scratch-s2/ })).toBeVisible();
  await expect(inspector).toContainText('3 outside QL');
});

test('a filtered class keeps distinct edge evidence under both parents', async ({ page }) => {
  await page.goto('/ui/workbench/ontology?ds=uni');
  for (const label of ['Agent', 'Person', 'Employee']) {
    await page
      .getByRole('button', { name: 'Expand ' + label, exact: true })
      .first()
      .click();
  }
  await expect(page.getByRole('button', { name: 'Professor', exact: true })).toBeVisible();
  await page.getByRole('button', { name: 'Diff', exact: true }).click();
  await page.getByRole('button', { name: 'Classify tree', exact: true }).click();
  const tree = page.getByRole('tree', { name: /asserted vs inferred diff/ });
  await page.getByLabel('Filter', { exact: true }).fill('Professor');
  await expect(tree.getByRole('treeitem', { name: /Professor, asserted/ }).first()).toBeVisible();
  await expect(tree.getByRole('treeitem', { name: /Professor, inferred/ }).first()).toBeVisible();
});
