// The Backups area against the stateful mock (mock/backups.mjs). The tests share the
// mock's state and run in order; each uses names of its own.

import { expect, test } from '@playwright/test';
import { openAddRepositoryDialog, startDatasetBackup } from '../helpers/datasets';

test('the backup table spans repositories and shows lineage, verify results and the manifest', async ({
  page,
}) => {
  await page.goto('/ui/admin/backups');
  await expect(page.getByText('minio-lab is unreachable')).toBeVisible();

  const older = page.getByRole('row', { name: /foaf-before-reload/ });
  await expect(older.getByText('other lineage')).toBeVisible();
  await expect(page.getByRole('row', { name: /nightly-wiki-/ }).first()).toContainText(
    'not on this server',
  );
  await expect(page.getByRole('row', { name: /before the schema change/ })).toContainText('ok');

  await page.getByRole('combobox', { name: 'Repository' }).selectOption('dr-source');
  await expect(page.getByRole('row', { name: /nightly-foaf/ })).toHaveCount(0);
  await page.getByRole('combobox', { name: 'Repository' }).selectOption('');

  await older.getByRole('button', { name: 'foaf-before-reload', exact: true }).click();
  const drawer = page.getByRole('dialog', { name: 'foaf-before-reload' });
  await expect(drawer).toContainText('before the September reload');
  await expect(drawer.getByRole('row', { name: /gen-0001\/vocab\.dat/ })).toBeVisible();
  await drawer.getByRole('button', { name: 'Close' }).click();
  await expect(drawer).toBeHidden();
});

test('adding a repository tests the connection; a failed one can be removed again', async ({
  page,
}) => {
  let dialog = await openAddRepositoryDialog(page);
  await dialog.getByRole('textbox', { name: 'Name' }).fill('e2e-offline');
  await dialog.getByRole('textbox', { name: 'Path' }).fill('/mnt/offline/e2e');
  await dialog.getByRole('button', { name: 'Add and test' }).click();

  dialog = page.getByRole('dialog', { name: 'Added e2e-offline' });
  await expect(dialog).toContainText('Connection failed');
  await expect(dialog).toContainText('No such file or directory');
  await dialog.getByRole('button', { name: 'Remove it' }).click();
  // back to the form, with the settings kept
  await expect(page.getByRole('dialog', { name: 'Add repository' })).toBeVisible();
  await page.getByRole('textbox', { name: 'Name' }).fill('e2e-nas');
  await page.getByRole('textbox', { name: 'Path' }).fill('/srv/e2e');
  await page.getByRole('button', { name: 'Add and test' }).click();

  dialog = page.getByRole('dialog', { name: 'Added e2e-nas' });
  await expect(dialog).toContainText('Connection works');
  await expect(dialog).toContainText('conditional writes');
  await dialog.getByRole('button', { name: 'Done' }).click();
  await expect(page.getByRole('article', { name: 'e2e-nas' })).toContainText('/srv/e2e');
  await expect(page.getByRole('article', { name: 'e2e-offline' })).toHaveCount(0);
});

test('S3 repositories added here name a credential source the operator defined', async ({
  page,
}) => {
  const dialog = await openAddRepositoryDialog(page);
  await dialog.getByRole('radio', { name: 'S3' }).check();
  await expect(dialog.getByRole('radio', { name: 'GCS' })).toHaveCount(0);
  await dialog.getByRole('textbox', { name: 'Name' }).fill('e2e-s3');
  await dialog.getByRole('textbox', { name: 'Bucket' }).fill('e2e-bucket');
  const add = dialog.getByRole('button', { name: 'Add and test' });
  await expect(add).toBeDisabled();
  await dialog.getByRole('textbox', { name: 'Credential source' }).fill('nope');
  await add.click();
  await expect(dialog).toContainText('no credential source "nope"');
  await dialog.getByRole('textbox', { name: 'Credential source' }).fill('minio');
  await add.click();
  const added = page.getByRole('dialog', { name: 'Added e2e-s3' });
  await expect(added).toBeVisible();
  await added.getByRole('button', { name: 'Done' }).click();
  await expect(page.getByRole('article', { name: 'e2e-s3' })).toContainText('credentials minio');
});

