import { expect, test, type Page } from '@playwright/test';

const catalog = '**/api/v1/datasets';

async function openCreate(page: Page) {
  await page.getByRole('button', { name: 'New dataset', exact: true }).click();
  return page.getByRole('dialog', { name: 'New dataset' });
}

test('a create refusal keeps the draft and keyboard focus for retry', async ({ page }) => {
  const bodies: unknown[] = [];
  let created = false;
  const dataset = { name: 'recovery', type: 'mem', quads: 0 };
  await page.route(catalog, async (route) => {
    if (route.request().method() === 'GET') {
      const response = await route.fetch();
      const body = await response.json();
      if (created) body.datasets.push(dataset);
      return route.fulfill({ response, json: body });
    }
    bodies.push(route.request().postDataJSON());
    if (bodies.length === 1)
      return route.fulfill({
        status: 400,
        headers: { 'X-Request-Id': 'create-r1' },
        json: { error: 'Full-text indexing is unavailable' },
      });
    created = true;
    return route.fulfill({ status: 201, json: dataset });
  });

  await page.goto('/ui/datasets');
  const dialog = await openCreate(page);
  const name = dialog.getByRole('textbox', { name: 'Name' });
  const storage = dialog.getByRole('radio', { name: 'In-memory' });
  const fullText = dialog.getByRole('checkbox', { name: /Enable full-text search/ });
  await storage.check();
  await fullText.check();
  await name.fill('recovery');
  await name.press('Enter');

  const alert = dialog.getByRole('alert');
  await expect(alert).toContainText('Could not create dataset');
  await expect(alert).toContainText('Full-text indexing is unavailable');
  await expect(alert).toContainText('create-r1');
  await expect(name).toBeFocused();
  await expect(name).toBeEditable();
  await expect(name).toHaveValue('recovery');
  await expect(storage).toBeChecked();
  await expect(fullText).toBeChecked();
  await fullText.uncheck();
  await dialog.getByRole('button', { name: 'Create dataset' }).click();

  await expect(dialog).toBeHidden();
  await expect(page.getByText('Created dataset recovery')).toBeVisible();
  await expect(page.getByRole('link', { name: 'recovery', exact: true })).toBeVisible();
  await expect(page.getByRole('link', { name: 'Import data into recovery' })).toHaveAttribute(
    'href',
    '/ui/datasets/recovery#upload',
  );
  expect(bodies).toEqual([
    { dbName: 'recovery', dbType: 'mem', text: true },
    { dbName: 'recovery', dbType: 'mem' },
  ]);
});

test('the palette entry waits for the caller and focuses the name field', async ({ page }) => {
  const started = Promise.withResolvers<void>();
  const release = Promise.withResolvers<void>();
  await page.route('**/api/v1/auth/me', async (route) => {
    started.resolve();
    await release.promise;
    return route.continue();
  });

  try {
    await page.goto('/ui/datasets?new=1');
    await started.promise;
    await expect(page.getByRole('dialog')).toHaveCount(0);
    await expect(page).toHaveURL(/\?new=1$/);
    release.resolve();
    const dialog = page.getByRole('dialog', { name: 'New dataset' });
    await expect(dialog.getByRole('textbox', { name: 'Name' })).toBeFocused();
    await expect(page).toHaveURL(/\/ui\/datasets$/);
  } finally {
    release.resolve();
  }
});

test('a pending create blocks dismissal and duplicate submission', async ({ page }) => {
  const release = Promise.withResolvers<void>();
  const started = Promise.withResolvers<void>();
  let posts = 0;
  await page.route(catalog, async (route) => {
    if (route.request().method() !== 'POST') return route.continue();
    posts++;
    started.resolve();
    await release.promise;
    return route.fulfill({
      status: 503,
      headers: { 'X-Request-Id': 'create-r2' },
      json: { error: 'Server temporarily unavailable' },
    });
  });

  await page.goto('/ui/datasets');
  const dialog = await openCreate(page);
  await dialog.getByRole('textbox', { name: 'Name' }).fill('pending-dataset');
  try {
    await dialog.locator('form').evaluate((form: HTMLFormElement) => {
      form.requestSubmit();
      form.requestSubmit();
    });
    await started.promise;
    await page.keyboard.press('Escape');
    await expect(dialog).toBeVisible();
    await page.mouse.click(5, 5);
    await expect(dialog).toBeVisible();
    const close = dialog.getByRole('button', { name: 'Close' });
    const cancel = dialog.getByRole('button', { name: 'Cancel' });
    await expect(close).toBeDisabled();
    await expect(cancel).toBeDisabled();
    await expect(dialog.getByRole('button', { name: 'Create dataset' })).toBeDisabled();
    await expect(dialog.getByRole('textbox', { name: 'Name' })).not.toBeEditable();
    await expect(dialog.getByRole('status')).toHaveText('Creating dataset…');
    await expect.poll(() => posts).toBe(1);

    release.resolve();
    await expect(dialog.getByRole('alert')).toContainText('Check the dataset list');
    await expect(close).toBeEnabled();
    await expect(cancel).toBeEnabled();
    await cancel.click();
    await expect(dialog).toBeHidden();
    await expect((await openCreate(page)).getByRole('alert')).toContainText(
      'Dataset creation outcome is unknown.',
    );
    expect(posts).toBe(1);
  } finally {
    release.resolve();
  }
});

