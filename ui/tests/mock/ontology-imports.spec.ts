// Import resolution in the ontology editor (ROADMAP item 624) against the mock's `uni`
// dataset: the Imports tab draws the closure with a cycle and an unresolved import, adds and
// removes a map entry, loads an XML catalog with its file and fetches an import into a graph;
// the switch that excludes imported axioms; a reader and a protected branch, which see the
// closure and the map without the actions; and the phone layout. Each test works on its own
// branch. The mock shares the map across branches, so each test uses its own import IRIs.

import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import { expectNoSidewaysScroll } from '../phone';
import {
  importMapTable as mapTable,
  importsClosure as closure,
  openImportsTab,
  unresolvedImports as unresolved,
} from '../helpers/workbench';

test.describe.configure({ timeout: 90_000 });

const OWL = 'http://www.w3.org/2002/07/owl#';

async function newBranch(request: APIRequestContext, name: string) {
  const made = await request.post('/api/v1/datasets/uni/branches', { data: { name } });
  expect(made.status()).toBe(201);
}

async function update(request: APIRequestContext, branch: string, sparql: string) {
  const r = await request.post(`/uni/update?branch=${branch}`, {
    headers: { 'Content-Type': 'application/sparql-update' },
    data: sparql,
  });
  expect(r.ok(), await r.text()).toBe(true);
}

/** The default graph imports `lib` (which imports `lib2`, which imports `lib` back) and `missing`. */
async function seed(request: APIRequestContext, branch: string, tag: string) {
  await update(
    request,
    branch,
    `INSERT DATA {
      <http://example.org/uni> <${OWL}imports> <http://example.org/${tag}/lib>, <http://example.org/${tag}/missing> .
      GRAPH <http://example.org/${tag}/lib> { <http://example.org/${tag}/lib> <${OWL}imports> <http://example.org/${tag}/lib2> }
      GRAPH <http://example.org/${tag}/lib2> { <http://example.org/${tag}/lib2> <${OWL}imports> <http://example.org/${tag}/lib> }
    }`,
  );
}

const openImports = (page: Page, branch: string, extra: Record<string, string> = {}) =>
  openImportsTab(page, { ds: 'uni', branch, tab: 'imports', ...extra });

const whoami = (name: string, level: string) => ({
  authEnabled: true,
  principal: { kind: 'token', name },
  method: 'bearer',
  server: [],
  datasets: { uni: level },
  canMintTokens: false,
  logout: false,
});

test('the closure shows cycles and unresolved imports, and the map resolves an import', async ({
  page,
  request,
}) => {
  const branch = 'imports-map';
  await newBranch(request, branch);
  try {
    await seed(request, branch, 'm');
    await openImports(page, branch);
    await expect(page.getByRole('status').filter({ hasText: 'unresolved' })).toContainText(
      '3 imports, 1 unresolved, 2 edges close cycles.',
    );
    await expect(closure(page).getByText('cycle')).toHaveCount(2);
    await expect(unresolved(page)).toContainText('http://example.org/m/missing');
    // a manual entry sends the missing import to a graph of the dataset
    await page.getByRole('textbox', { name: 'Import IRI' }).fill('http://example.org/m/missing');
    await page.getByRole('textbox', { name: 'Graph' }).fill('http://example.org/m/lib2');
    await page.getByRole('button', { name: 'Add entry' }).click();
    await expect(mapTable(page)).toContainText('manual');
    await expect(unresolved(page)).toHaveCount(0);
    await expect(closure(page)).toContainText('by the import map');
    await mapTable(page)
      .getByRole('button', { name: 'Remove the entry for http://example.org/m/missing' })
      .click();
    await expect(unresolved(page)).toContainText('http://example.org/m/missing');
  } finally {
    await request.delete(`/api/v1/datasets/uni/branches/${branch}?force=true`);
  }
});

