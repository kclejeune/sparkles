import { expect, test, type Page } from '@playwright/test';

const admin = {
  authEnabled: true,
  principal: { kind: 'user', name: 'sam' },
  method: 'session',
  csrfToken: 'session',
  server: ['server-admin'],
  datasets: { foaf: 'read' },
  canMintTokens: false,
  logout: true,
};
const replacement = { ...admin, principal: { kind: 'user', name: 'alex' }, csrfToken: 'new' };
const anonymous = {
  ...admin,
  principal: { kind: 'anonymous' },
  method: 'none',
  csrfToken: undefined,
  server: [],
  logout: false,
};
const refused = { status: 401, json: { error: 'Access refused' } };
const unavailable = { status: 503, json: { error: 'Obsolete error' } };
const authStore = '/ui/src/lib/auth.svelte.ts';

// Observe the same store that Vite serves to the page, including errors hidden on the login page.
function caller(page: Page) {
  return page.evaluate(async (path) => {
    const { auth } = await import(/* @vite-ignore */ path);
    return { name: auth.who?.principal.name, error: auth.error, pending: auth.rechecking };
  }, authStore);
}

function hold(response: { status?: number; json: object }) {
  const release = Promise.withResolvers<void>();
  return { response, ...release };
}

async function verifying(page: Page, checks: ReturnType<typeof hold>[], tasks?: Promise<void>) {
  let reads = 0;
  let posts = 0;
  await page.route('**/api/v1/auth/config', (route) =>
    route.fulfill({ json: { enabled: true, methods: ['password'] } }),
  );
  await page.route('**/api/v1/auth/me', async (route) => {
    const id = ++reads;
    const check = checks[id - 2];
    if (check) await check.promise;
    return route.fulfill({
      ...(check?.response ?? { json: admin }),
      headers: { 'X-Test-Read': String(id) },
    });
  });
  if (tasks)
    await page.route(
      '**/api/v1/server/tasks',
      async (route) => {
        await tasks;
        return route.fulfill(refused);
      },
      { times: 1 },
    );
  await page.route('**/api/v1/datasets', (route) => {
    if (route.request().method() === 'GET') return route.continue();
    posts++;
    return route.abort();
  });
  await page.route('**/api/v1/datasets/recovery', (route) =>
    route.fulfill({ status: 404, json: { error: 'Missing' } }),
  );
  await page.goto('/ui/datasets');
  const open = page.getByRole('button', { name: 'New dataset', exact: true });
  const dialog = page.getByRole('dialog', { name: 'New dataset' });
  const name = dialog.getByRole('textbox', { name: 'Name' });
  const submit = dialog.getByRole('button', { name: 'Create dataset' });
  const check = dialog.getByRole('button', { name: 'Check for dataset' });
  const cancel = dialog.getByRole('button', { name: 'Cancel' });
  const retry = dialog.getByRole('button', { name: 'Allow retry' });
  await open.click();
  await name.fill('recovery');
  await name.press('Enter');
  await check.click();
  await expect.poll(() => reads).toBe(2);
  await expect(dialog.getByRole('status')).toContainText('Checking permissions');

  async function blocked() {
    await expect(retry).toHaveCount(0);
    await expect(submit).toBeDisabled();
    await name.press('Enter');
    await dialog.locator('form').evaluate((form: HTMLFormElement) => form.requestSubmit());
    await expect(name).toBeEditable();
    expect(posts).toBe(1);
  }
  async function finish(id: number) {
    const response = page.waitForResponse((r) => r.headers()['x-test-read'] === String(id));
    checks[id - 2].resolve();
    await (await response).finished();
    await page.evaluate(
      () =>
        new Promise<void>((resolve) =>
          requestAnimationFrame(() => requestAnimationFrame(() => resolve())),
        ),
    );
  }
  return { dialog, name, open, cancel, check, submit, blocked, finish, reads: () => reads };
}

for (const [label, who] of [
  ['anonymous', anonymous],
  ['replacement', replacement],
  ['same', admin],
] as const) {
  test(`a tasks refusal during verification requires fresh evidence (${label})`, async ({
    page,
  }) => {
    const tasks = Promise.withResolvers<void>();
    const old = hold({ json: admin });
    const fresh = hold({ json: who });
    try {
      const form = await verifying(page, [old, fresh], tasks.promise);
      tasks.resolve();
      await expect(page.getByText('Could not load tasks.')).toBeVisible();
      await form.finish(2);
      await form.blocked();
      await expect.poll(form.reads).toBe(3);
      await expect(form.dialog.getByRole('status')).toContainText('Checking permissions');
      await form.finish(3);
      if (label === 'anonymous') await expect(page).toHaveURL(/\/ui\/login/);
      else if (label === 'replacement') {
        await expect(form.dialog).toBeHidden();
        await form.open.click();
        await expect(form.name).toHaveValue('');
      } else {
        await expect(form.check).toBeEnabled();
        await form.blocked();
      }
    } finally {
      tasks.resolve();
      old.resolve();
      fresh.resolve();
    }
  });
}

