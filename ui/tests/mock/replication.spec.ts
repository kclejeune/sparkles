// The Replication page (`/api/v1/datasets/{ds}/replication`): the roles, a lag that is unknown, reads that
// fail, are refused or have no route, replies that arrive late, and the role changes.

import { expect, test, type Page, type Route } from '@playwright/test';
import { follow, hold, offline } from '../helpers/held';

test.describe.configure({ timeout: 60_000 });

const URL_OF = '**/api/v1/datasets/uni/replication';
const HEAD = {
  seq: 42,
  timestamp: '2026-10-01T10:00:00.000Z',
  kind: 'update',
  quads: 1200,
};
const PRIMARY = {
  dataset: 'uni',
  role: 'primary',
  datasetId: '11111111-0000-4000-8000-000000000000',
  lineage: [],
  head: HEAD,
  followers: [],
  captures: [],
  holds: [],
};
const REPLICA = {
  ...PRIMARY,
  role: 'replica',
  primary: { url: 'https://primary.example.org:3030', dataset: 'uni' },
  state: 'following',
  applied: 42,
  primaryHead: 42,
  lagCommits: 0,
  lagMs: 0,
  lastContactAgeMs: 300,
  maxLagCommits: 100,
  maxLagSeconds: null,
  maxContactAgeMs: 15000,
  lastError: null,
};

type Reply = (route: Route) => Promise<void>;
const ok =
  (body: unknown): Reply =>
  (route) =>
    route.fulfill({ json: body });
const refuse =
  (status: number, error: string): Reply =>
  (route) =>
    route.fulfill({ status, json: { error } });

/** Answer the status read of `uni` with `state.reply`, which a test may replace. */
async function serve(page: Page, reply: Reply) {
  const state = { reply, asked: 0 };
  await page.route(URL_OF, (route) => {
    state.asked++;
    return state.reply(route);
  });
  return state;
}

const open = (page: Page, ds = 'uni') => page.goto(`/ui/admin/replication?ds=${ds}`);
const role = (page: Page) => page.getByTestId('role');
const health = (page: Page) => page.getByTestId('health');
const refresh = (page: Page) => page.getByRole('button', { name: 'Refresh', exact: true });
const actions = (page: Page) => page.getByRole('group', { name: 'Replication actions' });
const figure = (page: Page, name: string) =>
  page.locator('.figures > div').filter({ has: page.getByText(name, { exact: true }) });