test('a catalog loads its file and a fetch loads an import, each one commit', async ({
  page,
  request,
}) => {
  const branch = 'imports-load';
  await newBranch(request, branch);
  try {
    await update(
      request,
      branch,
      `INSERT DATA { <http://example.org/uni> <${OWL}imports> <http://example.org/c/lib>, <http://imports.mock/units.ttl> }`,
    );
    await openImports(page, branch);
    await expect(unresolved(page).locator('li')).toHaveCount(2);
    const catalog = `<?xml version="1.0"?>
<catalog xmlns="urn:oasis:names:tc:entity:xmlns:xml:catalog">
  <uri name="http://example.org/c/lib" uri="lib.ttl"/>
  <rewriteURI uriStartString="http://example.org/r/" rewritePrefix="r/"/>
</catalog>`;
    const form = page.getByRole('form', { name: 'Load an XML catalog' });
    await form.getByLabel('Catalog').setInputFiles({
      name: 'catalog-v001.xml',
      mimeType: 'application/xml',
      buffer: Buffer.from(catalog),
    });
    await form.getByLabel('Files').setInputFiles({
      name: 'lib.ttl',
      mimeType: 'text/turtle',
      buffer: Buffer.from(`<http://example.org/c/Lib> a <${OWL}Class> .`),
    });
    await form.getByRole('button', { name: 'Load catalog' }).click();
    await expect(page.getByRole('status').filter({ hasText: 'Loaded 1 file' })).toContainText(
      '1 skipped: rewriteURI http://example.org/r/',
    );
    await expect(mapTable(page)).toContainText('catalog');
    await expect(unresolved(page).locator('li')).toHaveCount(1);
    // the remaining import is fetched through the outbound policy
    await unresolved(page).getByRole('button', { name: 'Fetch into graph' }).click();
    await expect(page.getByRole('status').filter({ hasText: 'Fetched' })).toBeVisible();
    await expect(unresolved(page)).toHaveCount(0);
    await expect(mapTable(page)).toContainText('"mock-1"');
    await expect(mapTable(page).getByRole('button', { name: 'Refresh' })).toBeVisible();
    const commits = await (
      await request.get(`/api/v1/datasets/uni/commits?branch=${branch}&limit=5`)
    ).json();
    const messages = commits.commits.map((c: { message?: string }) => c.message ?? '');
    expect(messages[0]).toBe('Fetch the import http://imports.mock/units.ttl');
    expect(messages[1]).toBe('Load the XML catalog catalog-v001.xml');
  } finally {
    await request.delete(`/api/v1/datasets/uni/branches/${branch}?force=true`);
  }
});

test('excluding imported axioms reads the views without the imports', async ({ page, request }) => {
  const branch = 'imports-switch';
  await newBranch(request, branch);
  try {
    await seed(request, branch, 's');
    await openImports(page, branch);
    await expect(closure(page)).toBeVisible();
    const reads: string[] = [];
    page.on('request', (r) => {
      if (r.url().includes('/api/v1/datasets/uni/ontology?')) reads.push(r.url());
    });
    await page.getByRole('checkbox', { name: 'Imported axioms' }).uncheck();
    await expect(page).toHaveURL(/imports=0/);
    await expect(page.getByText('The views exclude imported axioms.')).toBeVisible();
    await expect.poll(() => reads.some((u) => u.includes('imports=false'))).toBe(true);
    await page.getByRole('checkbox', { name: 'Imported axioms' }).check();
    await expect(closure(page)).toBeVisible();
  } finally {
    await request.delete(`/api/v1/datasets/uni/branches/${branch}?force=true`);
  }
});