test('a backup made on the dataset page restores into a new dataset', async ({ page }) => {
  const panel = await startDatasetBackup(page, 'foaf', {
    repository: 'local',
    name: 'e2e-backup-1',
    note: 'made by the e2e test',
  });

  const row = panel.getByRole('row', { name: /e2e-backup-1/ });
  await expect(row).toBeVisible({ timeout: 15_000 });
  await row.getByRole('button', { name: 'Restore…' }).click();

  const restore = page.getByRole('dialog', { name: 'Restore foaf' });
  await expect(restore).toContainText('e2e-backup-1');
  await restore.getByRole('textbox', { name: 'Name' }).fill('foaf-e2e-copy');
  // the collapsed id and check settings name what this restore does
  await expect(restore.locator('summary')).toContainText('automatic, a new id');
  // while the request is pending the form is locked to what was sent
  let release!: () => void;
  const held = new Promise<void>((r) => (release = r));
  await page.route('**/restore', async (route) => {
    await held;
    await route.fallback();
  });
  await restore.getByRole('button', { name: 'Restore', exact: true }).click();
  await expect(restore.getByRole('textbox', { name: 'Name' })).toBeDisabled();
  await expect(restore.getByRole('radio', { name: 'A new dataset' })).toBeDisabled();
  release();
  await expect(restore).toContainText('Restoring e2e-backup-1');
  await expect(restore).toContainText('/foaf-e2e-copy is ready', { timeout: 15_000 });
  await restore.getByRole('link', { name: 'Open' }).click();
  await expect(page).toHaveURL(/\/ui\/datasets\/foaf-e2e-copy$/);
});

test('replacing a dataset shows the lost commits and needs its name typed', async ({ page }) => {
  await page.goto('/ui/datasets/foaf');
  const panel = page.getByRole('region', { name: 'Backups' });
  // a policy backup from before the head commit
  await panel
    .getByRole('row', { name: /foaf-6h-foaf-/ })
    .first()
    .getByRole('button', { name: 'Restore…' })
    .click();

  const restore = page.getByRole('dialog', { name: 'Restore foaf' });
  await restore.getByRole('radio', { name: /Replace/ }).check();
  await expect(restore).toContainText(/Commits? \d+(–\d+)? will be lost/);
  const replace = restore.getByRole('button', { name: 'Replace foaf' });
  await expect(replace).toBeDisabled();
  await restore.getByRole('textbox', { name: 'Type foaf to confirm' }).fill('fo');
  await expect(replace).toBeDisabled();
  await restore.getByRole('textbox', { name: 'Type foaf to confirm' }).fill('foaf');
  // keeping the id would issue the lost commit numbers again
  await restore.getByText('Dataset id and check').click();
  await expect(restore.getByRole('radio', { name: /Keep the id/ })).toBeDisabled();
  await replace.click();
  await expect(restore).toContainText('/foaf is ready', { timeout: 15_000 });
});

