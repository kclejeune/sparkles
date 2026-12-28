import { test, expect } from '@playwright/test';
import { drawnGraph } from '../helpers/explore';

test('a saved named-graph address restores its scope through text, schema and Describe', async ({
  page,
  request,
}) => {
  const created = await request.post('/api/v1/datasets/foaf/branches', {
    data: { name: 'retraced' },
  });
  expect(created.ok()).toBe(true);
  for (const value of [1, 2])
    expect(
      (
        await request.post('/foaf@retraced/update', {
          headers: { 'Content-Type': 'application/sparql-update' },
          data: 'INSERT DATA { GRAPH <urn:demo> { <urn:test> <urn:value> ' + value + ' } }',
        })
      ).ok(),
    ).toBe(true);
  const branch = await (await request.get('/api/v1/datasets/foaf/branches/retraced')).json();
  const scope = {
    ds: 'foaf',
    branch: 'retraced',
    graph: 'urn:demo',
    at: 'commit:' + (branch.head - 1),
  };
  const params = new URLSearchParams({ ...scope, iri: 'urn:test' });
  const reads: URL[] = [];
  page.on('request', (r) => {
    const url = new URL(r.url());
    if (
      decodeURIComponent(url.pathname) === '/foaf@retraced/sparql' &&
      r.postData()?.includes('?p ?o')
    )
      reads.push(url);
  });
  await page.goto('/ui/explore?' + params);
  await page.getByRole('tab', { name: 'Text search' }).click();
  await expect(page).toHaveURL(/tab=search/);
  await page.reload();
  for (const [key, value] of Object.entries(scope))
    expect(new URL(page.url()).searchParams.get(key)).toBe(value);
  await page.getByRole('tab', { name: 'Schema', exact: true }).click();
  await expect(page).toHaveURL(/tab=schema/);
  await page.getByRole('tab', { name: 'Graph', exact: true }).click();
  await expect.poll(() => new URL(page.url()).searchParams.has('tab')).toBe(false);
  await expect
    .poll(() =>
      reads.some(
        (u) =>
          u.searchParams.get('default-graph-uri') === scope.graph &&
          u.searchParams.get('at') === scope.at,
      ),
    )
    .toBe(true);
  await page.getByRole('button', { name: 'Describe', exact: true }).click();
  await expect(page.locator('.cm-content')).toContainText('DESCRIBE <urn:test> FROM <urn:demo>');
  for (const [key, value] of Object.entries(scope))
    expect(new URL(page.url()).searchParams.get(key)).toBe(value);
});

test('server dump and graph download use separate actions', async ({ page }) => {
  await page.goto('/ui/datasets/foaf');
  await expect(page.getByRole('button', { name: 'Server dump' })).toHaveAttribute(
    'title',
    /server's backup directory/,
  );
  const link = page.getByRole('link', { name: 'Download default graph' });
  await expect(link).toHaveAttribute('href', '/foaf/data?default');
  await expect(link).toHaveAttribute('download', '');
});

test('a schema failure waits for an explicit reload in the same scope', async ({ page }) => {
  let calls = 0;
  await page.route('**/api/v1/datasets/foaf/schema?**', (route) =>
    route.fulfill({ status: 503, json: { error: 'offline ' + ++calls } }),
  );
  await page.goto('/ui/explore?ds=foaf&tab=schema');
  await expect(page.getByText('Could not load the schema.')).toBeVisible();
  await page.getByRole('tab', { name: 'Text search' }).click();
  await page.getByRole('tab', { name: 'Schema', exact: true }).click();
  await expect(page.getByText(/offline 1/)).toBeVisible();
  expect(calls).toBe(1);
  await page.getByRole('button', { name: 'Reload schema' }).click();
  await expect(page.getByText(/offline 2/)).toBeVisible();
  expect(calls).toBe(2);
});

