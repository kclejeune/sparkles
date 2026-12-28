import { readFile } from 'node:fs/promises';
import { expect, test, type Page, type Request } from '@playwright/test';
import {
  runQueryButton,
  seedQueryTab,
  setEditorText,
  tableTab,
  resultsGrid,
} from '../helpers/query';

const headers = {
  'Sparkles-Dataset-Id': 'owner',
  'Sparkles-Branch': 'dev',
  'Sparkles-Branch-Id': 'serving',
  'Sparkles-Graph-Scope': 'union=false',
  'Sparkles-Commit': '60',
};
const graphQuery = 'CONSTRUCT { ?s ?p ?o GRAPH ?g { ?s ?p ?o } } WHERE { GRAPH ?g { ?s ?p ?o } }';
const iri = (value: string) => ({ type: 'uri', value });
const triple = ['urn:s', 'urn:p', 'urn:o'].map(iri);
const raw = (page: Page) => page.getByRole('tab', { name: 'Raw', exact: true });
async function save(page: Page, name: string) {
  const download = page.waitForEvent('download');
  await page.getByRole('button', { name, exact: true }).click();
  return readFile(await (await download).path(), 'utf8');
}

test('the graph comparison distinguishes the same statement in different graphs', async ({
  page,
}) => {
  await seedQueryTab(page, 'foaf', graphQuery);
  await page.route('**/foaf@dev/sparql?**', (route) => {
    const earlier = new URL(route.request().url()).searchParams.get('at') === 'commit:59';
    const commit = earlier ? 59 : 60;
    return route.fulfill({
      headers: { ...headers, 'Sparkles-Commit': String(commit) },
      json: {
        queryType: 'CONSTRUCT',
        triples: [triple],
        quads: [[...triple, iri(earlier ? 'urn:before' : 'urn:after')]],
        meta: { sentRows: 2, totalRows: 2, commit },
      },
    });
  });
  await page.goto('/ui/query?ds=foaf&branch=dev&from=commit:59&at=commit:60');
  await expect(page.getByRole('group', { name: 'Changes between the two commits' })).toContainText(
    '1 added, 1 removed, 1 unchanged',
  );
  await tableTab(page).click();
  const grid = resultsGrid(page);
  await expect(grid).toContainText('Default graph');
  await expect(grid.getByRole('row').filter({ has: gridcell(page, 'added') })).toContainText(
    'urn:after',
  );
  await expect(grid.getByRole('row').filter({ has: gridcell(page, 'removed') })).toContainText(
    'urn:before',
  );
});

const gridcell = (page: Page, name: string) => page.getByRole('gridcell', { name, exact: true });

for (const side of [59, 60]) {
  for (const mismatch of ['commit', 'branch']) {
    test(`a contradictory ${mismatch} at commit ${side} prevents comparison but keeps received JSON`, async ({
      page,
    }) => {
      await seedQueryTab(page, 'foaf', graphQuery);
      await page.route('**/foaf@dev/sparql?**', (route) => {
        const requested =
          new URL(route.request().url()).searchParams.get('at') === 'commit:59' ? 59 : 60;
        const commit =
          requested === side && mismatch === 'commit' ? (side === 59 ? 60 : 59) : requested;
        const branch = requested === side && mismatch === 'branch' ? 'other' : 'dev';
        return route.fulfill({
          headers: { ...headers, 'Sparkles-Commit': String(commit), 'Sparkles-Branch': branch },
          json: {
            queryType: 'CONSTRUCT',
            triples: [triple],
            meta: { sentRows: 1, totalRows: 1, commit },
          },
        });
      });
      await page.goto('/ui/query?ds=foaf&branch=dev&from=commit:59&at=commit:60');
      await expect(
        page.getByRole('alert').filter({ hasText: 'Comparison unavailable' }),
      ).toBeVisible();
      await expect(
        page.getByRole('group', { name: 'Changes between the two commits' }),
      ).toHaveCount(0);
      await raw(page).click();
      expect(JSON.parse(await save(page, 'Save received JSON')).triples).toEqual([triple]);
    });
  }
}

