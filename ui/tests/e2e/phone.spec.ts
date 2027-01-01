// The pages against the real server at a phone's width (320 CSS pixels): the page never
// scrolls sideways, only the wide content inside it does (tests/mock/phone.spec.ts covers
// every dialog and the pages the mock alone has data for).

import { anonymous, expect, test } from './fixtures';
import { DATASET, EX } from './data';
import { expectNoSidewaysScroll, phone } from '../phone';
import { exploreUrl } from '../helpers/explore';
import { resultsRegion, runQuery } from '../helpers/query';
import { waitForSettled } from '../helpers/shell';

test.use(phone);
test.describe.configure({ timeout: 90_000 });

test('the query page and its result views', async ({ page }) => {
  await page.goto('/ui/query');
  await runQuery(page, `SELECT * WHERE { ?s ?p ?o }`, { select: 'phone' });
  const results = resultsRegion(page);
  await expect(results.getByRole('grid')).toBeVisible();
  await expectNoSidewaysScroll(page, 'the query page');
  for (const view of [/Graph/, /Plan/, /Raw/]) {
    await results.getByRole('tab', { name: view }).click();
    await expectNoSidewaysScroll(page, `the query page's ${view.source} view`);
  }
});

test('the explorer, the datasets, the server and the tokens', async ({ page }) => {
  for (const url of [
    exploreUrl(DATASET, `${EX}ada`),
    `/ui/explore?ds=${DATASET}&tab=schema`,
    '/ui/datasets',
    `/ui/datasets/${DATASET}`,
    '/ui/admin/backups',
    '/ui/admin/server',
    '/ui/admin/tokens',
  ]) {
    await page.goto(url);
    await waitForSettled(page);
    await expectNoSidewaysScroll(page, url);
  }
  await page.goto(`/ui/datasets/${DATASET}?tab=schema`);
  await page.getByRole('button', { name: 'ShEx', exact: true }).click();
  await expect(page.getByRole('textbox', { name: 'ShEx schema' })).toBeVisible();
  await expectNoSidewaysScroll(page, 'the ShEx tab');
});

anonymous('the sign-in page', async ({ page }) => {
  await page.goto('/ui/login');
  await expect(page.getByRole('button', { name: /Sign in/ }).first()).toBeVisible();
  await expectNoSidewaysScroll(page, 'the sign-in page');
});