test('a catalog folder keeps the paths of the files in its subfolders', async ({
  page,
  request,
}) => {
  const branch = 'imports-folder';
  await newBranch(request, branch);
  const dir = mkdtempSync(join(tmpdir(), 'onto-catalog-'));
  try {
    await update(
      request,
      branch,
      `INSERT DATA { <http://example.org/uni> <${OWL}imports> <http://example.org/f/lib> }`,
    );
    const catalog = `<?xml version="1.0"?>
<catalog xmlns="urn:oasis:names:tc:entity:xmlns:xml:catalog">
  <uri name="http://example.org/f/lib" uri="sub/lib.ttl"/>
</catalog>`;
    mkdirSync(join(dir, 'onto', 'sub'), { recursive: true });
    writeFileSync(join(dir, 'onto', 'catalog-v001.xml'), catalog);
    writeFileSync(
      join(dir, 'onto', 'sub', 'lib.ttl'),
      `<http://example.org/f/Lib> a <${OWL}Class> .`,
    );
    await openImports(page, branch);
    await expect(unresolved(page).locator('li')).toHaveCount(1);
    const form = page.getByRole('form', { name: 'Load an XML catalog' });
    await form.getByLabel('Catalog').setInputFiles(join(dir, 'onto', 'catalog-v001.xml'));
    await form.getByLabel('Folder').setInputFiles(join(dir, 'onto'));
    await form.getByRole('button', { name: 'Load catalog' }).click();
    await expect(page.getByRole('status').filter({ hasText: 'Loaded 1 file' })).not.toContainText(
      'skipped',
    );
    await expect(unresolved(page)).toHaveCount(0);
  } finally {
    rmSync(dir, { recursive: true, force: true });
    await request.delete(`/api/v1/datasets/uni/branches/${branch}?force=true`);
  }
});

test('the switch and a map change read the tree and the frame again', async ({ page, request }) => {
  const branch = 'imports-reread';
  await newBranch(request, branch);
  try {
    await seed(request, branch, 'reread');
    await page.goto(`/ui/workbench/ontology?${new URLSearchParams({ ds: 'uni', branch })}`);
    const classes = page.getByRole('tree', { name: 'Classes (asserted)' });
    const agent = classes.getByRole('button', { name: 'Agent', exact: true });
    await expect(agent).toBeVisible({ timeout: 30_000 });
    // toggling the switch, with no class selected, reads the roots again each time
    const toggle = page.getByRole('checkbox', { name: 'Imported axioms' });
    await toggle.uncheck();
    await expect(page).toHaveURL(/imports=0/);
    await expect(agent).toBeVisible();
    await toggle.check();
    await expect(page).not.toHaveURL(/imports=0/);
    await expect(agent).toBeVisible();
    // a filter searches and reads ancestors with the switch's selection
    await toggle.uncheck();
    await expect(page).toHaveURL(/imports=0/);
    const filtered: string[] = [];
    page.on('request', (r) => {
      if (/\/api\/v1\/datasets\/uni\/ontology\/(search|hierarchy)\?/.test(r.url()))
        filtered.push(r.url());
    });
    await page.getByRole('searchbox', { name: 'Filter' }).fill('Agent');
    await expect.poll(() => filtered.some((u) => u.includes('/hierarchy?'))).toBe(true);
    expect(filtered.filter((u) => u.includes('/search?')).length).toBeGreaterThan(0);
    for (const u of filtered) expect(u, u).toContain('imports=false');
    await page.getByRole('searchbox', { name: 'Filter' }).fill('');
    await toggle.check();
    await expect(page).not.toHaveURL(/imports=0/);
    // a map change keeps the commit, and the tree and the frame are read again
    await agent.click();
    await expect(page).toHaveURL(/iri=/);
    await page.getByRole('tab', { name: 'Imports' }).click();
    await expect(page.getByRole('region', { name: 'Imports' })).toBeVisible();
    const reads: string[] = [];
    page.on('request', (r) => {
      if (/\/api\/v1\/datasets\/uni\/ontology\/(hierarchy|entity)\?/.test(r.url()))
        reads.push(r.url());
    });
    await page
      .getByRole('textbox', { name: 'Import IRI' })
      .fill('http://example.org/reread/missing');
    await page.getByRole('textbox', { name: 'Graph' }).fill('http://example.org/reread/lib2');
    // a catalog chosen before the map change stays chosen, and the notice stays
    const form = page.getByRole('form', { name: 'Load an XML catalog' });
    const mapOnly = `<catalog xmlns="urn:oasis:names:tc:entity:xmlns:xml:catalog">
  <uri name="http://example.org/reread/other" uri="http://example.org/reread/lib"/>
</catalog>`;
    await form.getByLabel('Catalog').setInputFiles({
      name: 'map-only.xml',
      mimeType: 'application/xml',
      buffer: Buffer.from(mapOnly),
    });
    await page.getByRole('button', { name: 'Add entry' }).click();
    await expect(mapTable(page)).toContainText('manual');
    await expect(page.getByText('The entry was added.')).toBeVisible();
    await expect(form.getByRole('button', { name: 'Load catalog' })).toBeEnabled();
    await page.getByRole('tab', { name: 'Tree' }).click();
    await expect(agent).toBeVisible();
    await expect.poll(() => reads.some((u) => u.includes('/hierarchy?'))).toBe(true);
    await expect.poll(() => reads.some((u) => u.includes('/entity?'))).toBe(true);
    // a catalog that only maps, and so makes no commit, reads them again too
    await page.getByRole('tab', { name: 'Imports' }).click();
    await form.getByLabel('Catalog').setInputFiles({
      name: 'map-only.xml',
      mimeType: 'application/xml',
      buffer: Buffer.from(mapOnly),
    });
    // the reads may start before the status shows, so the list is cleared before the load
    reads.length = 0;
    await form.getByRole('button', { name: 'Load catalog' }).click();
    await expect(page.getByRole('status').filter({ hasText: 'mapped 1 import' })).toBeVisible();
    await page.getByRole('tab', { name: 'Tree' }).click();
    await expect(agent).toBeVisible();
    await expect.poll(() => reads.some((u) => u.includes('/entity?'))).toBe(true);
  } finally {
    await request.delete(`/api/v1/datasets/uni/branches/${branch}?force=true`);
  }
});