test('a text hit supersedes the earlier schema and graph changes reload focused properties', async ({
  page,
}) => {
  let release!: () => void;
  const pending = new Promise<void>((resolve) => (release = resolve));
  const graphs: string[] = [];
  await page.route('**/api/v1/datasets/foaf/schema?**', async (route) => {
    const graph = new URL(route.request().url()).searchParams.get('graph')!;
    graphs.push(graph);
    if (graphs.length === 1) {
      await pending;
      return route.fulfill({ status: 503, json: { error: 'stale schema' } });
    }
    return route.continue();
  });
  let releaseDetails!: () => void;
  const detailsPending = new Promise<void>((resolve) => (releaseDetails = resolve));
  await page.route('**/foaf/sparql**', async (route) => {
    const query = route.request().postData() || '';
    const uri = (value: string) => ({ type: 'uri', value });
    const graph = new URL(route.request().url()).searchParams.get('default-graph-uri');
    if (query.includes('SELECT ?p ?o (SAMPLE') && query.includes('<urn:hit>')) {
      const label = graph ? 'Named neighbour' : 'Default neighbour';
      return route.fulfill({
        json: {
          queryType: 'SELECT',
          vars: ['p', 'o', 'label'],
          rows: [
            [
              uri('urn:edge'),
              uri(graph ? 'urn:named' : 'urn:default'),
              { type: 'literal', value: label },
            ],
          ],
        },
      });
    }
    const properties = query.includes('SELECT ?p ?o WHERE { <urn:hit>');
    if (properties && !graph) await detailsPending;
    const row = query.includes('text:query')
      ? { s: uri('urn:hit'), graph: uri('urn:source') }
      : properties
        ? {
            p: uri('urn:prop'),
            o: { type: 'literal', value: graph ? 'named value' : 'default value' },
          }
        : null;
    if (!row) return route.continue();
    return route.fulfill({
      json: { queryType: 'SELECT', vars: Object.keys(row), rows: [Object.values(row)] },
    });
  });
  try {
    await page.goto('/ui/explore?ds=foaf&tab=schema');
    await expect.poll(() => graphs).toEqual(['default']);
    await page.getByRole('tab', { name: 'Text search' }).click();
    await page.getByRole('checkbox', { name: 'named graphs' }).check();
    await page.getByRole('textbox', { name: 'Full-text query' }).fill('hit');
    await page.getByTitle('Open urn:hit in the graph').click();
    const labels = async () => (await drawnGraph(page)).nodes.map(([label]) => label);
    await expect.poll(labels).toContain('Named neighbour');
    await expect(page.getByText('named value', { exact: false }).first()).toBeVisible();
    await page.getByRole('tab', { name: 'Schema', exact: true }).click();
    await expect.poll(() => graphs).toEqual(['default', 'urn:source']);
    release();
    await expect(page.getByText('Loading schema…')).toHaveCount(0);
    await expect(page.getByText(/stale schema/)).toHaveCount(0);
    await page.getByRole('combobox', { name: 'Graph', exact: true }).selectOption('default');
    await page.getByRole('tab', { name: 'Graph', exact: true }).click();
    // The new neighbour proves the graph has replaced its node objects.
    await expect.poll(labels).toContain('Default neighbour');
    await expect(page.getByText('Loading properties…')).toBeVisible();
    releaseDetails();
    await expect(page.getByText('default value', { exact: false }).first()).toBeVisible();
  } finally {
    release();
    releaseDetails();
  }
});

test('switching branches starts a new schema read before the old branch replies', async ({
  page,
}) => {
  let release!: () => void;
  const pending = new Promise<void>((resolve) => (release = resolve));
  const reads: string[] = [];
  await page.route('**/api/v1/datasets/*/schema', async (route) => {
    const target = new URL(route.request().url()).searchParams.get('branch') ?? 'main';
    reads.push(target);
    if (target === 'main') await pending;
    return route.fulfill({ status: 503, json: { error: 'offline for ' + target } });
  });
  try {
    await page.goto('/ui/explore?ds=foaf&tab=schema');
    await expect.poll(() => reads).toEqual(['main']);
    // Navigate within the same SvelteKit page, keeping the old request in flight.
    await page.evaluate(() => {
      const link = document.createElement('a');
      link.href = '/ui/explore?ds=foaf&tab=schema&branch=next';
      document.body.append(link);
      link.click();
      link.remove();
    });
    await expect.poll(() => reads).toEqual(['main', 'next']);
    release();
    await expect(page.getByText('offline for next')).toBeVisible();
  } finally {
    release();
  }
});