for (const result of ['success', 'failure']) {
  test(`sign-out retires a delayed verification ${result}`, async ({ page }) => {
    const old = hold(result === 'success' ? { json: admin } : unavailable);
    const signedOut = hold({ json: anonymous });
    signedOut.resolve();
    await page.route('**/api/v1/auth/logout', (route) =>
      route.fulfill({ json: { redirect: null } }),
    );
    try {
      const form = await verifying(page, [old, signedOut]);
      await form.cancel.click();
      await page.getByRole('button', { name: 'Account: sam' }).click();
      await page.getByRole('menuitem', { name: 'Sign out' }).click();
      await expect(page).toHaveURL(/\/ui\/login/);
      await form.finish(2);
      await page.goBack();
      await expect(page).toHaveURL(/\/ui\/datasets$/);
      await expect(page.getByRole('link', { name: 'Sign in', exact: true })).toBeVisible();
      await expect(form.open).toHaveCount(0);
      expect(await caller(page)).toEqual({ name: undefined, error: null, pending: false });
      expect(form.reads()).toBe(3);
    } finally {
      old.resolve();
    }
  });

  test(`a newer sign-in load supersedes a verification ${result}`, async ({ page }) => {
    const old = hold(result === 'success' ? { json: admin } : unavailable);
    const signedIn = hold({ json: replacement });
    signedIn.resolve();
    try {
      const form = await verifying(page, [old, signedIn]);
      // Exercise the successful login callback's load without unloading this test document.
      await page.evaluate(
        async (path) => (await import(/* @vite-ignore */ path)).auth.load(),
        authStore,
      );
      await expect(form.dialog).toBeHidden();
      await form.finish(2);
      expect(await caller(page)).toEqual({ name: 'alex', error: null, pending: false });
      await form.open.click();
      await expect(form.name).toHaveValue('');
      expect(form.reads()).toBe(3);
    } finally {
      old.resolve();
    }
  });
}

test('closing the draft alone keeps verification pending', async ({ page }) => {
  const old = hold({ json: admin });
  try {
    const form = await verifying(page, [old]);
    await form.cancel.click();
    await form.open.click();
    await form.name.fill('different');
    await form.blocked();
    await form.finish(2);
    await expect(form.submit).toBeEnabled();
    await form.name.fill('recovery');
    await expect(form.check).toBeEnabled();
    await form.blocked();
  } finally {
    old.resolve();
  }
});

test('repeated refusals coalesce and supersede an in-flight refusal check', async ({ page }) => {
  const old = hold({ json: admin });
  const first = hold({ json: anonymous });
  const latest = hold({ json: admin });
  const refuse = (count: number) =>
    page.evaluate(
      async ({ path, count }) => {
        const { auth } = await import(/* @vite-ignore */ path);
        for (let i = 0; i < count; i++) void auth.unauthorized();
      },
      { path: authStore, count },
    );
  try {
    const form = await verifying(page, [old, first, latest]);
    await refuse(1);
    await form.finish(2);
    await expect.poll(form.reads).toBe(3);
    await refuse(3);
    await form.finish(3);
    await expect.poll(form.reads).toBe(4);
    await form.blocked();
    expect(await caller(page)).toEqual({ name: 'sam', error: null, pending: true });
    await form.finish(4);
    await expect(form.check).toBeEnabled();
    await form.blocked();
    expect(form.reads()).toBe(4);
  } finally {
    old.resolve();
    first.resolve();
    latest.resolve();
  }
});

test('a verification endpoint refusal does not trigger another reload', async ({ page }) => {
  const old = hold(refused);
  try {
    const form = await verifying(page, [old]);
    await form.finish(2);
    await expect(
      form.dialog.getByRole('button', { name: 'Retry loading permissions' }),
    ).toBeVisible();
    await form.blocked();
    expect(form.reads()).toBe(2);
  } finally {
    old.resolve();
  }
});