test('a capped graph keeps the received prefix and downloads the pinned dataset beyond it', async ({
  page,
}) => {
  await seedQueryTab(page, 'foaf', graphQuery, { limit: 1000 });
  const requests: Request[] = [];
  const all = Array.from({ length: 1000 }, (_, i) => [iri('urn:s' + i), ...triple.slice(1), null]);
  const full = [...all, [...triple, iri('urn:hidden')]];
  const nq = full
    .map(
      (row) =>
        row
          .filter((term) => term != null)
          .map((term) => `<${term!.value}>`)
          .join(' ') + ' .',
    )
    .join('\n');
  await page.route('**/foaf@dev/sparql?**', (route) => {
    const req = route.request();
    requests.push(req);
    if (req.headers().accept === 'application/n-quads')
      return route.fulfill({ headers, contentType: 'application/n-quads', body: nq });
    return route.fulfill({
      headers,
      json: {
        queryType: 'CONSTRUCT',
        quads: full,
        meta: { sentRows: full.length, totalRows: full.length },
      },
    });
  });
  await page.goto('/ui/query?ds=foaf&branch=dev');
  await runQueryButton(page).click();
  await raw(page).click();
  await expect(page.getByText(/Previewing the first 500/)).toBeVisible();
  await expect(page.getByRole('button', { name: /Turtle|N-Triples|RDF\/XML/ })).toHaveCount(0);
  const received = JSON.parse(await save(page, 'Save received JSON'));
  expect(received.quads).toHaveLength(1000);
  expect(received.meta.truncated).toBe('rows');
  await setEditorText(page, 'ASK {}');
  expect(await save(page, 'N-Quads')).toBe(nq);
  expect(requests).toHaveLength(2);
  expect(requests[1].postData()).toBe(graphQuery);
  const params = new URL(requests[1].url()).searchParams;
  expect(params.get('at')).toBe('commit:60');
  expect(params.has('send')).toBe(false);
});

test('a server-truncated DESCRIBE cannot be downloaded as a full graph', async ({ page }) => {
  await seedQueryTab(page, 'foaf', 'DESCRIBE <urn:s>');
  const partial = { ...headers, 'Sparkles-Describe-Truncated': 'true' };
  await page.route('**/foaf@dev/sparql?**', (route) =>
    route.request().headers().accept === 'application/n-quads'
      ? route.fulfill({
          headers: partial,
          contentType: 'application/n-quads',
          body: '<urn:s> <urn:p> <urn:o> .',
        })
      : route.fulfill({ headers: partial, json: { queryType: 'DESCRIBE', triples: [triple] } }),
  );
  await page.goto('/ui/query?ds=foaf&branch=dev');
  await runQueryButton(page).click();
  await raw(page).click();
  await expect(page.getByText(/server reached its DESCRIBE limit/)).toBeVisible();
  const downloads: string[] = [];
  page.on('download', (file) => downloads.push(file.suggestedFilename()));
  await page.getByRole('button', { name: 'N-Quads' }).click();
  await expect(page.getByText(/server truncated the DESCRIBE result/)).toBeVisible();
  expect(downloads).toEqual([]);
});

