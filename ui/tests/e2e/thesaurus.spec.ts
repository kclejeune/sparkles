// The thesaurus editor against a real server without auth: a small thesaurus loaded into a
// dataset of its own, read as a lazy concept tree and searched in two languages, then
// edited on a session branch. Each edit is previewed as a dry run of a SPARQL update with
// If-Match and committed. The test checks the built-in SKOS shapes against the thesaurus,
// that main keeps none of the edits, that undo takes a commit back, that the notes form
// reads the built-in shapes and that the unrelated triples stay as they were.

import type { APIRequestContext } from '@playwright/test';
import { expect, open } from './fixtures';
import {
  commitPreview,
  conceptNode as node,
  conceptsTree as tree,
  expandTreeItem,
  expectHeadShown,
  previewDialog as preview,
  thesaurusLabels as labels,
} from '../helpers/workbench';

open.describe.configure({ mode: 'serial', timeout: 120_000 });

const DS = 'thes-e2e';
const TH = 'http://example.org/thesaurus/';
const SKOS = 'http://www.w3.org/2004/02/skos/core#';

const TURTLE = `
@prefix skos: <${SKOS}> . @prefix skosxl: <http://www.w3.org/2008/05/skos-xl#> .
@prefix th: <${TH}> .
th:animals a skos:ConceptScheme ; skos:prefLabel "Animals"@en ; skos:hasTopConcept th:vertebrates .
th:vertebrates a skos:Concept ; skos:inScheme th:animals ; skos:topConceptOf th:animals ;
  skos:prefLabel "Vertebrates"@en , "Vertébrés"@fr ; skos:narrower th:mammals , th:birds .
th:mammals a skos:Concept ; skos:inScheme th:animals ; skos:broader th:vertebrates ;
  skos:prefLabel "Mammals"@en , "Mammifères"@fr ; skos:narrower th:bats .
th:birds a skos:Concept ; skos:inScheme th:animals ; skos:broader th:vertebrates ;
  skos:prefLabel "Birds"@en ; skos:altLabel "Birds"@en .
th:bats a skos:Concept ; skos:inScheme th:animals ; skos:broader th:mammals ;
  skos:prefLabel "Bats"@en ; skosxl:altLabel th:bats-xl .
th:bats-xl a skosxl:Label ; skosxl:literalForm "Chiroptera"@la .
th:flight a skos:Concept ; skos:inScheme th:animals ; skos:prefLabel "Flying animals"@en .
<urn:unrelated:s> <urn:unrelated:p> "kept as it is" .
`;

async function count(request: APIRequestContext, target: string, pattern: string) {
  const r = await request.post(`/${target}/query`, {
    headers: {
      'Content-Type': 'application/sparql-query',
      Accept: 'application/sparql-results+json',
    },
    data: `SELECT (COUNT(*) AS ?n) WHERE { ${pattern} }`,
  });
  expect(r.ok(), await r.text()).toBe(true);
  return Number((await r.json()).results.bindings[0].n.value);
}

open.beforeAll(async ({ request }) => {
  const r = await request.post('/api/v1/datasets', { data: { dbName: DS, dbType: 'persistent' } });
  expect(r.ok(), await r.text()).toBe(true);
  const loaded = await request.post(`/${DS}/data`, {
    headers: { 'Content-Type': 'text/turtle' },
    data: TURTLE,
  });
  expect(loaded.ok(), await loaded.text()).toBe(true);
});

open('the tree, the search and the checks read the thesaurus', async ({ page, request }) => {
  const shapes = await request.get('/api/v1/tools/skos/shapes');
  expect(shapes.ok()).toBe(true);
  expect(await shapes.text()).toContain('urn:x-sparkles:skos:');

  await page.goto(`/ui/workbench/thesaurus?ds=${DS}`);
  await expect(node(page, 'Vertebrates')).toBeVisible({ timeout: 30_000 });
  await expect(tree(page).getByRole('treeitem', { name: 'Flying animals' })).toContainText(
    'not a top concept',
  );
  await expandTreeItem(tree(page), 'Vertebrates');
  await expandTreeItem(tree(page), 'Mammals');
  await expect(node(page, 'Bats')).toBeVisible();

  await page.getByRole('searchbox', { name: 'Search labels' }).fill('mammif');
  const hit = page.getByRole('region', { name: 'Search results' }).getByRole('button').first();
  await expect(hit).toContainText('“Mammifères”@fr');
  await page.getByRole('searchbox', { name: 'Search labels' }).fill('chiro');
  await expect(hit).toContainText('Bats');
  await hit.click();
  await expect(labels(page).locator('tr[data-lang="la"] .badge')).toHaveText('XL');

  // Birds is both preferred and alternative: S13, from the server's shapes
  await page.getByRole('tab', { name: 'Validation' }).click();
  const results = page.getByRole('list', { name: 'Check results' });
  await expect(results).toContainText('S13');
  await expect(results.getByRole('button', { name: 'Birds' }).first()).toBeVisible();
});