test('a delete refusal stays out of the creation form', async ({ page }) => {
  await page.route('**/api/v1/datasets/foaf', (route) =>
    route.fulfill({ status: 403, json: { error: 'Deleting foaf was refused' } }),
  );
  await page.goto('/ui/datasets');
  await page.getByRole('button', { name: 'Delete foaf', exact: true }).click();
  const deletion = page.getByRole('dialog', { name: 'Delete dataset?' });
  await deletion.getByRole('textbox', { name: /Type the dataset name/ }).fill('foaf');
  await deletion.getByRole('button', { name: 'Delete foaf' }).click();
  await expect(deletion.getByText('Deleting foaf was refused')).toBeVisible();
  await deletion.getByRole('button', { name: 'Cancel' }).click();

  const dialog = await openCreate(page);
  await expect(dialog.getByText('Deleting foaf was refused')).toHaveCount(0);
});

for (const status of [201, 400, 401]) {
  test(`a late create ${status} cannot affect a replacement session's draft`, async ({ page }) => {
    // Exercise a response that reaches the client despite replacement and transport abort.
    await page.addInitScript(() => {
      const fetch = window.fetch.bind(window);
      window.fetch = (input, init) =>
        input === '/api/v1/datasets' && init?.method === 'POST'
          ? fetch(input, { ...init, signal: undefined })
          : fetch(input, init);
    });
    let csrfToken = 'original-session';
    const listed = Promise.withResolvers<void>();
    const recheck = Promise.withResolvers<void>();
    const release = Promise.withResolvers<void>();
    let reads = 0;
    let authReads = 0;
    await page.route('**/api/v1/auth/config', (route) =>
      route.fulfill({ json: { enabled: true, methods: ['password'] } }),
    );
    await page.route('**/api/v1/auth/me', (route) => {
      authReads++;
      return route.fulfill({
        json: {
          authEnabled: true,
          principal: { kind: 'user', name: 'sam' },
          method: 'session',
          csrfToken,
          server: ['server-admin'],
          datasets: { foaf: 'admin' },
          canMintTokens: false,
          logout: true,
        },
      });
    });
    await page.route(
      '**/api/v1/server/tasks',
      async (route) => {
        listed.resolve();
        await recheck.promise;
        return route.fulfill({ status: 401, json: { error: 'Unauthorized' } });
      },
      { times: 1 },
    );
    await page.route(catalog, async (route) => {
      if (route.request().method() === 'GET') {
        reads++;
        return route.continue();
      }
      await release.promise;
      return route.fulfill({
        status,
        json: status === 201 ? { name: 'former-draft' } : { error: 'Former draft refused' },
      });
    });

    try {
      await page.goto('/ui/datasets');
      await listed.promise;
      const dialog = await openCreate(page);
      await dialog.getByRole('radio', { name: 'In-memory' }).check();
      await dialog.getByRole('checkbox', { name: /Enable full-text search/ }).check();
      await dialog.getByRole('textbox', { name: 'Name' }).fill('former-draft');
      const sent = page.waitForRequest(
        (request) => request.url().endsWith('/api/v1/datasets') && request.method() === 'POST',
      );
      await dialog.getByRole('textbox', { name: 'Name' }).press('Enter');
      expect((await sent).headers()['x-sparkles-csrf']).toBe('original-session');

      const replacement = page.waitForResponse('**/api/v1/auth/me');
      csrfToken = 'replacement-session';
      recheck.resolve();
      expect((await (await replacement).json()).csrfToken).toBe('replacement-session');
      await expect(dialog).toBeHidden();

      const fresh = await openCreate(page);
      const name = fresh.getByRole('textbox', { name: 'Name' });
      await expect(name).toHaveValue('');
      await expect(fresh.getByRole('radio', { name: 'Persistent' })).toBeChecked();
      await expect(
        fresh.getByRole('checkbox', { name: /Enable full-text search/ }),
      ).not.toBeChecked();
      await name.fill('fresh-draft');
      const readsBeforeResponse = reads;
      const authReadsBeforeResponse = authReads;
      const response = page.waitForResponse(
        (candidate) =>
          candidate.url().endsWith('/api/v1/datasets') && candidate.request().method() === 'POST',
      );
      release.resolve();
      await (await response).finished();
      await page.evaluate(
        () =>
          new Promise<void>((resolve) =>
            requestAnimationFrame(() => requestAnimationFrame(() => resolve())),
          ),
      );

      await expect(fresh).toBeVisible();
      await expect(name).toBeFocused();
      await expect(name).toHaveValue('fresh-draft');
      await expect(fresh.getByRole('alert')).toHaveCount(0);
      await expect(page.getByText('Created dataset former-draft')).toHaveCount(0);
      expect(reads).toBe(readsBeforeResponse);
      expect(authReads).toBe(authReadsBeforeResponse);
    } finally {
      recheck.resolve();
      release.resolve();
    }
  });
}

test('a new dataset leads directly to its import controls', async ({ page }) => {
  await page.goto('/ui/datasets');
  const dialog = await openCreate(page);
  const dataset = `import-next-${crypto.randomUUID()}`;
  await dialog.getByRole('textbox', { name: 'Name' }).fill(dataset);
  await dialog.getByRole('button', { name: 'Create dataset' }).click();
  await page.getByRole('link', { name: `Import data into ${dataset}` }).click();
  await expect(page.locator('#upload')).toBeFocused();
  await expect(page.getByRole('textbox', { name: /Target graph/ }).first()).toBeVisible();
});
