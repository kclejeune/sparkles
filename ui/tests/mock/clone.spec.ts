// The Clone dialog against the mock: a full persistent clone with hard links, and a
// partial in-memory clone of one graph. The task list, the banner and the clone's own
// page say how each copy was made.

import { expect, test, type Page } from '@playwright/test';
import { pageAction } from '../page-actions';

// the first page load compiles the UI in vite dev
test.describe.configure({ timeout: 90_000 });

async function openClone(page: Page, source: string) {
  await page.goto(`/ui/datasets/${source}`);
  await pageAction(page, 'Clone');
  return page.getByRole('dialog');
}

test('a full clone shares the index files by hard links', async ({ page }) => {
  const dialog = await openClone(page, 'foaf');
  await dialog.getByLabel('New name').fill('foaf-linked');
  await expect(dialog.getByLabel('Persistent')).toBeChecked();
  // the graphs and the index files are behind a disclosure, at their defaults
  await expect(dialog.getByLabel('All graphs')).toBeHidden();
  await dialog.getByText('Graphs and index files').click();
  await expect(dialog.getByLabel('All graphs')).toBeChecked();
  await expect(dialog.getByLabel('Index files')).toHaveValue('auto');
  await dialog.getByLabel('Index files').selectOption('link');
  await dialog.getByRole('button', { name: 'Clone', exact: true }).click();
  await expect(dialog).toBeHidden();

  const banner = page.locator('.cloned');
  await expect(banner).toContainText('Cloned into /foaf-linked', { timeout: 15_000 });
  await expect(banner).toContainText('The clone hard-linked the source’s index files.');

  await page.getByRole('tab', { name: 'Governance & Operations' }).click();
  await expect(page.getByRole('listitem').filter({ hasText: 'into /foaf-linked' })).toContainText(
    '(hard-linked the source’s index files)',
  );

  await banner.getByRole('link', { name: 'Open' }).click();
  await expect(page.locator('.origin')).toContainText('cloned from /foaf');
  await expect(page.locator('.origin')).toContainText('index by link');
});

test('a partial in-memory clone copies the chosen graph and rebuilds', async ({ page }) => {
  const dialog = await openClone(page, 'foaf');
  await dialog.getByLabel('New name').fill('foaf-provenance');
  await dialog.getByLabel('In memory').check();
  await dialog.getByText('Graphs and index files').click();
  // an in-memory clone has no index files to share
  await expect(dialog.getByLabel('Index files')).toBeHidden();
  await dialog.getByLabel('Only some').check();
  await expect(dialog).toContainText('Choose at least one graph.');
  await expect(dialog.getByRole('button', { name: 'Clone', exact: true })).toBeDisabled();
  await dialog
    .getByRole('group', { name: 'Graphs to copy' })
    .getByLabel('http://example.org/graph/provenance')
    .check();
  await dialog.getByRole('button', { name: 'Clone', exact: true }).click();
  await expect(dialog).toBeHidden();

  const banner = page.locator('.cloned');
  await expect(banner).toContainText('Cloned into /foaf-provenance', { timeout: 15_000 });
  await expect(banner).toContainText('rebuilt the index: some graphs are left out');

  await banner.getByRole('link', { name: 'Open' }).click();
  await expect(page.locator('.origin')).toContainText('only http://example.org/graph/provenance');
  await expect(page.locator('.origin')).toContainText('index rebuilt');
});

test('a partial clone with no graphs says so while its group is closed', async ({ page }) => {
  const dialog = await openClone(page, 'foaf');
  const group = dialog.getByText('Graphs and index files');
  await group.click();
  await dialog.getByLabel('Only some').check();
  await expect(dialog).toContainText('Choose at least one graph.');
  await group.click();
  await expect(dialog.getByLabel('Only some')).toBeHidden();
  await expect(dialog.locator('summary')).toContainText('choose at least one graph');
  await expect(dialog.getByRole('button', { name: 'Clone', exact: true })).toBeDisabled();
  await group.click();
  await dialog.getByLabel('All graphs').check();
  await expect(dialog.locator('summary')).not.toContainText('choose at least one graph');
  await expect(dialog.getByRole('button', { name: 'Clone', exact: true })).toBeEnabled();
});

