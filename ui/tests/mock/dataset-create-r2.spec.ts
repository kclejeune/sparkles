import { expect, test, type Page } from '@playwright/test';

const catalog = '**/api/v1/datasets';
const recoveryDataset = { name: 'recovery', type: 'mem', quads: 0 };

async function openCreate(page: Page) {
  await page.getByRole('button', { name: 'New dataset', exact: true }).click();
  return page.getByRole('dialog', { name: 'New dataset' });
}

test('a stalled create can stop waiting and requires a checked, explicit retry', async ({
  page,
}) => {
  const started = Promise.withResolvers<void>();
  const release = Promise.withResolvers<void>();
  let posts = 0;
  let checks = 0;
  await page.route(catalog, async (route) => {
    if (route.request().method() !== 'POST') return route.continue();
    if (++posts === 1) {
      started.resolve();
      await release.promise;
      return route.abort();
    }
    return route.fulfill({ status: 400, json: { error: 'Retry received' } });
  });
  await page.route('**/api/v1/datasets/recovery', (route) => {
    checks++;
    return checks === 1
      ? route.fulfill({ status: 503, json: { error: 'Catalog unavailable' } })
      : route.fulfill({ status: 404, json: { error: 'Dataset not found' } });
  });

  try {
    await page.goto('/ui/datasets');
    let dialog = await openCreate(page);
    const name = dialog.getByRole('textbox', { name: 'Name' });
    await name.fill('recovery');
    await name.press('Enter');
    await started.promise;
    const stop = dialog.getByRole('button', { name: 'Stop waiting', exact: true });
    await expect(stop).toBeEnabled({ timeout: 3000 });
    await page.keyboard.press('Tab');
    await expect(stop).toBeFocused();
    const interrupted = page.waitForEvent(
      'requestfailed',
      (request) => request.url().endsWith('/api/v1/datasets') && request.method() === 'POST',
    );
    await page.keyboard.press('Enter');
    await interrupted;
    await expect(dialog.getByRole('alert')).toContainText(/outcome is unknown/i);
    await expect(name).toBeEditable();
    await expect(name).toHaveValue('recovery');
    await expect(dialog.getByRole('button', { name: 'Create dataset' })).toBeDisabled();
    await dialog.getByRole('button', { name: 'Cancel' }).click();

    dialog = await openCreate(page);
    await expect(dialog.getByRole('button', { name: 'Create dataset' })).toBeDisabled();
    await dialog.getByRole('button', { name: 'Cancel' }).click();
    await page.getByRole('link', { name: 'foaf', exact: true }).click();
    await expect(page).toHaveURL(/\/datasets\/foaf$/);
    await page.goBack();
    await expect(page).toHaveURL(/\/datasets$/);

    dialog = await openCreate(page);
    await name.fill('recovery');
    await expect(dialog.getByRole('button', { name: 'Create dataset' })).toBeDisabled();
    await dialog.locator('form').evaluate((form: HTMLFormElement) => form.requestSubmit());
    expect(posts).toBe(1);
    await dialog.getByRole('button', { name: 'Check for dataset' }).click();
    await expect(dialog.getByRole('alert')).toContainText('Catalog unavailable');
    await expect(dialog.getByRole('button', { name: 'Create dataset' })).toBeDisabled();
    await dialog.getByRole('button', { name: 'Check for dataset' }).click();
    await expect(dialog.getByRole('alert')).toContainText('may still complete');
    await expect(dialog.getByRole('button', { name: 'Create dataset' })).toBeDisabled();
    await dialog.getByRole('button', { name: 'Allow retry' }).click();
    await dialog.getByRole('button', { name: 'Create dataset' }).click();
    await expect(dialog.getByRole('alert')).toContainText('Retry received');
    expect(posts).toBe(2);
  } finally {
    release.resolve();
  }
});

test('an acknowledged name stays protected until the catalog observes it', async ({ page }) => {
  const refreshing = Promise.withResolvers<void>();
  const releaseRefresh = Promise.withResolvers<void>();
  const releaseOldCatalog = Promise.withResolvers<void>();
  let olderReadHeld = false;
  let posts = 0;
  let exists = false;
  await page.route(catalog, async (route) => {
    if (route.request().method() === 'POST') {
      posts++;
      exists = true;
      return route.fulfill({ status: 201, json: recoveryDataset });
    }
    if (!posts) {
      if (olderReadHeld) return route.fulfill({ json: { datasets: [] } });
      olderReadHeld = true;
      await releaseOldCatalog.promise;
      return route.fulfill({ headers: { 'X-Test-Catalog': 'older' }, json: { datasets: [] } });
    }
    refreshing.resolve();
    await releaseRefresh.promise;
    return route.fulfill({ json: { datasets: exists ? [recoveryDataset] : [] } });
  });
  await page.route('**/api/v1/datasets/recovery', async (route) => {
    if (route.request().method() !== 'DELETE') return route.continue();
    exists = false;
    return route.fulfill({ status: 204 });
  });

  try {
    await page.goto('/ui/datasets');
    const dialog = await openCreate(page);
    const name = dialog.getByRole('textbox', { name: 'Name' });
    await name.fill('recovery');
    await name.press('Enter');
    await refreshing.promise;
    await expect(dialog).toBeHidden();

    await openCreate(page);
    await name.fill('recovery');
    const submit = dialog.getByRole('button', { name: 'Create dataset' });
    await expect(submit).toBeDisabled({ timeout: 3000 });
    await name.press('Enter');
    await dialog.locator('form').evaluate((form: HTMLFormElement) => form.requestSubmit());
    expect(posts).toBe(1);

    releaseRefresh.resolve();
    await expect(dialog.getByText('A dataset with this name already exists.')).toBeVisible();
    await dialog.getByRole('button', { name: 'Cancel' }).click();
    const row = page.getByRole('link', { name: 'recovery', exact: true });
    await expect(row).toBeVisible();
    const oldResponse = page.waitForResponse(
      (response) => response.headers()['x-test-catalog'] === 'older',
    );
    releaseOldCatalog.resolve();
    await (await oldResponse).finished();
    await page.waitForLoadState('networkidle');
    await expect(row).toBeVisible();
    await page.getByRole('button', { name: 'Delete recovery' }).click();
    const deletion = page.getByRole('dialog', { name: 'Delete dataset?' });
    await deletion.getByRole('textbox').fill('recovery');
    await deletion.getByRole('button', { name: 'Delete recovery' }).click();
    await expect(page.getByRole('link', { name: 'recovery', exact: true })).toHaveCount(0);

    await openCreate(page);
    await name.fill('recovery');
    await expect(submit).toBeEnabled();
    expect(posts).toBe(1);
  } finally {
    releaseRefresh.resolve();
    releaseOldCatalog.resolve();
  }
});

