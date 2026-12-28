import { test, expect, type Page } from '@playwright/test';

async function navigate(page: Page, href: string) {
  await page.evaluate((href) => {
    const a = document.createElement('a');
    a.href = href;
    document.body.append(a);
    a.click();
    a.remove();
  }, href);
}
test('historical statistics stay pinned across reversed reads and keep live actions separate', async ({
  page,
}) => {
  const gate = Promise.withResolvers<void>();
  await page.route('**/api/v1/datasets/foaf/stats?*', async (route) => {
    const at = new URL(route.request().url()).searchParams.get('at');
    const res = await route.fetch({ url: route.request().url().split('?')[0] });
    const body = await res.json();
    if (at === 'commit:2') await gate.promise;
    await route.fulfill({
      json: {
        ...body,
        at,
        commit: Number(at?.split(':')[1]),
        quads: at === 'commit:2' ? 222 : 333,
      },
    });
  });
  const first = page.waitForRequest('**/api/v1/datasets/foaf/stats?at=commit%3A2');
  await page.goto('/ui/datasets/foaf?at=2');
  await first;
  await navigate(page, '/ui/datasets/foaf?at=3');
  await expect(page.getByText('Historical · commit 3')).toBeVisible();
  gate.resolve();
  await expect(page.getByRole('link', { name: 'Explore', exact: true }).last()).toHaveAttribute(
    'href',
    /at=commit%3A3/,
  );
  await expect(page.getByRole('button', { name: 'Compact', exact: true })).toHaveCount(0);
  await expect(page.getByText('Download graph')).toHaveCount(0);
  await page.getByText('Back to head').click();
  await expect(page.getByRole('heading', { name: 'Storage', exact: true })).toBeVisible();
});
test('a failed readiness refresh marks the last sample stale and identifies latency windows', async ({
  page,
}) => {
  await page.goto('/ui/admin/server');
  const panel = page
    .locator('section')
    .filter({ has: page.getByRole('heading', { name: 'Readiness' }) });
  await expect(panel).toContainText('Checked');
  await expect(page.getByText('Latency window')).toBeVisible();
  await page.route('**/api/v1/server/ready', (r) =>
    r.fulfill({ status: 500, json: { message: 'offline' } }),
  );
  await page.getByRole('button', { name: 'Refresh', exact: true }).first().click();
  await expect(panel).toContainText('Stale · last success');
  await expect(panel).toContainText('Readiness is not available');
});
test('task links survive list eviction and a slow detail cannot replace a new selection', async ({
  page,
}) => {
  const task = {
    id: 'old',
    kind: 'compact',
    dataset: 'foaf',
    state: 'done',
    startedAt: '2026-01-01T00:00:00Z',
  };
  await page.route('**/api/v1/server/tasks', (r) => r.fulfill({ json: [task] }));
  await page.goto('/ui/datasets/foaf');
  await page.getByRole('tab', { name: 'Governance & Operations' }).click();
  const link = page.getByRole('link', { name: 'compact', exact: true });
  await expect(link).toHaveAttribute('href', /foaf\?(?:.*&)?task=old#tasks/);
  const gate = Promise.withResolvers<void>();
  await page.route('**/api/v1/server/tasks/*', async (r) => {
    const id = r.request().url().split('/').pop();
    if (id === 'slow') await gate.promise;
    await r.fulfill({ json: { ...task, id, message: 'response ' + id } });
  });
  const first = page.waitForRequest('**/api/v1/server/tasks/slow');
  await navigate(page, '/ui/datasets/foaf?task=slow#tasks');
  await first;
  await navigate(page, '/ui/datasets/foaf?task=fast#tasks');
  const selected = page.getByRole('region', { name: 'Selected task' });
  await expect(selected).toContainText('response fast');
  gate.resolve();
  await expect(selected).not.toContainText('response slow');
});
test('backup inventory shows reachable repositories independently of failed and delayed ones', async ({
  page,
}) => {
  const gate = Promise.withResolvers<void>();
  await page.route('**/api/v1/server/backups/repositories/dr-source/backups*', async (r) => {
    await gate.promise;
    await r.fulfill({ status: 500, json: { message: 'unavailable' } });
  });
  await page.goto('/ui/admin/backups');
  await expect(page.getByRole('row', { name: /nightly-foaf/ }).first()).toBeVisible();
  gate.resolve();
  await expect(page.locator('.problem').filter({ hasText: 'dr-source' })).toBeVisible();
  await expect(page.getByRole('row', { name: /nightly-foaf/ }).first()).toBeVisible();
});

test('a failed catalog still loads dataset backups without a retry loop', async ({ page }) => {
  let requests = 0;
  await page.route('**/api/v1/server/backups/repositories', (r) => {
    requests++;
    return r.fulfill({ status: 503, json: { message: 'unavailable' } });
  });
  await page.goto('/ui/admin/backups?dataset=foaf');
  await expect(page.getByText('Could not load repositories.')).toBeVisible();
  await expect(page.getByRole('row', { name: /nightly-foaf/ }).first()).toBeVisible();
  expect(requests).toBe(1);
});

test('time statistics accept the same instant in canonical UTC and reject a different one', async ({
  page,
}) => {
  const input = 'time:2026-09-30T16:03:11+02:00';
  await page.route('**/api/v1/datasets/foaf/stats?*', async (route) => {
    const res = await route.fetch({ url: route.request().url().split('?')[0] });
    await route.fulfill({
      json: { ...(await res.json()), commit: 7, at: 'time:2026-09-30T14:03:11.000Z' },
    });
  });
  await page.goto('/ui/datasets/foaf?at=' + encodeURIComponent(input));
  await expect(page.getByText('Historical · commit 7')).toBeVisible();
  await expect(page.getByRole('link', { name: 'Explore', exact: true }).last()).toHaveAttribute(
    'href',
    /at=commit%3A7/,
  );
  await navigate(
    page,
    '/ui/datasets/foaf?at=' + encodeURIComponent('time:2026-09-30T14:03:11.001Z'),
  );
  await expect(page.getByText(/did not confirm the requested revision/)).toBeVisible();
});