open(
  'edits on a session branch leave main and unrelated triples alone',
  async ({ page, request }) => {
    const before = await count(request, DS, '?s ?p ?o');
    await page.goto(`/ui/workbench/thesaurus?ds=${DS}&iri=${encodeURIComponent(TH + 'bats')}`);
    await expect(page.getByRole('heading', { name: 'Bats' })).toBeVisible({ timeout: 30_000 });
    await page.getByRole('button', { name: 'Start session' }).click();
    await expect(page).toHaveURL(/branch=skos\./);
    const branch = new URL(page.url()).searchParams.get('branch')!;
    const on = `${DS}@${branch}`;
    const commit = async () => {
      await commitPreview(page);
      await expectHeadShown(page, request, on);
    };
    await expect(page.getByRole('heading', { name: 'Bats' })).toBeVisible();

    // a French preferred label, whose commit message is not ASCII
    const add = page.getByRole('form', { name: 'Add a label' });
    await add.getByRole('combobox', { name: 'Kind' }).selectOption('pref');
    await add.getByRole('textbox', { name: 'Label' }).fill('Chauves-souris');
    await add.getByRole('combobox', { name: 'Language' }).fill('fr');
    await add.getByRole('button', { name: 'Add' }).click();
    await commit();
    await expect(labels(page).locator('tr[data-lang="fr"]')).toContainText('Chauves-souris');

    // the XL label made plain, then undone
    await labels(page).getByRole('button', { name: 'Make Chiroptera a plain label' }).click();
    await commit();
    await expect(labels(page).locator('tr[data-lang="la"] .badge')).toHaveCount(0);
    expect(await count(request, on, `<${TH}bats-xl> ?p ?o`)).toBe(0);
    await page.getByRole('button', { name: /^Undo/ }).click();
    await expect(preview(page)).toContainText('Undo:');
    await commit();
    await expect(labels(page).locator('tr[data-lang="la"] .badge')).toHaveText('XL');
    expect(await count(request, on, `<${TH}bats-xl> ?p ?o`)).toBe(2);

    // Bats moved under Flying animals with both directions of the hierarchy
    await expect(tree(page).getByRole('button', { name: 'Collapse Mammals' })).toBeVisible();
    await node(page, 'Bats').dragTo(node(page, 'Flying animals'));
    await expect(preview(page)).toContainText('Move Bats under Flying animals');
    await commit();
    expect(await count(request, on, `<${TH}bats> <${SKOS}broader> <${TH}flight>`)).toBe(1);
    expect(await count(request, on, `<${TH}flight> <${SKOS}narrower> <${TH}bats>`)).toBe(1);
    expect(await count(request, on, `<${TH}bats> <${SKOS}broader> <${TH}mammals>`)).toBe(0);
    expect(await count(request, on, `<${TH}mammals> <${SKOS}narrower> <${TH}bats>`)).toBe(0);

    // a related link, written in both directions
    await page.getByRole('button', { name: 'Relations', exact: true }).click();
    await page.getByRole('button', { name: 'Add related', exact: true }).click();
    const picker = page.getByRole('group', { name: 'Related picker' });
    await picker.getByRole('searchbox').fill('bird');
    await picker.getByRole('button', { name: /Birds/ }).click();
    await commit();
    expect(await count(request, on, `<${TH}birds> <${SKOS}related> <${TH}bats>`)).toBe(1);

    // a definition through the notes form of the built-in shapes
    await page.getByRole('button', { name: 'Notes', exact: true }).click();
    await expect(page.getByRole('region', { name: 'Details' })).toContainText(
      'built-in SKOS shapes',
    );
    await expect(page.getByRole('region', { name: 'Details' })).toContainText('Definition');
    // the server checks the change against the built-in shapes before the save
    const notes = page.getByRole('region', { name: 'Details' });
    await notes.getByRole('textbox', { name: 'Definition', exact: true }).fill('Mammals that fly.');
    await expect(notes.getByText(/^0 problems · 1 change/)).toBeVisible();
    await notes.getByRole('button', { name: 'Save', exact: true }).click();
    await expect(page.getByText(/Saved commit \d+ to branch skos\./)).toBeVisible();
    expect(await count(request, on, `<${TH}bats> <${SKOS}definition> "Mammals that fly."`)).toBe(1);

    // a new concept under Bats
    await page.getByTestId('thesaurus-new-trigger').click();
    await page.getByRole('menuitem', { name: 'Concept', exact: true }).click();
    const create = page.getByRole('dialog', { name: 'New concept' });
    await create.getByRole('textbox', { name: 'Preferred label' }).fill('Fruit bats');
    await create.getByRole('button', { name: 'Preview' }).click();
    await commit();
    await expect(page.getByRole('heading', { name: 'Fruit bats' })).toBeVisible();
    expect(await count(request, on, `?c <${SKOS}broader> <${TH}bats>`)).toBe(1);

    // main kept none of it, and the branch kept the unrelated triple
    expect(await count(request, DS, '?s ?p ?o')).toBe(before);
    expect(await count(request, DS, `<${TH}bats> <${SKOS}broader> <${TH}mammals>`)).toBe(1);
    expect(await count(request, on, '<urn:unrelated:s> <urn:unrelated:p> "kept as it is"')).toBe(1);
  },
);

