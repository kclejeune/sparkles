import { test, expect } from '@playwright/test';

test('a saved named-graph address restores its scope through text, schema and Describe', async ({
  page,
  request,
}) => {
  const created = await request.post('/$/branches/foaf', { data: { name: 'retraced' } });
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
  const branch = await (await request.get('/$/branches/foaf/retraced')).json();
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