test('a clone copies the job records on request and counts them', async ({ page }) => {
  const dialog = await openClone(page, 'foaf');
  await dialog.getByLabel('New name').fill('foaf-jobs');
  const jobs = dialog.getByLabel('Copy job records');
  await expect(jobs).not.toBeChecked();
  await expect(dialog).toContainText('Unfinished work waits paused in the clone');
  await jobs.check();
  // the records match only a whole copy, and the choice does not come back with it
  await dialog.getByText('Graphs and index files').click();
  await dialog.getByLabel('Only some').check();
  await expect(jobs).toBeDisabled();
  await expect(jobs).not.toBeChecked();
  await dialog.getByLabel('All graphs').check();
  await expect(jobs).toBeEnabled();
  await expect(jobs).not.toBeChecked();
  await jobs.check();

  const request = page.waitForRequest((r) => r.url().endsWith('/api/v1/datasets/foaf/clone'));
  await dialog.getByRole('button', { name: 'Clone', exact: true }).click();
  expect((await request).postDataJSON()).toEqual({
    name: 'foaf-jobs',
    inferences: 'copy',
    jobs: 'copy',
  });
  await expect(page.locator('.cloned')).toContainText(
    'copied 3 job runs (2 paused), 1 delivery and 1 recurring job',
    { timeout: 15_000 },
  );
});

test('the job records choice ends with the inferences, the grant and the caller', async ({
  page,
}) => {
  const caller = (name: string, level: string) => ({
    authEnabled: true,
    principal: { kind: 'user', name },
    method: 'basic',
    server: [],
    datasets: { foaf: level },
    canMintTokens: false,
    logout: false,
  });
  let who: ReturnType<typeof caller> | null = caller('alice', 'admin');
  await page.route('**/api/v1/auth/me', (route) =>
    who ? route.fulfill({ json: who }) : route.fulfill({ status: 500, body: 'no answer' }),
  );
  // no dataset of the mock has a reasoning run, so give the source one
  await page.route('**/api/v1/datasets', async (route) => {
    const response = await route.fetch();
    const body = await response.json();
    const reasoning = { profile: 'rdfs', inferred: 1, at: '2026-01-01T00:00:00Z', stale: false };
    body.datasets.find((d: { name: string }) => d.name === 'foaf').reasoning = reasoning;
    await route.fulfill({ response, json: body });
  });
  // every submission is refused, which asks who the caller is again
  const bodies: Record<string, unknown>[] = [];
  await page.route('**/api/v1/datasets/foaf/clone', (route) => {
    bodies.push(route.request().postDataJSON());
    return route.fulfill({ status: 401, json: { error: 'sign in' } });
  });
  const dialog = await openClone(page, 'foaf');
  const jobs = dialog.getByLabel('Copy job records');
  const submit = async () => {
    const checked = page.waitForResponse('**/api/v1/auth/me');
    await dialog.getByRole('button', { name: 'Clone', exact: true }).click();
    await checked;
  };

  await jobs.check();
  await dialog.getByLabel('Include inferences').uncheck();
  await expect(jobs).toBeDisabled();
  await dialog.getByLabel('Include inferences').check();
  await expect(jobs).toBeEnabled();
  await expect(jobs).not.toBeChecked();

  for (const lost of [caller('alice', 'write'), null]) {
    await jobs.check();
    who = lost;
    await submit();
    expect(bodies.at(-1)).toHaveProperty('jobs', 'copy');
    await expect(jobs).toBeHidden();
    who = caller('alice', 'admin');
    await submit();
    expect(bodies.at(-1)).not.toHaveProperty('jobs');
    await expect(jobs).toBeVisible();
    await expect(jobs).not.toBeChecked();
  }

  // another administrator makes the choice again
  await jobs.check();
  who = caller('bob', 'admin');
  await submit();
  await expect(jobs).not.toBeChecked();
});

test('the job records choice ends as soon as the caller is read again', async ({ page }) => {
  // the caller stays the same administrator, and only the answer is held back
  let held: PromiseWithResolvers<void> | null = null;
  await page.route('**/api/v1/auth/me', async (route) => {
    await held?.promise;
    await route.fulfill({
      json: {
        authEnabled: true,
        principal: { kind: 'user', name: 'alice' },
        method: 'basic',
        server: [],
        datasets: { foaf: 'admin' },
        canMintTokens: false,
        logout: false,
      },
    });
  });
  const bodies: Record<string, unknown>[] = [];
  await page.route('**/api/v1/datasets/foaf/clone', (route) => {
    bodies.push(route.request().postDataJSON());
    return route.fulfill({ status: 401, json: { error: 'sign in' } });
  });
  const dialog = await openClone(page, 'foaf');
  const jobs = dialog.getByLabel('Copy job records');
  const clone = dialog.getByRole('button', { name: 'Clone', exact: true });
  await jobs.check();

  held = Promise.withResolvers<void>();
  const asked = page.waitForRequest('**/api/v1/auth/me');
  await clone.click();
  await asked;
  await expect(jobs).toBeHidden();
  // a submission before the answer leaves the job records out
  await clone.click();
  await expect.poll(() => bodies.length).toBe(2);
  expect(bodies[0]).toHaveProperty('jobs', 'copy');
  expect(bodies[1]).not.toHaveProperty('jobs');
  await expect(jobs).toBeHidden();

  held.resolve();
  await expect(jobs).toBeVisible();
  await expect(jobs).toBeEnabled();
  await expect(jobs).not.toBeChecked();
});