test('a reader sees the closure and the map without the actions', async ({ page, request }) => {
  const branch = 'imports-reader';
  await newBranch(request, branch);
  try {
    await seed(request, branch, 'r');
    await page.route('**/api/v1/auth/me', (route) =>
      route.fulfill({ json: whoami('reader', 'read') }),
    );
    await page.setViewportSize({ width: 360, height: 760 });
    await openImports(page, branch);
    await expect(unresolved(page)).toContainText('http://example.org/r/missing');
    await expect(page.getByText('Import map')).toBeVisible();
    await expect(page.getByRole('button', { name: 'Fetch into graph' })).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'Add entry' })).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'Load catalog' })).toHaveCount(0);
    await expectNoSidewaysScroll(page, 'the imports tab at phone width');
  } finally {
    await request.delete(`/api/v1/datasets/uni/branches/${branch}?force=true`);
  }
});

test('a protected branch shows no actions and refuses a fetch', async ({ page, request }) => {
  const branch = 'imports-protected';
  await newBranch(request, branch);
  try {
    await update(
      request,
      branch,
      `INSERT DATA { <http://example.org/uni> <${OWL}imports> <http://imports.mock/units.ttl> }`,
    );
    const p = await request.patch(`/api/v1/datasets/uni/branches/${branch}`, {
      data: { protected: true },
    });
    expect(p.ok(), await p.text()).toBe(true);
    await openImports(page, branch);
    await expect(unresolved(page)).toContainText('http://imports.mock/units.ttl');
    await expect(page.getByRole('button', { name: 'Fetch into graph' })).toHaveCount(0);
    const r = await request.post(`/api/v1/datasets/uni/ontology/imports/fetch?branch=${branch}`, {
      data: { iri: 'http://imports.mock/units.ttl' },
    });
    expect(r.status()).toBe(403);
  } finally {
    await request.patch(`/api/v1/datasets/uni/branches/${branch}`, { data: { protected: false } });
    await request.delete(`/api/v1/datasets/uni/branches/${branch}?force=true`);
  }
});

