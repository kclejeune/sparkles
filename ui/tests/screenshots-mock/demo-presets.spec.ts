// Paired dark and light screenshots of the Load a demo dataset dialog before and after
// loading a preset, used by the use-cases index, workbench guide and UI tour.
import { expect, test } from '@playwright/test';
import { shoot, type ShotTheme } from '../shoot';

test.describe.configure({ mode: 'serial' });

test.use({
  viewport: { width: 1280, height: 860 },
  deviceScaleFactor: 2,
  reducedMotion: 'reduce',
});

test.beforeEach(async ({ page, colorScheme }) => {
  const theme: ShotTheme = colorScheme === 'light' ? 'light' : 'dark';
  await page.addInitScript((t) => {
    localStorage.setItem('sparkles.theme', t);
  }, theme);
});

test.afterEach(async ({ request }) => {
  const { datasets } = await (await request.get('/api/v1/datasets')).json();
  for (const { name } of datasets as { name: string }[])
    if (/^demo-|-demo(-\d+)?$/.test(name)) await request.delete(`/api/v1/datasets/${name}`);
});

test('ui-demo-presets-dialog and loaded starter queries', async ({ page, colorScheme }) => {
  const theme: ShotTheme = colorScheme === 'light' ? 'light' : 'dark';
  await page.goto('/ui/datasets?demo=ops-demo');
  const dialog = page.getByRole('dialog', { name: 'Load a demo dataset' });
  await expect(dialog).toBeVisible({ timeout: 30_000 });
  await expect(dialog.getByRole('radio', { name: /^Service operations/ })).toBeChecked();
  await expect(dialog.getByRole('textbox', { name: 'Name' })).toHaveValue('ops-demo');
  await expect(page.locator('html')).toHaveAttribute('data-theme', theme);

  await shoot(page, 'ui-demo-presets-dialog', { theme });

  await dialog.getByRole('button', { name: 'Load demo data' }).click();
  await expect(
    dialog.getByRole('status').filter({ hasText: /is loaded\. Commit 1 added 71 quads/ }),
  ).toBeVisible({ timeout: 30_000 });
  await expect(dialog.getByRole('link', { name: 'See what is known about Billing' })).toBeVisible();

  await shoot(page, 'ui-demo-presets-loaded', { theme });
});
