// Every page, tab, dialog and menu at a phone's width (320 CSS pixels): the page never
// scrolls sideways, only the wide content inside it does. Read-only against the mock: the
// dialogs are opened and left without saving anything.

import { expect, test, type Page } from '@playwright/test';
import { expectNoSidewaysScroll, phone } from '../phone';
import { openAndRunQuery, resultsRegion } from '../helpers/query';
import { waitForSettled as settle } from '../helpers/shell';

test.use(phone);
test.describe.configure({ timeout: 90_000 });

async function visit(page: Page, url: string) {
  await page.goto(url);
  await settle(page);
  await expectNoSidewaysScroll(page, url);
}

/** Clicks `name` (a button, or a tab), then checks the page with what it opened. */
async function open(page: Page, name: string | RegExp, role: 'button' | 'tab' = 'button') {
  await page.getByRole(role, { name }).first().click();
  await settle(page);
  await expectNoSidewaysScroll(page, `${page.url()} after ${name}`);
  if ((await page.locator('dialog[open][aria-labelledby^="modal-title"]').count()) > 0) {
    await expectSheet(page, `${page.url()} after ${name}`);
  }
}

/** Clicks `name` to open a Modal.svelte dialog and verifies it docks as a full-width bottom sheet. */
async function openDialog(page: Page, name: string | RegExp) {
  await page.getByRole('button', { name }).first().click();
  await settle(page);
  await expectNoSidewaysScroll(page, `${page.url()} after ${name}`);
  await expectSheet(page, `${page.url()} after ${name}`);
}

/** An open dialog (Modal.svelte) docks at the bottom of a phone's screen, full width. */
async function expectSheet(page: Page, where: string) {
  const dialog = page.locator('dialog[open][aria-labelledby^="modal-title"]').last();
  await expect(dialog, `${where}: expected an open modal dialog`).toBeVisible();
  const box = await dialog.evaluate((d) => {
    const r = d.getBoundingClientRect();
    return { left: r.left, width: r.width, bottom: r.bottom, vw: innerWidth, vh: innerHeight };
  });
  expect(Math.abs(box.left), `${where}: the dialog's left edge`).toBeLessThanOrEqual(1);
  expect(Math.abs(box.width - box.vw), `${where}: the dialog's width`).toBeLessThanOrEqual(1);
  expect(Math.abs(box.bottom - box.vh), `${where}: the dialog's bottom`).toBeLessThanOrEqual(1);
}

async function run(page: Page, ds: string, query: string) {
  await openAndRunQuery(page, ds, query, { select: 'phone' });
  const results = resultsRegion(page);
  await expect(results.getByRole('tab', { name: /Table/ })).toBeVisible();
  await expectNoSidewaysScroll(page, 'the query page');
  return results;
}

test('the query page, each result view and its menus', async ({ page }, info) => {
  const results = await run(page, 'foaf', 'SELECT ?s ?p ?o WHERE { ?s ?p ?o } LIMIT 50');
  for (const view of [/Graph/, /Plan/, /Raw/, /Table/]) {
    await results.getByRole('tab', { name: view }).click();
    await expectNoSidewaysScroll(page, `the query page's ${view.source} view`);
  }
  await open(page, /^Explain\b/);
  await open(page, 'Library');
  await page.getByRole('menuitem', { name: /Save this query/ }).click();
  await expectNoSidewaysScroll(page, 'the save dialog');
  await expectSheet(page, 'the save dialog');
  await page.keyboard.press('Escape');
  await open(page, 'Format options');
  await open(page, /^Options$/);
  await expect(page.getByRole('combobox', { name: 'Branch' })).toBeVisible();
  // on a phone the dataset switcher is in the drawer
  await page.getByRole('button', { name: 'Menu' }).click();
  await page.getByRole('dialog', { name: 'Menu' }).locator('.ds-button').click();
  await expect(page.getByRole('listbox', { name: 'Datasets' })).toBeVisible();
  await expectNoSidewaysScroll(page, 'the dataset switcher');
  const screenshot = info.outputPath('phone-dataset-drawer.png');
  await page.screenshot({ path: screenshot });
  await info.attach('phone-dataset-drawer.png', { path: screenshot, contentType: 'image/png' });
});