test('a full summary of a newer commit whose head fails to read again offers a retry', async ({
  page,
  request,
}) => {
  // ROADMAP item 735: the Header tab's full summary lands at a newer commit than the head on
  // screen, the head's next read fails, and the counts wait for Count the axioms instead of
  // spinning or reading again by themselves
  const branch = 'full-behind';
  await newBranch(request, branch);
  try {
    await page.goto(`/ui/workbench/ontology?${new URLSearchParams({ ds: 'uni', branch })}`);
    await expect(page.getByRole('button', { name: 'Agent', exact: true })).toBeVisible({
      timeout: 30_000,
    });
    let bumped = false;
    let fulls = 0;
    await page.route('**/api/v1/datasets/uni/ontology?*', async (route) => {
      const head = new URL(route.request().url()).searchParams.get('view') === 'head';
      if (!head) {
        fulls++;
        if (!bumped) {
          bumped = true;
          await update(request, branch, 'INSERT DATA { <urn:x> <urn:p> "1" }');
        }
      }
      if (head && bumped) return route.fulfill({ status: 500, body: 'unavailable' });
      return route.continue();
    });
    await page.getByRole('tab', { name: 'Header' }).click();
    const contents = page.getByRole('region', { name: 'Contents' });
    await expect(contents).toContainText('The ontology changed while its axioms were counted.');
    await expect(contents.getByRole('button', { name: 'Count the axioms' })).toBeVisible();
    await expect(contents).not.toContainText('Counting the axioms');
    expect(fulls).toBe(1);
  } finally {
    await page.unrouteAll({ behavior: 'ignoreErrors' });
    await request.delete(`/api/v1/datasets/uni/branches/${branch}?force=true`);
  }
});

test('a retried full summary whose head moves on again waits for Count the axioms', async ({
  page,
  request,
}) => {
  // ROADMAP item 735: the head shows C1, the full summary lands at C2 and the head's next read
  // fails; Count the axioms reads the full summary at C2 again while the ontology moves to C3,
  // and the head's read of C3 neither starts another full read nor loses the retry's outcome
  const branch = 'full-retry';
  await newBranch(request, branch);
  try {
    await page.goto(`/ui/workbench/ontology?${new URLSearchParams({ ds: 'uni', branch })}`);
    await expect(page.getByRole('button', { name: 'Agent', exact: true })).toBeVisible({
      timeout: 30_000,
    });
    let fulls = 0;
    let failHeads = false;
    await page.route('**/api/v1/datasets/uni/ontology?*', async (route) => {
      const head = new URL(route.request().url()).searchParams.get('view') === 'head';
      if (head) {
        if (failHeads) return route.fulfill({ status: 500, body: 'unavailable' });
        return route.continue();
      }
      fulls++;
      if (fulls === 1) {
        failHeads = true;
        await update(request, branch, 'INSERT DATA { <urn:x> <urn:p> "1" }');
        return route.continue();
      }
      // the retry: the summary of C2, then a write to C3 before the head reads again
      const response = await route.fetch();
      failHeads = false;
      await update(request, branch, 'INSERT DATA { <urn:x> <urn:p> "2" }');
      return route.fulfill({ response });
    });
    await page.getByRole('tab', { name: 'Header' }).click();
    const contents = page.getByRole('region', { name: 'Contents' });
    await expect(contents).toContainText('The ontology changed while its axioms were counted.');
    await contents.getByRole('button', { name: 'Count the axioms' }).click();
    await expect.poll(() => fulls).toBe(2);
    await expect(contents).toContainText('The ontology changed while its axioms were counted.');
    await expect(contents.getByRole('button', { name: 'Count the axioms' })).toBeVisible();
    await expect(contents).not.toContainText('Counting the axioms');
    await page.waitForTimeout(1000);
    expect(fulls).toBe(2);
  } finally {
    await page.unrouteAll({ behavior: 'ignoreErrors' });
    await request.delete(`/api/v1/datasets/uni/branches/${branch}?force=true`);
  }
});
