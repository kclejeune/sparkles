// The Network and Registries sections of the server page against the mock
// (mock/network.mjs): the offline switch, a registry behind a mirror, a locked endpoint, a
// registry of the operator's own, and the layout at a phone's width.

import { expect, test } from '@playwright/test';
import { expectNoSidewaysScroll } from '../phone';

const KINDS = ['outbound', 'registries'].map((kind) => `/api/v1/server/settings/${kind}`);

test.beforeEach(async ({ request }) => {
  for (const url of KINDS) expect((await request.delete(url)).ok()).toBe(true);
});
test.afterAll(async ({ request }) => {
  for (const url of KINDS) await request.delete(url);
});

test('the offline switch and the registries change in place', async ({ page }) => {
  await page.goto('/ui/admin/server');
  const network = page.getByTestId('network-section');
  const offline = network.getByRole('checkbox', { name: 'Offline mode' });
  await offline.check();
  await expect(network.getByText('offline', { exact: true })).toBeVisible();
  await offline.uncheck();
  await expect(network.getByText('online', { exact: true })).toBeVisible();

  const section = page.getByTestId('registries-section');
  const lov = section.locator('[data-registry=lov]');
  await lov.getByRole('button', { name: /^Change the endpoint/ }).click();
  await lov.getByLabel(/^Endpoint of/).fill('https://mirror.example.org/lov');
  await lov.getByRole('button', { name: 'Save' }).click();
  await expect(lov.getByText('mirror', { exact: true })).toBeVisible();

  // the server's configuration locks this one
  const locked = section.locator('[data-registry=bioregistry]');
  await expect(locked.getByRole('button', { name: /^Change the endpoint/ })).toBeDisabled();

  await section.getByRole('button', { name: 'Add registry' }).click();
  const form = section.getByRole('form', { name: 'Add a registry' });
  await form.getByRole('textbox', { name: 'Name' }).fill('portal');
  await form.getByRole('textbox', { name: 'Endpoint' }).fill('https://data.example.org');
  await form.getByRole('button', { name: /^Add/ }).click();
  const mine = section.locator('[data-registry=portal]');
  await mine.getByRole('button', { name: 'Remove registry portal' }).click();
  await page
    .getByRole('dialog')
    .getByRole('button', { name: /remove|confirm/i })
    .click();
  await expect(mine).toHaveCount(0);
});

test('the sections fit a phone', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto('/ui/admin/server');
  await expect(page.getByTestId('registries-section').locator('[data-registry=lov]')).toBeVisible();
  await expectNoSidewaysScroll(page, 'the network and registries sections');
});