test('the Map view', async ({ page }) => {
  const results = await run(
    page,
    'places',
    `PREFIX geo: <http://www.opengis.net/ont/geosparql#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
SELECT ?f ?label ?w WHERE {
  ?f rdfs:label ?label ; geo:hasDefaultGeometry|geo:hasGeometry ?g .
  ?g geo:asWKT|geo:asGeoJSON ?w .
}`,
  );
  await results.getByRole('tab', { name: 'Map' }).click();
  await expect(page.getByRole('region', { name: 'Result map' })).toHaveAttribute(
    'data-state',
    'ready',
  );
  await expectNoSidewaysScroll(page, 'the Map view');
});

test('the explorer: graph, schema and text search', async ({ page }) => {
  await visit(
    page,
    `/ui/explore?ds=foaf&iri=${encodeURIComponent('http://example.org/people/alice')}`,
  );
  await visit(page, '/ui/explore?ds=foaf&tab=schema');
  await openDialog(page, 'Draft shapes');
  await page
    .getByRole('dialog')
    .getByRole('button', { name: /^Draft$/ })
    .click();
  await expect(page.getByLabel('Draft text')).toContainText('sh:NodeShape');
  await expectNoSidewaysScroll(page, 'the drafted shapes');
  await page.keyboard.press('Escape');
  await visit(page, '/ui/explore?ds=places&iri=http%3A%2F%2Fexample.org%2Fplaces%2Fparis');
  await page.goto('/ui/explore?ds=foaf&tab=search');
  await page.getByLabel('Full-text query').fill('a');
  await open(page, /^Search$/);
});

test('the dataset list and a dataset with its panels and dialogs', async ({ page }) => {
  await visit(page, '/ui/datasets');
  await openDialog(page, 'New dataset');
  await page.keyboard.press('Escape');

  // (the mock validates SHACL only; tests/e2e/phone.spec.ts has the ShEx tab)
  await visit(page, '/ui/datasets/foaf');
  for (const dialog of ['Clone', /^Delete$/]) {
    await openDialog(page, dialog);
    await page.keyboard.press('Escape');
    await expect(page.locator('dialog[open]')).toHaveCount(0);
  }
  await visit(page, '/ui/datasets/foaf?tab=ops');
  for (const dialog of [/^Restore…$/, 'Back up now']) {
    await openDialog(page, dialog);
    await page.keyboard.press('Escape');
    await expect(page.locator('dialog[open]')).toHaveCount(0);
  }
  await visit(page, '/ui/datasets/foaf?tab=views');
  for (const dialog of [/^(Configure|Enable)…$/, 'New index…', /^Edit…$/]) {
    await openDialog(page, dialog);
    await page.keyboard.press('Escape');
    await expect(page.locator('dialog[open]')).toHaveCount(0);
  }
  // the spatial index panel
  await visit(page, '/ui/datasets/places?tab=views');
});

test('a branch: the selector, the Branches panel and its dialogs', async ({ page, request }) => {
  // the one write of these tests: a branch to show (it may exist from an earlier run)
  await request.post('/api/v1/datasets/foaf/branches', {
    data: { name: 'phone-check', note: 'a long note' },
  });
  await visit(page, '/ui/datasets/foaf?branch=phone-check&tab=data');
  await expect(page.getByRole('combobox', { name: 'Branch' })).toHaveValue('phone-check');
  await open(page, 'New branch');
  for (const dialog of ['Merge phone-check', 'Delete branch phone-check']) {
    await openDialog(page, dialog);
    await page.keyboard.press('Escape');
    await expect(page.locator('dialog[open]')).toHaveCount(0);
  }
  await page.addInitScript(() => localStorage.setItem('sparkles.dataset', 'foaf'));
  await visit(page, '/ui/query');
  await open(page, /^Options$/);
  await expect(page.getByRole('combobox', { name: 'Branch' })).toBeVisible();
});

