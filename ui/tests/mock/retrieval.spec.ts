import { expect, test } from '@playwright/test';

test('hybrid comparison keeps scope, exposes actual component ranks and misses, and restores the private vector', async ({
  page,
}) => {
  const runs: { query: string; at: string | null; graph: string | null }[] = [];
  await page.route('**/foaf/sparql*', async (route) => {
    const query = route.request().postData() ?? '';
    if (!query.includes('hybridSearch')) return route.continue();
    const params = new URL(route.request().url()).searchParams;
    runs.push({ query, at: params.get('at'), graph: params.get('default-graph-uri') });
    const exact = query.includes('exact:true');
    const lit = (value: string) => ({ type: 'literal', value });
    await route.fulfill({
      json: {
        queryType: 'SELECT',
        vars: ['s', 'score', 'textRank', 'vectorRank'],
        rows: ['common', exact ? 'miss' : 'extra'].map((value) => [
          { type: 'uri', value: 'urn:' + value },
          lit('0.25'),
          lit('7'),
          null,
        ]),
        meta: {
          datasetId: 'index1',
          commit: 4,
          graphScope: 'g',
          sentRows: 2,
          totalRows: 2,
          timing: { totalMs: 3 },
          plan: { operator: 'HybridSearch', counters: { vectorMethod: exact ? 'exact' : 'hnsw' } },
        },
      },
    });
  });
  await page.goto('/ui/similar?ds=foaf&index=embedding&at=commit:4&graph=urn:g');
  const form = page.getByRole('region', { name: 'Query' });
  await form.getByLabel('Retrieval').selectOption('hybrid');
  await form.getByLabel('Search text').fill('brown fox');
  await form.getByRole('radio', { name: 'Vector', exact: true }).click();
  const vector = '[0,1,0,1,0,1,0,1]';
  await form.getByLabel(/^Vector/).fill(vector);
  await form.getByText('Compare exact and approximate').click();
  const result = page.getByRole('region', { name: 'Similar results' });
  await expect(result).toContainText('Fused ranking');
  await expect(result).toContainText('Candidate · hnsw');
  await expect(result).not.toContainText('Approximation was not confirmed');
  await expect(result).toContainText('Overlap 1 of 2 · Misses 1');
  await expect(result).toContainText('<urn:miss>');
  await expect(result).toContainText('7 / —');
  await expect(result).toContainText('relative');
  expect(runs.map((r) => [r.at, r.graph])).toEqual([
    ['commit:4', 'urn:g'],
    ['commit:4', 'urn:g'],
  ]);
  expect(runs[1].query.replace(' "exact:true"', '')).toBe(runs[0].query);
  const url = new URL(page.url());
  expect(url.searchParams.get('vector')).toBeTruthy();
  expect(decodeURIComponent(url.href)).not.toContain(vector);
  await page.reload();
  await expect(form.getByLabel(/^Vector/)).toHaveValue(vector);
  await form.getByRole('button', { name: 'Search', exact: true }).click();
  await result.getByText('Open in query editor').click();
  await expect(page.locator('.cm-content')).toContainText('FROM <urn:g>');
  await expect(page.locator('.cm-content')).toContainText('spk:hybridSearch');
});
test('switching from delayed text to recall drops the stale ranking and preserves the scoped request', async ({
  page,
}) => {
  const gate = Promise.withResolvers<void>();
  const started = Promise.withResolvers<void>();
  await page.route('**/org/sparql*', async (r) => {
    if (!r.request().postData()?.includes('text:query')) return r.continue();
    started.resolve();
    await gate.promise;
    await r.fulfill({ status: 500, json: { message: 'stale text error' } }).catch(() => {});
  });
  await page.goto('/ui/similar?ds=org&mode=text&graph=urn:g&at=commit:1');
  const form = page.getByRole('region', { name: 'Query' });
  await form.getByLabel('Search text').fill('payments');
  await form.getByRole('button', { name: 'Search', exact: true }).click();
  await started.promise;
  await form.getByLabel('Retrieval').selectOption('recall');
  const sent = page.waitForRequest('**/api/v1/datasets/org/memory/recall');
  await form.getByRole('button', { name: 'Search', exact: true }).click();
  expect((await sent).postDataJSON()).toMatchObject({
    query: 'payments',
    graphs: ['urn:g'],
    at: 'commit:1',
  });
  gate.resolve();
  await expect(page.getByRole('region', { name: 'Similar results' })).toContainText('entities');
  await expect(page.getByText('stale text error')).toHaveCount(0);
});

test('the mock fuses actual text and vector hits and explains a metric fallback', async ({
  page,
}) => {
  await page.goto('/ui/similar?ds=foaf&index=embedding&mode=hybrid&q=Ada');
  const form = page.getByRole('region', { name: 'Query' });
  await form.getByRole('radio', { name: 'Vector', exact: true }).click();
  await form.getByLabel(/^Vector/).fill('[1,0,1,0,1,0,1,0]');
  await form.getByRole('radio', { name: 'euclidean' }).click();
  await form.getByText('Compare exact and approximate').click();
  const result = page.getByRole('region', { name: 'Similar results' });
  await expect(result).toContainText('Overlap 10 of 10 · Misses 0');
  await expect(result).toContainText("the query's metric is not the index's");
  await expect(result).toContainText('Approximation was not confirmed');
  await expect(
    result
      .locator('td.vec')
      .filter({ hasText: /^1 \/ / })
      .first(),
  ).toBeVisible();
});