test.describe('roles', () => {
  test('a standalone dataset is a primary without replicas', async ({ page }) => {
    await serve(page, ok(PRIMARY));
    await open(page);
    await expect(role(page)).toHaveText('Standalone');
    await expect(health(page)).toHaveText('No replicas');
    await expect(page.getByText('No replica has contacted this dataset recently.')).toBeVisible();
    await expect(actions(page).getByRole('button')).toHaveText(['Demote…']);
  });

  test('a primary lists its replicas, the furthest behind first', async ({ page }) => {
    const followers = Array.from({ length: 60 }, (_, i) => ({
      name: `r${String(i).padStart(2, '0')}`,
      applied: 42 - (i === 7 ? 9 : 0),
      appliedStreamPos: 1,
      lastRecordHash: null,
      address: null,
      lastSeen: '2026-10-01T10:00:00.000Z',
      lagCommits: i === 7 ? 9 : 0,
    }));
    await serve(page, ok({ ...PRIMARY, followers }));
    await open(page);
    await expect(role(page)).toHaveText('Primary');
    await expect(health(page)).toHaveText('Replicas behind');
    const rows = page.locator('section', { hasText: 'Replicas' }).locator('tbody tr');
    await expect(rows).toHaveCount(50);
    await expect(rows.first()).toContainText('r07');
    await expect(page.getByText('Showing 50 of 60')).toBeVisible();
    await page.getByRole('button', { name: 'Show all' }).click();
    await expect(rows).toHaveCount(60);
  });

  test('a follower shows its position, its primary and its lag', async ({ page }) => {
    await serve(page, ok({ ...REPLICA, primaryHead: 45, lagCommits: 3, lagMs: 1500 }));
    await open(page);
    await expect(role(page)).toHaveText('Follower');
    await expect(health(page)).toHaveText('Catching up');
    await expect(figure(page, 'Lag')).toContainText('3 commits, 1s');
    await expect(figure(page, 'Applied commit')).toContainText('42');
    await expect(page.getByText('https://primary.example.org:3030, dataset uni')).toBeVisible();
    await expect(page.getByText(/Commit 42 \(update\)/)).toBeVisible();
  });

  test('a disconnected follower has an unknown lag, not a lag of zero', async ({ page }) => {
    await serve(
      page,
      ok({
        ...REPLICA,
        state: 'disconnected',
        primaryHead: null,
        lagCommits: null,
        lagMs: null,
        lastError: 'connection refused',
      }),
    );
    await open(page);
    await expect(health(page)).toHaveText('Disconnected');
    await expect(figure(page, 'Lag')).toContainText('Unknown');
    await expect(page.getByText('connection refused')).toBeVisible();
  });

  test('a demoted dataset offers no action', async ({ page }) => {
    await serve(page, ok({ ...PRIMARY, role: 'demoted' }));
    await open(page);
    await expect(role(page)).toHaveText('Demoted');
    await expect(health(page)).toHaveText('Writes refused');
    await expect(actions(page)).toHaveCount(0);
  });
});

test.describe('reads that are not current', () => {
  test('loading says so until the answer', async ({ page }) => {
    await serve(page, ok(PRIMARY));
    const held = await hold(page, URL_OF, ok(PRIMARY));
    await open(page);
    await held.asked;
    await expect(page.getByText('Loading the replication status…')).toBeVisible();
    await expect(role(page)).toHaveCount(0);
    await held.release();
    await expect(role(page)).toHaveText('Standalone');
  });

  test('a failed read is unavailable, and Retry reads again', async ({ page }) => {
    const s = await serve(page, offline);
    await open(page);
    const alert = page.getByRole('main').getByRole('alert');
    await expect(alert).toContainText('Could not read the replication status. offline');
    await expect(role(page)).toHaveCount(0);
    s.reply = ok(PRIMARY);
    await alert.getByRole('button', { name: 'Retry' }).click();
    await expect(role(page)).toHaveText('Standalone');
    await expect(alert).toHaveCount(0);
  });

  test('a failure after an answer keeps it as stale, without actions', async ({ page }) => {
    const s = await serve(page, ok(REPLICA));
    await open(page);
    await expect(actions(page).getByRole('button', { name: 'Promote…' })).toBeEnabled();
    s.reply = offline;
    await refresh(page).click();
    const notice = page.locator('[data-phase="stale"]');
    await expect(notice).toContainText('The newest read failed: offline');
    await expect(role(page)).toHaveText('Follower');
    await expect(actions(page).getByRole('button', { name: 'Promote…' })).toBeDisabled();
    s.reply = ok(REPLICA);
    await notice.getByRole('button', { name: 'Retry' }).click();
    await expect(notice).toHaveCount(0);
    await expect(actions(page).getByRole('button', { name: 'Promote…' })).toBeEnabled();
  });

  test('a refused read shows no earlier answer', async ({ page }) => {
    const s = await serve(page, ok(PRIMARY));
    await open(page);
    await expect(role(page)).toBeVisible();
    s.reply = refuse(403, 'read on replication needed');
    await refresh(page).click();
    const alert = page.locator('[data-phase="unauthorized"]');
    await expect(alert).toContainText('Not permitted to read the replication status.');
    await expect(alert).toContainText('read on replication needed');
    await expect(role(page)).toHaveCount(0);
  });

  test('a server without the route is unsupported', async ({ page }) => {
    await serve(page, refuse(404, 'no such dataset: /$'));
    await open(page);
    await expect(page.locator('[data-phase="unsupported"]')).toContainText(
      'This server has no replication API.',
    );
    await expect(page.getByRole('main').getByRole('alert')).toHaveCount(0);
  });

  test('a missing dataset is unavailable, not unsupported', async ({ page }) => {
    await serve(page, refuse(404, 'no such dataset: /uni'));
    await open(page);
    await expect(page.locator('[data-phase="unavailable"]')).toContainText('no such dataset');
  });
});