test('the policy editor previews runs, the name template and retention', async ({ page }) => {
  await page.goto('/ui/admin/backups?tab=policies');
  await page.getByRole('button', { name: 'New policy' }).click();
  const dialog = page.getByRole('dialog', { name: 'New backup policy' });
  await dialog.getByRole('textbox', { name: 'Name', exact: true }).fill('e2e-weekly');
  await dialog.getByRole('textbox', { name: /Name patterns/ }).fill('foaf*');
  await expect(dialog).toContainText('Matches now: foaf');
  await dialog.getByRole('radio', { name: 'Weekly' }).check();
  await dialog.getByRole('combobox', { name: 'Time zone' }).selectOption('UTC');

  const runs = dialog.getByRole('list', { name: 'Next runs' }).getByRole('listitem');
  await expect(dialog).toContainText('Every Sunday at 02:30 (UTC)');
  await expect(runs).toHaveCount(5);
  await expect(dialog).toContainText(/Next: e2e-weekly-foaf-\d{8}t023000z/);

  const more = dialog.getByText('Backup names and run options');
  await more.click();
  await dialog.getByRole('textbox', { name: /^Backup names/ }).fill('{dataset}-{nope}');
  await expect(dialog).toContainText('unknown placeholder {nope}');
  // closed, the group still names its problem on the summary
  await more.click();
  await expect(dialog.getByRole('textbox', { name: /^Backup names/ })).toBeHidden();
  await expect(dialog.locator('summary')).toContainText('the backup names need a fix');
  await expect(dialog.getByRole('button', { name: 'Create policy' })).toBeDisabled();
  await more.click();
  await dialog.getByRole('textbox', { name: /^Backup names/ }).fill('{dataset}-w{date:%V}');
  await expect(dialog.locator('summary')).not.toContainText('need a fix');

  await dialog.getByRole('textbox', { name: 'Expire after' }).fill('30d');
  await dialog.getByRole('spinbutton', { name: 'Keep at least' }).fill('7');
  await dialog.getByRole('spinbutton', { name: 'Keep at most' }).fill('60');
  await expect(dialog).toContainText(
    'Keeps at least 7; deletes backups older than 30 days, and any beyond 60.',
  );

  await dialog.getByRole('radio', { name: 'Custom' }).check();
  await dialog.getByRole('textbox', { name: 'Cron or interval' }).fill('61 * * * *');
  await expect(dialog).toContainText('minute value “61” is out of range');
  await expect(dialog.getByRole('button', { name: 'Create policy' })).toBeDisabled();
  await dialog.getByRole('textbox', { name: 'Cron or interval' }).fill('every 12h');
  await expect(dialog).toContainText('Every 12 hours, counted from 00:00 UTC');

  await dialog.getByRole('button', { name: 'Create policy' }).click();
  await expect(page.getByRole('row', { name: /e2e-weekly/ })).toContainText('every 12h');
});

test('the retention confirmation stacks over its preview and closes alone', async ({ page }) => {
  await page.goto('/ui/admin/backups?tab=policies');
  const row = page.getByRole('row', { name: /nightly/ }).first();
  const backup = {
    repository: 'local',
    name: 'e2e-old-backup',
    dataset: { id: 'e2e', name: 'foaf' },
    commit: { seq: 1, quads: 1, time: '2026-01-01T00:00:00Z' },
    completed: '2026-01-01T00:00:00Z',
    logicalBytes: 1,
  };
  await page.route('**/api/v1/server/backups/policies/*/retention?dryRun=true', (route) =>
    route.fulfill({ json: { dryRun: true, delete: [backup], keep: [] } }),
  );
  await row.getByRole('button', { name: 'Retention' }).click();
  const preview = page.getByRole('dialog', { name: /^Retention of / });
  const apply = preview.getByRole('button', { name: 'Apply now' });
  await expect(apply).toBeEnabled();
  await apply.click();

  // each dialog takes its name from its own heading
  const confirm = page.getByRole('dialog', { name: 'Delete backups?' });
  await expect(confirm).toBeVisible();
  await expect(confirm).toContainText('Delete 1 backup of');
  await page.keyboard.press('Escape');
  await expect(confirm).toBeHidden();
  await expect(preview).toBeVisible();
  await expect(apply).toBeFocused();
  await page.keyboard.press('Escape');
  await expect(preview).toBeHidden();
});

test('a failed policy deletion shows in its dialog, which stays open while pending', async ({
  page,
}) => {
  await page.goto('/ui/admin/backups?tab=policies');
  let release!: () => void;
  const held = new Promise<void>((r) => (release = r));
  await page.route('**/api/v1/server/backups/policies/*', async (route) => {
    if (route.request().method() !== 'DELETE') return route.fallback();
    await held;
    await route.fulfill({
      status: 500,
      json: { error: 'disk on fire', code: 'storage-error' },
    });
  });
  const row = page.getByRole('row', { name: /weekly-archive/ });
  await row.getByRole('button', { name: /Delete/ }).click();
  const confirm = page.getByRole('dialog', { name: 'Delete policy?' });
  await confirm.getByRole('button', { name: 'Delete', exact: true }).click();
  // pending: neither Cancel nor Escape dismisses it
  await expect(confirm.getByRole('button', { name: 'Cancel' })).toBeDisabled();
  await page.keyboard.press('Escape');
  await page.keyboard.press('Escape');
  await expect(confirm).toBeVisible();
  release();
  await expect(confirm.getByRole('alert')).toContainText('Could not delete weekly-archive');
  await expect(confirm.getByRole('alert')).toContainText('disk on fire');
  await confirm.getByRole('button', { name: 'Cancel' }).click();
  await expect(confirm).toBeHidden();
  await expect(row).toBeVisible();
});