test('a superseded verification cannot release a newer name check or replace its caller', async ({
  page,
}) => {
  const tasks = Promise.withResolvers<void>();
  const old = hold({ json: replacement });
  const fresh = hold({ json: admin });
  const current = hold({ json: admin });
  try {
    const form = await verifying(page, [old, fresh, current], tasks.promise);
    tasks.resolve();
    await expect.poll(form.reads).toBe(3);
    await form.finish(3);
    await form.blocked();
    await form.check.click();
    await expect.poll(form.reads).toBe(4);
    await form.finish(2);
    expect(await caller(page)).toEqual({ name: 'sam', error: null, pending: true });
    await form.blocked();
    await form.finish(4);
    await expect(form.dialog.getByRole('button', { name: 'Allow retry' })).toBeVisible();
    expect(form.reads()).toBe(4);
  } finally {
    tasks.resolve();
    old.resolve();
    fresh.resolve();
    current.resolve();
  }
});

test('a new sign-in supersedes pending sign-out navigation and older caller reads', async ({
  page,
}) => {
  const old = hold(unavailable);
  const signedOut = hold({ json: anonymous });
  const signedIn = hold({ json: replacement });
  await page.route('**/api/v1/auth/logout', (route) => route.fulfill({ json: { redirect: null } }));
  try {
    const form = await verifying(page, [old, signedOut, signedIn]);
    await form.cancel.click();
    await page.getByRole('button', { name: 'Account: sam' }).click();
    await page.getByRole('menuitem', { name: 'Sign out' }).click();
    await expect.poll(form.reads).toBe(3);
    await page.evaluate(async (path) => {
      const { auth } = await import(/* @vite-ignore */ path);
      void auth.load();
    }, authStore);
    await expect.poll(form.reads).toBe(4);
    await form.finish(3);
    await form.finish(2);
    await expect(page).toHaveURL(/\/ui\/datasets$/);
    expect(await caller(page)).toEqual({ name: undefined, error: null, pending: true });
    await form.finish(4);
    await expect(page.getByRole('button', { name: 'Account: alex' })).toBeVisible();
    expect(await caller(page)).toEqual({ name: 'alex', error: null, pending: false });
    expect(form.reads()).toBe(4);
  } finally {
    old.resolve();
    signedOut.resolve();
    signedIn.resolve();
  }
});

test('an explicit refusal after a background 401 needs its own caller evidence', async ({
  page,
}) => {
  const tasks = Promise.withResolvers<void>();
  const old = hold({ json: admin });
  const first = hold({ json: admin });
  const fresh = hold({ json: anonymous });
  try {
    const form = await verifying(page, [old, first, fresh], tasks.promise);
    tasks.resolve();
    await expect.poll(form.reads).toBe(3);
    await form.finish(2);
    await page.route('**/api/v1/auth/tokens', (route) => route.fulfill(refused));
    await page.evaluate(async (path) => {
      const { listTokens } = await import(/* @vite-ignore */ path);
      await listTokens().catch(() => {});
    }, '/ui/src/lib/auth-api.ts');
    await form.finish(3);
    await expect.poll(form.reads).toBe(4);
    await form.blocked();
    expect(await caller(page)).toEqual({ name: 'sam', error: null, pending: true });
    await form.finish(4);
    await expect(page).toHaveURL(/\/ui\/login/);
  } finally {
    tasks.resolve();
    old.resolve();
    first.resolve();
    fresh.resolve();
  }
});

test('logout retires a pending refusal check and its follow-up', async ({ page }) => {
  const tasks = Promise.withResolvers<void>();
  const old = hold({ json: admin });
  const first = hold({ json: replacement });
  const signedOut = hold({ json: anonymous });
  signedOut.resolve();
  await page.route('**/api/v1/auth/logout', (route) => route.fulfill({ json: { redirect: null } }));
  try {
    const form = await verifying(page, [old, first, signedOut], tasks.promise);
    tasks.resolve();
    await expect.poll(form.reads).toBe(3);
    await page.evaluate(async (path) => {
      const { auth } = await import(/* @vite-ignore */ path);
      void auth.unauthorized();
    }, authStore);
    await form.cancel.click();
    await page.getByRole('button', { name: 'Account: sam' }).click();
    await page.getByRole('menuitem', { name: 'Sign out' }).click();
    await expect(page).toHaveURL('/ui/login?return_to=%2Fui%2F');
    await form.finish(3);
    await form.finish(2);
    expect(await caller(page)).toEqual({ name: undefined, error: null, pending: false });
    expect(form.reads()).toBe(4);
    await expect(page).toHaveURL('/ui/login?return_to=%2Fui%2F');
  } finally {
    tasks.resolve();
    old.resolve();
    first.resolve();
  }
});
