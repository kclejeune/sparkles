// Shared Playwright locators and page actions for dataset panels, branches, merges,
// backups, notifications, shape-driven forms, and write-time validation.

import { expect, type Page } from '@playwright/test';

/** Locates a `section.panel` on a dataset page by its heading text. */
export const datasetPanel = (
  page: Page,
  heading: string,
  options: { exact?: boolean } = { exact: true },
) =>
  page.locator('section.panel', {
    has: page.getByRole('heading', {
      name: heading,
      ...(options.exact !== undefined ? { exact: options.exact } : {}),
    }),
  });

export const branchesPanel = (page: Page) => page.getByRole('region', { name: 'Branches' });

/** Locates a branch row in the Branches panel by exact branch name in the first cell. */
export const branchRow = (page: Page, name: string) =>
  branchesPanel(page)
    .getByRole('row')
    .filter({ has: page.getByRole('cell').first().getByText(name, { exact: true }) });

export const historyPanel = (page: Page) => datasetPanel(page, 'History');
export const spatialIndexPanel = (page: Page) =>
  datasetPanel(page, 'Spatial index', { exact: false });
export const writeValidationPanel = (page: Page) => datasetPanel(page, 'Write-time validation');
export const qualityCard = (page: Page) => page.getByRole('region', { name: 'Quality' });
export const validationResultsTable = (page: Page) =>
  page.getByRole('table', { name: 'Validation results' });

export const mergeConflictsRegion = (page: Page) => page.getByRole('region', { name: 'Conflicts' });
export const mergeChangesRegion = (page: Page) => page.getByRole('region', { name: 'Changes' });
export const mergeSummaryRegion = (page: Page) => page.getByRole('region', { name: 'Summary' });

export const backupsPanel = (page: Page) => page.getByRole('region', { name: 'Backups' });

/** Opens the Backups repositories tab and launches the Add repository dialog. */
export async function openAddRepositoryDialog(page: Page) {
  await page.goto('/ui/admin/backups?tab=repositories');
  await page.getByRole('button', { name: 'Add repository' }).click();
  return page.getByRole('dialog', { name: 'Add repository' });
}

/** Starts a manual backup of `dataset` from its dataset page and returns the Backups panel. */
export async function startDatasetBackup(
  page: Page,
  dataset: string,
  fields: { repository: string; name: string; note?: string },
) {
  await page.goto(`/ui/datasets/${dataset}?tab=ops`);
  const panel = backupsPanel(page);
  await panel.getByRole('button', { name: 'Back up now' }).click();
  const dialog = page.getByRole('dialog', { name: `Back up ${dataset}` });
  await dialog.getByRole('combobox', { name: 'Repository' }).selectOption(fields.repository);
  await dialog.getByRole('textbox', { name: 'Name' }).fill(fields.name);
  if (fields.note !== undefined) {
    await dialog.getByRole('textbox', { name: 'Note' }).fill(fields.note);
  }
  await dialog.getByRole('button', { name: 'Back up' }).click();
  return panel;
}

/** Returns the shared locators for the Server page's Notifications section. */
export function notificationsLocators(page: Page) {
  const section = page.getByTestId('notifications-section');
  const channels = section.getByRole('table', { name: 'Notification channels' });
  const routes = section.getByRole('table', { name: 'Notification routes' });
  const panel = page.getByTestId('settings-notification-configuration');
  const deliveries = page.getByTestId('notification-deliveries');
  const recentDeliveries = deliveries.getByRole('table', { name: 'Recent deliveries' });
  return {
    section,
    channels,
    routes,
    panel,
    deliveries,
    recentDeliveries,
    row: (field: string) => panel.locator(`[data-field="${field}"]`),
  };
}

export type OpenEntityFormOptions = {
  branch?: string;
  heading?: RegExp;
  encode?: 'params' | 'component';
};

/** Opens the shape-driven edit form for `iri` on `dataset` and returns the form region. */
export async function openEntityForm(
  page: Page,
  dataset: string,
  iri: string,
  options: OpenEntityFormOptions = {},
) {
  const { branch, heading = /^Edit /, encode = 'params' } = options;
  const query =
    encode === 'component'
      ? `iri=${encodeURIComponent(iri)}${branch ? `&branch=${encodeURIComponent(branch)}` : ''}`
      : (() => {
          const q = new URLSearchParams({ iri });
          if (branch) q.set('branch', branch);
          return q.toString();
        })();
  await page.goto(`/ui/datasets/${dataset}/edit?${query}`);
  return page.getByRole('region', { name: heading });
}

/** Opens the form and waits until the first field row (`.ff`) is visible. */
export async function openEntityFormReady(
  page: Page,
  dataset: string,
  iri: string,
  options: OpenEntityFormOptions & { timeout?: number } = {},
) {
  const form = await openEntityForm(page, dataset, iri, options);
  await expect(form.locator('.ff').first()).toBeVisible({ timeout: options.timeout ?? 30_000 });
  return form;
}