test('a saved download preserves the submitted version, digest and form after edits', async ({
  page,
}) => {
  const requests: Request[] = [];
  await page.route('**/api/v1/datasets/foaf/stored-queries/lookup', (route) =>
    route.fulfill({
      json: {
        name: 'lookup',
        query: 'SELECT ?s WHERE { ?s ?p ?wanted }',
        parameters: { wanted: { type: 'string' } },
        version: { version: 7, digest: 'definition-seven' },
      },
    }),
  );
  await page.route('**/api/v1/datasets/foaf/stored-queries/lookup/run?**branch=dev*', (route) => {
    const req = route.request();
    requests.push(req);
    const evidence = {
      ...headers,
      'Sparkles-Query-Version': '7',
      'Sparkles-Query-Digest': 'definition-seven',
    };
    return req.headers().accept === 'text/csv'
      ? route.fulfill({ headers: evidence, contentType: 'text/csv', body: 's\nurn:original' })
      : route.fulfill({
          headers: evidence,
          json: { queryType: 'SELECT', vars: ['s'], rows: [[iri('urn:original')]] },
        });
  });
  await page.goto('/ui/query?ds=foaf&branch=dev&saved=lookup');
  const field = page.getByLabel('Saved query parameters').getByRole('textbox');
  await field.fill('one & two');
  await page.getByRole('button', { name: 'Run saved query' }).click();
  await raw(page).click();
  await field.fill('replacement');
  expect(await save(page, 'CSV')).toBe('s\nurn:original');
  expect(requests).toHaveLength(2);
  for (const req of requests) {
    expect(req.postData()).toBe('wanted=one+%26+two');
    expect(req.headers()['sparkles-query-digest']).toBe('definition-seven');
    expect(req.url()).not.toContain('wanted');
    expect(new URL(req.url()).searchParams.get('version')).toBe('7');
  }
  const params = new URL(requests[1].url()).searchParams;
  expect(params.get('at')).toBe('commit:60');
  expect(params.has('send')).toBe(false);
});

test('contradictory branch evidence offers received rows and labels fresh runs', async ({
  page,
}) => {
  await seedQueryTab(page, 'foaf', graphQuery);
  await page.route('**/foaf@dev/sparql?**', (route) =>
    route.fulfill({
      headers: { ...headers, 'Sparkles-Branch': 'another' },
      json: {
        queryType: 'CONSTRUCT',
        quads: [
          [...triple, null],
          [...triple, iri('urn:other')],
        ],
      },
    }),
  );
  await page.goto('/ui/query?ds=foaf&branch=dev');
  await runQueryButton(page).click();
  await raw(page).click();
  await expect(page.getByText(/starts a fresh query/)).toBeVisible();
  await expect(page.getByRole('button', { name: 'N-Quads' })).toHaveCount(0);
  expect(JSON.parse(await save(page, 'Save received JSON')).quads).toEqual([
    [...triple, null],
    [...triple, iri('urn:other')],
  ]);
});

test('added and removed rows label the same IRI at their own commits', async ({ page }) => {
  await seedQueryTab(page, 'foaf', 'SELECT ?s ?o WHERE { ?s <urn:p> ?o }');
  await page.route('**/foaf@dev/sparql?**', (route) => {
    const req = route.request();
    const commit = new URL(req.url()).searchParams.get('at') === 'commit:59' ? 59 : 60;
    const labels = req.postData()?.startsWith('SELECT DISTINCT ?s ?p ?l');
    return route.fulfill({
      headers: { ...headers, 'Sparkles-Commit': String(commit) },
      json: {
        queryType: 'SELECT',
        vars: labels ? ['s', 'p', 'l'] : ['s', 'o'],
        rows: [
          labels
            ? [
                iri('urn:s'),
                iri('http://www.w3.org/2000/01/rdf-schema#label'),
                { type: 'literal', value: commit === 59 ? 'Old name' : 'New name' },
              ]
            : [iri('urn:s'), { type: 'literal', value: String(commit) }],
        ],
        meta: { sentRows: 1, totalRows: 1, commit },
      },
    });
  });
  await page.goto('/ui/query?ds=foaf&branch=dev&from=commit:59&at=commit:60');
  const grid = resultsGrid(page);
  await expect(grid.getByRole('row').filter({ has: gridcell(page, 'added') })).toContainText(
    'New name',
  );
  const removed = grid.getByRole('row').filter({ has: gridcell(page, 'removed') });
  await expect(removed).toContainText('Old name');
  await removed.getByRole('button', { name: 'Old name' }).click();
  await expect(page).toHaveURL(/explore\?ds=foaf&iri=urn%3As&branch=dev&at=commit%3A59/);
});