for (const admin of [true, false]) {
  test(`auth startup recovers the palette intent for a ${admin ? 'server admin' : 'reader'}`, async ({
    page,
  }) => {
    let configs = 0;
    await page.route('**/api/v1/auth/config', (route) =>
      ++configs === 1
        ? route.fulfill({ status: 503, json: { error: 'Auth temporarily unavailable' } })
        : route.fulfill({ json: { enabled: true, methods: ['password'] } }),
    );
    await page.route('**/api/v1/auth/me', (route) =>
      route.fulfill({
        json: {
          authEnabled: true,
          principal: { kind: 'user', name: 'sam' },
          method: 'session',
          csrfToken: 'session',
          server: admin ? ['server-admin'] : [],
          datasets: { foaf: 'read' },
          canMintTokens: false,
          logout: true,
        },
      }),
    );
    await page.goto('/ui/datasets?new=1');
    await expect(page.getByText('Auth temporarily unavailable')).toBeVisible({ timeout: 3000 });
    await expect(page).toHaveURL(/\?new=1$/);
    await expect(page.getByRole('dialog')).toHaveCount(0);
    await page.getByRole('button', { name: 'Retry loading permissions' }).click();

    const dialog = page.getByRole('dialog', { name: 'New dataset' });
    await expect(page).toHaveURL(/\/ui\/datasets$/);
    if (admin) {
      await expect(dialog.getByRole('textbox', { name: 'Name' })).toBeFocused();
    } else {
      await expect(dialog).toHaveCount(0);
      await expect(page.getByRole('button', { name: 'New dataset' })).toHaveCount(0);
    }
    expect(configs).toBe(2);
  });
}

test('a short mobile sheet shows the refusal without moving keyboard focus', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 320 });
  await page.route(catalog, (route) =>
    route.request().method() === 'POST'
      ? route.fulfill({
          status: 400,
          headers: { 'X-Request-Id': 'create-mobile' },
          json: { error: 'Choose a different name' },
        })
      : route.continue(),
  );
  await page.goto('/ui/datasets');
  const dialog = await openCreate(page);
  const name = dialog.getByRole('textbox', { name: 'Name' });
  await name.fill('recovery');
  await name.press('Enter');

  const alert = dialog.getByRole('alert');
  await expect(alert).toContainText('create-mobile');
  await expect(alert).toBeInViewport({ ratio: 0.5, timeout: 3000 });
  await expect(name).toBeFocused();
  await expect(name).toHaveValue('recovery');
});

test('a slow 401 body triggers one caller recheck', async ({ page }) => {
  await page.addInitScript(() => {
    const fetch = window.fetch.bind(window);
    window.fetch = (input, init) => {
      if (input !== '/api/v1/datasets' || init?.method !== 'POST') return fetch(input, init);
      const body = new ReadableStream({
        start(controller) {
          document.addEventListener(
            'finish-create-refusal',
            () => {
              controller.enqueue(new TextEncoder().encode('{"error":"Write was refused"}'));
              controller.close();
            },
            { once: true },
          );
        },
      });
      return Promise.resolve(new Response(body, { status: 401 }));
    };
  });

  let rechecks = 0;
  const rechecked = Promise.withResolvers<void>();
  await page.route('**/api/v1/auth/config', (route) =>
    route.fulfill({ json: { enabled: true, methods: ['password'] } }),
  );
  await page.route('**/api/v1/auth/me', async (route) => {
    rechecks++;
    await route.fulfill({
      json: {
        authEnabled: true,
        principal: { kind: 'user', name: 'sam' },
        method: 'session',
        csrfToken: 'session',
        server: ['server-admin'],
        datasets: { foaf: 'admin' },
        canMintTokens: false,
        logout: true,
      },
    });
    if (rechecks === 2) rechecked.resolve();
  });

  await page.goto('/ui/datasets');
  const dialog = await openCreate(page);
  const name = dialog.getByRole('textbox', { name: 'Name' });
  await name.fill('recovery');
  await name.press('Enter');
  await rechecked.promise;
  // The browser finishes the first auth recheck before the POST body completes.
  await page.waitForLoadState('networkidle');
  await page.evaluate(() => document.dispatchEvent(new Event('finish-create-refusal')));
  await expect(dialog.getByRole('alert')).toContainText('Write was refused');
  await expect(name).toBeEditable();
  await expect(name).toHaveValue('recovery');
  expect(rechecks).toBe(2);
});
