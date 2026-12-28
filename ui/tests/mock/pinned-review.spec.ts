import { test, expect } from '@playwright/test';

test('review pages pin both commits, link removals to the base and reject a moved target', async ({
  page,
}) => {
  const request = {
    id: 'proposal',
    dataset: 'uni',
    vocabulary: 'demo',
    source: 'dev',
    sourceHead: 7,
    target: 'main',
    title: 'Review terms',
    author: 'alice',
    status: 'review',
    state: 'review',
    yourRoles: ['reviewer'],
    approvals: { required: 1, approvedBy: [], changesBy: [] },
    updated: new Date().toISOString(),
  };
  await page.route('**/api/v1/datasets/uni/vocabularies', (r) =>
    r.fulfill({ json: { vocabularies: [] } }),
  );
  await page.route('**/api/v1/datasets/uni/change-requests**', (r) =>
    r.fulfill({
      json: r.request().url().endsWith('/proposal') ? request : { changeRequests: [request] },
    }),
  );
  const pages: string[][] = [];
  let target = 4;
  await page.route('**/api/v1/datasets/uni/diff?**', (r) => {
    const q = new URL(r.request().url()).searchParams;
    if (q.has('limit')) pages.push([q.get('from')!, q.get('to')!]);
    const quads = Array.from({ length: Math.min(205, Number(q.get('limit'))) }, (_, i) => ({
      subject: '<urn:item' + i + '>',
      predicate: '<urn:property>',
      object: '"old"',
      op: '-',
      graph: '<urn:g>',
    }));
    return r.fulfill({
      json: {
        datasetId: 'd',
        from: { commit: { seq: target } },
        to: { commit: { seq: 7 } },
        added: 0,
        removed: 205,
        quads,
      },
    });
  });
  await page.goto('/ui/workbench/change-requests?ds=uni');
  await page.getByRole('button', { name: 'Review terms' }).click();
  const approve = page.getByRole('button', { name: 'Approve', exact: true });
  await expect(approve).toBeDisabled();
  await page.getByRole('button', { name: 'Load more changes' }).click();
  await expect(approve).toBeEnabled();
  await expect(page.getByRole('link', { name: 'Schema of main at commit 4' })).toHaveAttribute(
    'href',
    '/ui/explore?ds=uni&at=commit%3A4&tab=schema',
  );
  await expect(page.getByRole('link', { name: 'Query dev at commit 7' })).toHaveAttribute(
    'href',
    '/ui/query?ds=uni&at=commit%3A7&branch=dev',
  );
  expect(pages).toEqual([
    ['head', 'commit:7'],
    ['commit:4', 'commit:7'],
  ]);
  const filter = page.getByRole('searchbox', { name: 'Filter changed entities and triples' });
  await filter.fill('item204');
  await expect(approve).toBeDisabled();
  const href = await page.getByTitle('Open urn:item204 in Browse').getAttribute('href');
  expect(Object.fromEntries(new URL(href!, page.url()).searchParams)).toEqual({
    ds: 'uni',
    graph: 'urn:g',
    iri: 'urn:item204',
    at: 'commit:4',
  });
  await filter.fill('');
  target = 5;
  await approve.click();
  await expect(page.getByRole('alert')).toContainText('A branch moved');
  await page.route('**/api/v1/datasets/uni/diff?**', (r) =>
    r.fulfill({ status: 410, json: { error: 'Revision expired' } }),
  );
  await page.getByRole('button', { name: 'Refresh diff' }).click();
  await expect(page.getByText(/Could not read branch diff/)).toBeVisible();
  await expect(approve).toBeDisabled();
});

test('a governed merge pins the target and reloads review on head-moved', async ({ page }) => {
  const request = {
    id: 'approved',
    dataset: 'uni',
    vocabulary: 'demo',
    source: 'dev',
    sourceHead: 7,
    target: 'main',
    title: 'Merge terms',
    author: 'alice',
    status: 'review',
    state: 'approved',
    yourRoles: ['approver'],
    approvals: { required: 1, approvedBy: ['bob'], changesBy: [] },
    updated: new Date().toISOString(),
  };
  let target = 4;
  const merges: unknown[] = [];
  await page.route('**/api/v1/datasets/uni/vocabularies', (r) =>
    r.fulfill({ json: { vocabularies: [] } }),
  );
  await page.route('**/api/v1/datasets/uni/change-requests**', (r) => {
    if (r.request().url().endsWith('/merge')) {
      merges.push(r.request().postDataJSON());
      target = 5;
      return r.fulfill({
        status: 409,
        json: { code: 'head-moved', error: 'Release branch advanced' },
      });
    }
    return r.fulfill({
      json: r.request().url().endsWith('/approved') ? request : { changeRequests: [request] },
    });
  });
  await page.route('**/api/v1/datasets/uni/diff?**', (r) =>
    r.fulfill({
      json: {
        datasetId: 'd',
        from: { commit: { seq: target } },
        to: { commit: { seq: 7 } },
        added: 1,
        removed: 1,
        quads: ['-', '+'].map((op) => ({
          subject: '<urn:moved>',
          predicate: '<urn:p>',
          object: '"value"',
          op,
          graph: op === '-' ? '<urn:a>' : '<urn:b>',
        })),
      },
    }),
  );
  await page.goto('/ui/workbench/change-requests?ds=uni');
  await page.getByRole('button', { name: 'Merge terms' }).click();
  const href = await page.getByTitle('Open urn:moved in Browse').getAttribute('href');
  expect(Object.fromEntries(new URL(href!, page.url()).searchParams)).toMatchObject({
    graph: 'urn:b',
    branch: 'dev',
    at: 'commit:7',
  });
  await page.getByRole('button', { name: 'Merge', exact: true }).click();
  await expect(page.getByRole('alert').filter({ hasText: 'A branch moved' })).toBeVisible();
  expect(merges).toEqual([{ expect: { target: 4 } }]);
  await expect(page.getByRole('link', { name: 'Schema of main at commit 5' })).toBeVisible();
});