open(
  'a conditional notes form edits only its named graph and refuses a stale page',
  async ({ page, request }) => {
    const ds = 'thes-graphs-e2e';
    const r = await request.post('/api/v1/datasets', { data: { dbName: ds, dbType: 'mem' } });
    expect(r.ok(), await r.text()).toBe(true);
    const up = (u: string) =>
      request.post(`/${ds}/update`, {
        headers: { 'Content-Type': 'application/sparql-update' },
        data: u,
      });
    const note = `<${TH}owls> <${SKOS}note> "Night birds"@en`;
    expect(
      (
        await up(`INSERT DATA { GRAPH <urn:g> { <${TH}owls> a <${SKOS}Concept> ;
        <${SKOS}prefLabel> "Owls"@en . ${note} } ${note} }`)
      ).ok(),
    ).toBe(true);
    const url = `/ui/workbench/thesaurus?ds=${ds}&graph=${encodeURIComponent('urn:g')}&iri=${encodeURIComponent(
      TH + 'owls',
    )}&view=notes`;
    const details = page.getByRole('region', { name: 'Details' });
    await page.goto(url);
    const definition = details.getByRole('textbox', { name: 'Definition', exact: true });
    await definition.fill('Flying birds');
    const save = details.getByRole('button', { name: 'Save', exact: true });
    const saved = page.waitForResponse('**/api/v1/datasets/*/forms/save');
    await save.click();
    const reply = await saved;
    expect(reply.ok(), await reply.text()).toBe(true);
    expect(reply.request().headers()['if-match']).toMatch(/^W\/"/);
    expect(reply.request().postDataJSON().graph).toBe('urn:g');
    expect(
      await count(request, ds, `GRAPH <urn:g> { <${TH}owls> <${SKOS}definition> "Flying birds" }`),
    ).toBe(1);
    expect(await count(request, ds, note)).toBe(1);
    await page.reload();
    await expect(definition).toHaveValue('Flying birds');
    await definition.fill('Stale draft');
    await page.route('**/api/v1/datasets/*/forms/save', async (held) => {
      expect((await up('INSERT DATA { <urn:unrelated> <urn:p> 1 }')).ok()).toBe(true);
      await held.continue();
    });
    const refused = page.waitForResponse('**/api/v1/datasets/*/forms/save');
    await save.click();
    expect((await refused).status()).toBe(412);
    expect(
      await count(request, ds, `GRAPH <urn:g> { <${TH}owls> <${SKOS}definition> "Flying birds" }`),
    ).toBe(1);
  },
);