test('Similar: from an entity and from a pasted vector', async ({ page }) => {
  await visit(
    page,
    `/ui/similar?ds=foaf&index=embedding&iri=${encodeURIComponent('http://example.org/resource/Ada_Lovelace')}`,
  );
  await expect(page.locator('tbody tr')).toHaveCount(10);
  await expectNoSidewaysScroll(page, 'the Similar results');
  await page.getByRole('radio', { name: 'Vector' }).click();
  await page
    .getByLabel(/^Vector/)
    .fill(`[${Array.from({ length: 8 }, () => '0.123456').join(', ')}]`);
  await open(page, /^Search$/);
});

test('backups: every tab, the drawer and the dialogs', async ({ page }) => {
  await visit(page, '/ui/admin/backups');
  await open(page, 'foaf-before-reload');
  await page.keyboard.press('Escape');
  await open(page, /Repositories/, 'tab');
  await openDialog(page, 'Add repository');
  await page.keyboard.press('Escape');
  await open(page, /Policies/, 'tab');
  await openDialog(page, 'New policy');
  await page.keyboard.press('Escape');
  await open(page, /Activity/, 'tab');
});

test('the server, tokens, sign-in and CLI pages', async ({ page }) => {
  for (const url of ['/ui/', '/ui/admin/server', '/ui/admin/tokens', '/ui/login', '/ui/cli/device'])
    await visit(page, url);
});

test('the ontology editor: the trees, a frame, the header and the new-class dialog', async ({
  page,
}) => {
  // the page keeps the change feed open, so it waits for the tree instead of an idle network
  const ready = async (url: string) => {
    await page.goto(url);
    await expect(page.getByRole('tree').first()).toBeVisible({ timeout: 30_000 });
    await expect(page.locator('main .spinner')).toHaveCount(0, { timeout: 15_000 });
    await expectNoSidewaysScroll(page, url);
  };
  await ready('/ui/workbench/ontology?ds=uni');
  await ready(
    `/ui/workbench/ontology?ds=uni&inferred=1&iri=${encodeURIComponent('http://example.org/uni#Professor')}`,
  );
  await expect(page.locator('.frame [data-section="sub"]')).toContainText('Employee');
  await expectNoSidewaysScroll(page, 'the frame of Professor');
  await page.getByRole('button', { name: /^Usage/ }).click();
  await expectNoSidewaysScroll(page, 'the usage view');
  await page.getByRole('button', { name: 'New', exact: true }).click();
  await expect(page.getByRole('dialog', { name: 'New class' })).toBeVisible();
  await expectNoSidewaysScroll(page, 'the new-class dialog');
  await expectSheet(page, 'the new-class dialog');
  await page.keyboard.press('Escape');
  await page.getByRole('tab', { name: 'Axioms' }).click();
  await expect(page.getByRole('heading', { name: 'Ontology axioms & header' })).toBeVisible();
  await expectNoSidewaysScroll(page, 'the header');
});

test("the thesaurus editor's dialogs dock as a sheet", async ({ page }) => {
  await page.goto('/ui/workbench/thesaurus?ds=thes');
  await expect(page.getByRole('tree').first()).toBeVisible({ timeout: 30_000 });
  await page.getByTestId('thesaurus-new-trigger').click();
  await page.getByRole('menuitem', { name: 'Concept', exact: true }).click();
  await expect(page.getByRole('dialog', { name: 'New concept' })).toBeVisible();
  await expectNoSidewaysScroll(page, 'the new-concept dialog');
  await expectSheet(page, 'the new-concept dialog');
});