test('garbage collection starts with a dry run', async ({ page }) => {
  await page.goto('/ui/admin/backups?tab=repositories');
  await page
    .getByRole('article', { name: 'local' })
    .getByRole('button', { name: 'Run GC' })
    .click();
  const dialog = page.getByRole('dialog', { name: 'Garbage collection: local' });
  await dialog.getByRole('button', { name: 'Dry run' }).click();
  await expect(dialog).toContainText('Would delete', { timeout: 15_000 });
  const run = dialog.getByRole('button', { name: /^Delete \d+ blobs/ });
  await expect(run).toBeEnabled();
  await run.click();
  await expect(dialog.getByText('Freed', { exact: true })).toBeVisible({ timeout: 15_000 });
});

test('a running backup task can be cancelled from Activity', async ({ page, request }) => {
  const res = await request.post('/api/v1/server/backups/repositories/local/verify', {
    data: { level: 'data' },
  });
  expect(res.status()).toBe(202);
  const task = await res.json();

  await page.goto('/ui/admin/backups?tab=activity');
  await page.getByRole('button', { name: `Cancel task ${task.id} (backup-verify)` }).click();
  await expect(
    page.getByRole('listitem').filter({ hasText: 'cancelled at' }).first(),
  ).toBeVisible();
  const after = await (await request.get(`/api/v1/server/tasks/${task.id}`)).json();
  expect(after.state).toBe('cancelled');
});

test('a dismissed GC dry run keeps its report on the repository page', async ({ page }) => {
  await page.goto('/ui/admin/backups?tab=repositories');
  await page
    .getByRole('article', { name: 'local' })
    .getByRole('button', { name: 'Run GC' })
    .click();
  const dialog = page.getByRole('dialog', { name: 'Garbage collection: local' });
  await dialog.getByRole('button', { name: 'Dry run' }).click();
  await expect(dialog.locator('.task')).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(dialog).toBeHidden();
  const operation = page.getByRole('region', { name: 'Garbage collection for local' });
  await expect(operation).toContainText('Done', { timeout: 15000 });
  await operation.getByText('Task report').click();
  await expect(operation.locator('pre')).toContainText('"dryRun": true');
  await operation.getByRole('button', { name: 'Dismiss outcome' }).click();
  await expect(operation).toBeHidden();
});

test('a GC dry run already complete at submission enables deletion without polling', async ({
  page,
}) => {
  let polls = 0;
  await page.route('**/api/v1/server/tasks/fast-gc', (route) => {
    polls++;
    return route.abort();
  });
  await page.route('**/api/v1/server/backups/repositories/local/gc', (route) =>
    route.fulfill({
      status: 202,
      json: {
        id: 'fast-gc',
        kind: 'backup-gc',
        state: 'done',
        dataset: '',
        target: 'local',
        detail: {
          dryRun: true,
          deleted: 3,
          deletedBytes: 123,
          keptYoung: 1,
          storedBytesAfter: 64,
          manifests: 1,
          referencedBlobs: 2,
          listedBlobs: 6,
          millis: 1,
          lockWaitMillis: 0,
        },
      },
    }),
  );
  await page.goto('/ui/admin/backups?tab=repositories');
  await page
    .getByRole('article', { name: 'local' })
    .getByRole('button', { name: 'Run GC' })
    .click();
  const dialog = page.getByRole('dialog', { name: 'Garbage collection: local' });
  await dialog.getByRole('button', { name: 'Dry run' }).click();
  await expect(dialog.getByRole('button', { name: /Delete 3 blobs/ })).toBeEnabled();
  await expect(dialog.getByText('Would delete')).toHaveCount(1);
  expect(polls).toBe(0);
});