test.describe('late replies', () => {
  test('an older read does not replace a newer one', async ({ page }) => {
    await serve(page, ok(PRIMARY));
    const held = await hold(page, URL_OF, ok({ ...PRIMARY, role: 'demoted' }));
    await open(page);
    await held.asked;
    await refresh(page).click();
    await expect(role(page)).toHaveText('Standalone');
    await held.release();
    await expect(role(page)).toHaveText('Standalone');
  });

  test('the answer for the dataset before does not show on the next', async ({ page }) => {
    await serve(page, ok(REPLICA));
    const held = await hold(page, URL_OF, ok(REPLICA));
    await open(page);
    await held.asked;
    await follow(page, '/ui/admin/replication?ds=thes');
    await expect(page.getByText(/The role and lag of thes/)).toBeVisible();
    await expect(role(page)).toHaveText('Standalone');
    await held.release();
    await expect(role(page)).toHaveText('Standalone');
  });
});

test.describe('role changes', () => {
  /** A server whose promotion the test answers. */
  async function promotable(page: Page, reply: Reply) {
    const s = await serve(page, ok({ ...REPLICA, primaryHead: 44, lagCommits: 2, lagMs: 900 }));
    const posts: (string | null)[] = [];
    await page.route('**/api/v1/datasets/uni/replication/promote', (route) => {
      posts.push(route.request().postData());
      return reply(route);
    });
    await open(page);
    await actions(page).getByRole('button', { name: 'Promote…' }).click();
    const dialog = page.getByRole('dialog', { name: 'Promote to primary?' });
    await expect(dialog).toBeVisible();
    return { s, posts, dialog, confirm: dialog.getByRole('button', { name: 'Promote' }) };
  }

  test('a promotion names its loss and asks for the dataset name', async ({ page }) => {
    const { s, posts, dialog, confirm } = await promotable(page, ok({ role: 'primary' }));
    await expect(dialog).toContainText('2 commits behind the primary');
    await expect(confirm).toBeDisabled();
    await dialog.getByLabel('Type the dataset name to confirm').fill('un');
    await expect(confirm).toBeDisabled();
    await dialog.getByLabel('Type the dataset name to confirm').fill('uni');
    await dialog.getByLabel(/Seconds to wait/).fill('61');
    await expect(confirm).toBeDisabled();
    await dialog.getByLabel(/Seconds to wait/).fill('10');
    s.reply = ok(PRIMARY);
    await confirm.click();
    await expect(dialog).toBeHidden();
    await expect(role(page)).toHaveText('Standalone');
    expect(posts).toEqual(['{"catchUpSeconds":10}']);
  });

  test('a cancelled dialog changes nothing, by keyboard alone', async ({ page }) => {
    const s = await serve(page, ok(REPLICA));
    let posts = 0;
    await page.route('**/api/v1/datasets/uni/replication/*', (route) => {
      posts++;
      return route.abort();
    });
    await open(page);
    const pause = actions(page).getByRole('button', { name: 'Pause…' });
    await pause.focus();
    await page.keyboard.press('Enter');
    await expect(page.getByRole('dialog', { name: 'Pause replication?' })).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(page.getByRole('dialog')).toHaveCount(0);
    await expect(pause).toBeFocused();
    expect(posts).toBe(0);
    expect(s.asked).toBeGreaterThan(0);
  });

  test('a refusal stays in the dialog', async ({ page }) => {
    const { dialog, confirm } = await promotable(page, refuse(409, 'expected replica'));
    await dialog.getByLabel('Type the dataset name to confirm').fill('uni');
    await confirm.click();
    await expect(dialog.getByRole('alert')).toHaveText('expected replica');
  });

  test('a change without a clear answer is reported as uncertain', async ({ page }) => {
    const { dialog, confirm } = await promotable(page, refuse(502, 'bad gateway'));
    await dialog.getByLabel('Type the dataset name to confirm').fill('uni');
    await confirm.click();
    await expect(dialog.getByRole('alert')).toContainText('may have taken effect');
  });

  test('a role that changed under an open dialog blocks it', async ({ page }) => {
    const { s, dialog, confirm } = await promotable(page, ok({}));
    await dialog.getByLabel('Type the dataset name to confirm').fill('uni');
    await expect(confirm).toBeEnabled();
    s.reply = ok(PRIMARY);
    // the next poll brings the new role
    await expect(dialog.getByRole('status')).toContainText('no longer applies', {
      timeout: 15_000,
    });
    await expect(confirm).toBeDisabled();
  });

  const moves: [string, object][] = [
    ['primary', { primary: { url: 'https://other.example.org:3030', dataset: 'uni' } }],
    ['primary’s dataset', { primary: { ...REPLICA.primary, dataset: 'other' } }],
    ['dataset ID', { datasetId: '22222222-0000-4000-8000-000000000000' }],
  ];
  for (const [what, change] of moves)
    test(`another ${what} under an open dialog voids the typed name`, async ({ page }) => {
      const { s, posts, dialog, confirm } = await promotable(page, ok({ role: 'primary' }));
      const name = dialog.getByLabel('Type the dataset name to confirm');
      await name.fill('uni');
      await expect(confirm).toBeEnabled();
      s.reply = ok({ ...REPLICA, ...change });
      const notice = dialog.getByRole('status');
      await expect(notice).toContainText('changed after this dialog opened', { timeout: 15_000 });
      await expect(name).toHaveValue('');
      await name.fill('uni');
      await expect(confirm).toBeDisabled();
      // the first state coming back does not bring the consent back
      const asked = s.asked;
      s.reply = ok(REPLICA);
      await expect.poll(() => s.asked, { timeout: 15_000 }).toBeGreaterThan(asked + 1);
      await expect(notice).toContainText('changed after this dialog opened');
      await expect(confirm).toBeDisabled();
      expect(posts).toEqual([]);
      // a new dialog is about the state it shows
      await dialog.getByRole('button', { name: 'Cancel' }).click();
      await actions(page).getByRole('button', { name: 'Promote…' }).click();
      await name.fill('uni');
      await expect(confirm).toBeEnabled();
    });

  test('a primary that changes and comes back during a failed action voids the typed name', async ({
    page,
  }) => {
    const { s, posts, dialog, confirm } = await promotable(page, ok({}));
    const held = await hold(
      page,
      '**/api/v1/datasets/uni/replication/promote',
      refuse(409, 'expected replica'),
    );
    const name = dialog.getByLabel('Type the dataset name to confirm');
    await name.fill('uni');
    await confirm.click();
    await held.asked;
    s.reply = ok({
      ...REPLICA,
      primary: { url: 'https://other.example.org:3030', dataset: 'uni' },
    });
    await expect(dialog).toContainText('https://other.example.org:3030', { timeout: 15_000 });
    s.reply = ok(REPLICA);
    await expect(dialog).toContainText(REPLICA.primary.url, { timeout: 15_000 });
    await held.release();
    await expect(dialog.getByRole('alert')).toHaveText('expected replica');
    await expect(dialog.getByRole('status')).toContainText('changed after this dialog opened');
    await expect(name).toHaveValue('');
    await name.fill('uni');
    await expect(confirm).toBeDisabled();
    expect(posts).toEqual([]);
  });

  test('an empty permission answer offers no action until a full one', async ({ page }) => {
    await serve(page, ok(PRIMARY));
    let empty = true;
    await page.route('**/api/v1/auth/me', (route) =>
      empty ? route.fulfill({ status: 200, body: '' }) : route.fallback(),
    );
    await open(page);
    await expect(role(page)).toHaveText('Standalone');
    await expect(page.getByText('Could not check your permissions.')).toBeVisible();
    await expect(actions(page)).toHaveCount(0);
    empty = false;
    await page.getByRole('button', { name: 'Check again' }).click();
    await expect(actions(page).getByRole('button', { name: 'Demote…' })).toBeEnabled();
  });

  test('a failed permission check offers no action until it succeeds', async ({ page }) => {
    await serve(page, ok(PRIMARY));
    let broken = true;
    await page.route('**/api/v1/auth/me', (route) => (broken ? offline(route) : route.fallback()));
    await open(page);
    await expect(role(page)).toHaveText('Standalone');
    await expect(page.getByText('Could not check your permissions.')).toBeVisible();
    await expect(actions(page)).toHaveCount(0);
    broken = false;
    await page.getByRole('button', { name: 'Check again' }).click();
    await expect(actions(page).getByRole('button', { name: 'Demote…' })).toBeEnabled();
  });

  test('a status read from before the change does not undo it', async ({ page }) => {
    const s = await serve(page, ok(PRIMARY));
    await page.route('**/api/v1/datasets/uni/replication/demote', ok({ role: 'demoted' }));
    await open(page);
    await expect(role(page)).toHaveText('Standalone');
    const held = await hold(page, URL_OF, ok(PRIMARY));
    await refresh(page).click();
    await held.asked;
    s.reply = ok({ ...PRIMARY, role: 'demoted' });
    await actions(page).getByRole('button', { name: 'Demote…' }).click();
    const dialog = page.getByRole('dialog', { name: 'Demote this primary?' });
    await dialog.getByLabel('Type the dataset name to confirm').fill('uni');
    await dialog.getByRole('button', { name: 'Demote' }).click();
    await expect(role(page)).toHaveText('Demoted');
    await held.release();
    await expect(role(page)).toHaveText('Demoted');
  });

  test('a caller without server-admin sees the status and no actions', async ({ page }) => {
    await serve(page, ok(PRIMARY));
    await page.route('**/api/v1/auth/me', (route) =>
      route.fulfill({
        json: {
          authEnabled: true,
          principal: { kind: 'user', name: 'reader' },
          method: 'session',
          csrfToken: 'x',
          server: [],
          datasets: { uni: 'admin' },
          canMintTokens: false,
          logout: true,
        },
      }),
    );
    await open(page);
    await expect(role(page)).toHaveText('Standalone');
    await expect(page.getByText('needs the server-admin permission')).toBeVisible();
    await expect(actions(page)).toHaveCount(0);
  });
});

test('Copy status puts the status and its time on the clipboard', async ({ page, context }) => {
  await context.grantPermissions(['clipboard-read', 'clipboard-write']);
  await serve(page, ok(REPLICA));
  await open(page);
  await expect(role(page)).toBeVisible();
  await page.getByRole('button', { name: 'Copy status' }).click();
  const text = await page.evaluate(() => navigator.clipboard.readText());
  expect(JSON.parse(text)).toMatchObject({ role: 'replica', stale: false, applied: 42 });
});

test('the rail opens the page on the current dataset', async ({ page }) => {
  await page.goto('/ui/admin/storage?ds=uni');
  const rail = page.getByRole('navigation', { name: 'Pages' });
  await rail.getByRole('link', { name: 'Replication', exact: true }).click();
  await expect(page).toHaveURL(/\/ui\/admin\/replication\?ds=uni$/);
  await expect(role(page)).toHaveText('Primary');
});
