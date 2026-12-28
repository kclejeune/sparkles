import { expect, test, type Page } from '@playwright/test';

const catalog = '**/api/v1/datasets';
const detail = '**/api/v1/datasets/recovery';
const dataset = { name: 'recovery', type: 'mem', quads: 0 };
const missing = { status: 404, json: { error: 'Dataset not found' } };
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

async function draft(page: Page) {
  const dialog = page.getByRole('dialog', { name: 'New dataset' });
  const name = dialog.getByRole('textbox', { name: 'Name' });
  const submit = dialog.getByRole('button', { name: 'Create dataset' });
  const check = dialog.getByRole('button', { name: 'Check for dataset' });
  const retry = dialog.getByRole('button', { name: 'Allow retry' });
  const cancel = dialog.getByRole('button', { name: 'Cancel' });
  const alert = dialog.getByRole('alert');
  async function open() {
    await page.getByRole('button', { name: 'New dataset', exact: true }).click();
    await name.fill('recovery');
  }
  async function blocked() {
    await expect(submit).toBeDisabled();
    await name.press('Enter');
    await dialog.locator('form').evaluate((form: HTMLFormElement) => form.requestSubmit());
    await expect(name).toBeEditable();
    await expect(dialog.getByRole('button', { name: 'Stop waiting' })).toHaveCount(0);
  }
  await page.goto('/ui/datasets');
  await open();
  return { dialog, name, submit, check, retry, cancel, alert, open, blocked };
}

test('an acknowledged name missing from every list can be checked and reused', async ({ page }) => {
  let posts = 0;
  let checks = 0;
  const refresh = Promise.withResolvers<void>();
  const release = Promise.withResolvers<void>();
  await page.route(catalog, async (route) => {
    if (route.request().method() === 'POST') {
      posts++;
      return route.fulfill({ status: 201, json: dataset });
    }
    if (posts === 1) {
      refresh.resolve();
      await release.promise;
    }
    return route.fulfill({ json: { datasets: posts === 2 ? [dataset] : [] } });
  });
  await page.route(detail, (route) =>
    ++checks === 1
      ? route.fulfill({ status: 503, json: { error: 'Try later' } })
      : route.fulfill(missing),
  );
  try {
    const form = await draft(page);
    await form.name.press('Enter');
    await refresh.promise;
    await form.open();
    await form.blocked();
    const empty = page.waitForResponse(catalog);
    release.resolve();
    await (await empty).finished();
    await expect(form.check).toBeVisible();
    await form.check.click();
    await expect(form.alert).toContainText('Try later');
    await form.blocked();
    await form.check.click();
    await expect(form.retry).toBeVisible();
    await form.blocked();
    expect(posts).toBe(1);
    await form.retry.click();
    await form.submit.click();
    await expect(page.getByRole('link', { name: 'recovery', exact: true })).toBeVisible();
    expect(posts).toBe(2);
  } finally {
    release.resolve();
  }
});

test('a successful keyboard check announces existence and permits rechecking after rollback', async ({
  page,
}) => {
  const refresh = Promise.withResolvers<void>();
  const release = Promise.withResolvers<void>();
  let found = false;
  await page.route(catalog, async (route) => {
    if (route.request().method() === 'POST') return route.abort();
    if (found) {
      refresh.resolve();
      await release.promise;
    }
    return route.fulfill({ json: { datasets: [] } });
  });
  await page.route(detail, (route) => {
    if (found) return route.fulfill(missing);
    found = true;
    return route.fulfill({ json: dataset });
  });
  try {
    const form = await draft(page);
    await form.name.press('Enter');
    await expect(form.alert).toContainText('outcome is unknown');
    await form.alert.focus();
    await page.keyboard.press('Tab');
    await expect(form.check).toBeFocused();
    await page.keyboard.press('Enter');
    await refresh.promise;
    await expect(form.dialog.locator(':focus')).toHaveCount(1);
    await expect(form.dialog.getByRole('status')).toContainText(/exists/);
    await expect(form.submit).toBeDisabled();
    await expect(form.cancel).toBeFocused();
    await page.keyboard.press('Shift+Tab');
    await expect(form.check).toBeFocused();
    await page.keyboard.press('Tab');
    await expect(form.cancel).toBeFocused();

    const empty = page.waitForResponse(catalog);
    release.resolve();
    await (await empty).finished();
    await form.check.click();
    await form.retry.click();
    await expect(form.name).toBeFocused();
    await expect(form.submit).toBeEnabled();
  } finally {
    release.resolve();
  }
});

// Use the real 201, opener and native close event. Reopen between removal of
// the dialog's open attribute and delivery of the previous opening's close.
function submitAndReopen(dialog: HTMLDialogElement) {
  return new Promise<{ trusted: boolean; open: boolean; hasCheck: boolean }>((resolve) => {
    const observer = new MutationObserver(() => {
      if (!dialog.open) {
        document.querySelector<HTMLButtonElement>('.page-head button[data-primary]')!.click();
        return;
      }
      observer.disconnect();
      const name = dialog.querySelector('input')!;
      name.value = 'recovery';
      name.dispatchEvent(new Event('input', { bubbles: true }));
    });
    observer.observe(dialog, { attributes: true, attributeFilter: ['open'] });
    dialog.addEventListener(
      'close',
      (event) =>
        resolve({
          trusted: event.isTrusted,
          open: dialog.open,
          hasCheck: dialog.innerText.includes('Check for dataset'),
        }),
      { once: true, capture: true },
    );
    dialog.querySelector('form')!.requestSubmit();
  });
}

for (const outcome of ['unknown', 'acknowledged', 'immediately reopened']) {
  test(`a token session cannot infer absence from a hidden ${outcome} name`, async ({ page }) => {
    await page.route('**/api/v1/auth/config', (route) =>
      route.fulfill({ json: { enabled: true, methods: ['token'] } }),
    );
    await page.route('**/api/v1/auth/me', (route) =>
      route.fulfill({
        json: { ...admin, principal: { kind: 'token', name: 'limited' }, tokenId: 'limited' },
      }),
    );
    let posts = 0;
    await page.route(catalog, (route) => {
      if (route.request().method() === 'GET')
        return route.fulfill({ json: { datasets: [{ ...dataset, name: 'foaf' }] } });
      posts++;
      return outcome === 'unknown' ? route.abort() : route.fulfill({ status: 201, json: dataset });
    });
    await page.route(detail, (route) => route.fulfill(missing));
    const form = await draft(page);
    if (outcome === 'immediately reopened') {
      const atClose = await form.dialog.evaluate(submitAndReopen);
      expect(atClose).toEqual({ trusted: true, open: true, hasCheck: true });
    } else {
      await form.name.press('Enter');
      if (outcome === 'acknowledged') await form.open();
    }
    await expect(form.check).toBeVisible();
    await form.check.click();
    await expect(form.alert).toContainText(/access|scope/);
    await expect(form.alert).not.toContainText('No dataset with this name was found');
    await expect(form.retry).toHaveCount(0);
    await form.blocked();
    expect(posts).toBe(1);
    if (outcome === 'immediately reopened') {
      // A close for the current opening must still tear down its content.
      await form.dialog.evaluate((dialog: HTMLDialogElement) => dialog.close());
      await expect(page.locator('#create-ds')).toHaveCount(0);
    }
  });
}

test('a 409 consumes only the retry and leaves the stopped create unresolved', async ({ page }) => {
  const release = Promise.withResolvers<void>();
  const started = Promise.withResolvers<void>();
  let posts = 0;
  await page.route(catalog, async (route) => {
    if (route.request().method() !== 'POST') return route.continue();
    if (++posts === 1) {
      started.resolve();
      await release.promise;
      return route.abort();
    }
    if (posts === 2)
      return route.fulfill({
        status: 409,
        headers: { 'X-Request-Id': 'refused-retry' },
        json: { error: 'Creation in progress' },
      });
    return route.fulfill({ status: 201, json: dataset });
  });
  await page.route(detail, (route) => route.fulfill(missing));
  try {
    const form = await draft(page);
    await form.name.press('Enter');
    await started.promise;
    await form.dialog.getByRole('button', { name: 'Stop waiting' }).click();
    await form.check.click();
    await form.retry.click();
    await form.name.press('Enter');
    await expect(form.alert).toContainText('Creation in progress');
    await expect(form.alert).toContainText('refused-retry');
    await expect(form.alert).toContainText('stopped waiting');
    await form.blocked();
    await form.cancel.click();
    await form.open();
    await expect(form.alert).toContainText('outcome is unknown');
    await form.blocked();
    await form.check.click();
    await form.retry.click();
    await expect(form.submit).toBeEnabled();
    await form.name.fill('another');
    await form.name.fill('recovery');
    await form.blocked();
    await form.check.click();
    await form.retry.click();
    await form.cancel.click();
    await form.open();
    await form.blocked();
    expect(posts).toBe(2);
    await form.check.click();
    await form.retry.click();
    await form.submit.click();
    await expect(form.dialog).toBeHidden();
    expect(posts).toBe(3);
  } finally {
    release.resolve();
  }
});

for (const caller of ['same', 'replaced', 'failed', 'empty']) {
  test(`a fast 401 stays dismissible but blocks creates until the caller recheck resolves (${caller})`, async ({
    page,
  }) => {
    const started = Promise.withResolvers<void>();
    const release = Promise.withResolvers<void>();
    let reads = 0;
    let posts = 0;
    await page.route('**/api/v1/auth/config', (route) =>
      route.fulfill({ json: { enabled: true, methods: ['password'] } }),
    );
    await page.route('**/api/v1/auth/me', async (route) => {
      if (++reads === 2) {
        started.resolve();
        await release.promise;
        if (caller === 'replaced')
          return route.fulfill({ json: { ...admin, csrfToken: 'replacement' } });
        if (caller === 'empty') return route.fulfill({ status: 503, json: { error: '' } });
        if (caller === 'failed')
          return route.fulfill({ status: 503, json: { error: 'Permissions unavailable' } });
      }
      return route.fulfill({ json: admin });
    });
    await page.route(catalog, (route) => {
      if (route.request().method() !== 'POST') return route.continue();
      posts++;
      return route.fulfill({ status: 401, json: { error: 'Write was refused' } });
    });
    try {
      const form = await draft(page);
      await form.name.press('Enter');
      await started.promise;
      await expect(form.alert).toContainText('Write was refused');
      await expect(form.cancel).toBeEnabled();
      await form.blocked();
      await form.cancel.click();
      await form.open();
      await form.blocked();
      release.resolve();
      if (caller === 'replaced') {
        await expect(form.dialog).toBeHidden();
        await page.getByRole('button', { name: 'New dataset', exact: true }).click();
        await expect(form.name).toHaveValue('');
      } else {
        if (caller === 'empty') {
          await expect(form.dialog.getByRole('status')).not.toContainText('Checking permissions');
          await form.name.press('Enter');
          await form.dialog
            .locator('form')
            .evaluate((form: HTMLFormElement) => form.requestSubmit());
          await expect(form.alert).toContainText(
            'Could not load permissions. The server did not provide an error message.',
          );
          expect(posts).toBe(1);
        }
        if (caller === 'failed' || caller === 'empty') {
          const retry = form.dialog.getByRole('button', { name: 'Retry loading permissions' });
          await expect(retry).toBeVisible();
          await form.blocked();
          await retry.click();
        }
        await expect(form.submit).toBeEnabled();
        await expect(form.name).toHaveValue('recovery');
      }
      expect(posts).toBe(1);
      expect(reads).toBe(caller === 'failed' || caller === 'empty' ? 3 : 2);
    } finally {
      release.resolve();
    }
  });
}

for (const caller of [
  'revoked',
  'unknown-revoked',
  'replaced',
  'stable',
  'listed',
  'failed',
  'edited',
  'catalog',
]) {
  test(`a 404 needs fresh permission to establish absence (${caller})`, async ({ page }) => {
    let posts = 0;
    let reads = 0;
    const release = Promise.withResolvers<void>();
    const releaseList = Promise.withResolvers<void>();
    await page.route('**/api/v1/auth/config', (route) =>
      route.fulfill({ json: { enabled: true, methods: ['password'] } }),
    );
    await page.route('**/api/v1/auth/me', async (route) => {
      if (++reads === 2) {
        await release.promise;
        if (caller.endsWith('revoked')) return route.fulfill({ json: { ...admin, server: [] } });
        if (caller === 'replaced')
          return route.fulfill({ json: { ...admin, csrfToken: 'replacement' } });
        if (caller === 'listed')
          return route.fulfill({ json: { ...admin, datasets: { recovery: 'admin' } } });
        if (caller === 'failed') return route.fulfill({ status: 503, json: { error: '' } });
      }
      return route.fulfill({ json: admin });
    });
    await page.route(catalog, async (route) => {
      if (route.request().method() === 'GET') {
        if (caller !== 'catalog' || !posts) return route.fulfill({ json: { datasets: [] } });
        await releaseList.promise;
        return route.fulfill({ json: { datasets: [dataset] } });
      }
      posts++;
      return caller === 'unknown-revoked'
        ? route.abort()
        : route.fulfill({ status: 201, json: dataset });
    });
    await page.route(detail, (route) => route.fulfill(missing));
    try {
      const form = await draft(page);
      await form.name.press('Enter');
      if (caller !== 'unknown-revoked') await form.open();
      await form.check.click();
      await expect(form.dialog.getByRole('status')).toContainText('Checking permissions');
      await expect(form.retry).toHaveCount(0);
      if (caller === 'catalog') {
        releaseList.resolve();
        await expect(
          form.dialog.getByText('A dataset with this name already exists.'),
        ).toBeVisible();
        await expect(form.cancel).toBeFocused();
      }
      if (caller === 'edited') {
        await form.name.fill('other');
        await form.name.fill('recovery');
      }
      release.resolve();
      if (caller.endsWith('revoked') || caller === 'replaced') {
        await expect(form.dialog).toBeHidden();
        const open = page.getByRole('button', { name: 'New dataset', exact: true });
        if (caller === 'replaced') {
          await open.click();
          await expect(form.name).toHaveValue('');
        } else await expect(open).toHaveCount(0);
      } else if (caller === 'catalog') {
        await expect(form.dialog.getByRole('status')).toContainText('exists');
        await expect(form.retry).toHaveCount(0);
        await expect(form.check).toHaveCount(0);
        await expect(form.cancel).toBeFocused();
        await form.blocked();
      } else if (caller === 'stable') {
        await expect(form.retry).toBeVisible();
        await form.blocked();
        await form.retry.click();
        await expect(form.submit).toBeEnabled();
      } else {
        if (caller === 'listed')
          await expect(form.dialog.getByRole('status')).toContainText('exists');
        if (caller === 'failed') {
          const retry = form.dialog.getByRole('button', { name: 'Retry loading permissions' });
          await expect(retry).toBeVisible();
          await expect(form.cancel).toBeFocused();
          await retry.click();
        }
        await expect(form.check).toBeEnabled();
        await expect(form.retry).toHaveCount(0);
        await form.blocked();
      }
      expect(posts).toBe(1);
      expect(reads).toBe(caller === 'failed' ? 3 : 2);
    } finally {
      releaseList.resolve();
      release.resolve();
    }
  });
}

for (const order of ['catalog first', 'detail first', 'focus moved']) {
  test(`catalog confirmation preserves dialog focus (${order})`, async ({ page }) => {
    const listed = Promise.withResolvers<void>();
    const checked = Promise.withResolvers<void>();
    const releaseList = Promise.withResolvers<void>();
    const releaseDetail = Promise.withResolvers<void>();
    let created = false;
    await page.route(catalog, async (route) => {
      if (route.request().method() === 'POST') {
        created = true;
        return route.fulfill({ status: 201, json: dataset });
      }
      if (!created) return route.fulfill({ json: { datasets: [] } });
      listed.resolve();
      await releaseList.promise;
      return route.fulfill({ json: { datasets: [dataset] } });
    });
    await page.route(detail, async (route) => {
      checked.resolve();
      await releaseDetail.promise;
      return route.fulfill({ json: dataset });
    });
    try {
      const form = await draft(page);
      await form.name.press('Enter');
      await listed.promise;
      await form.open();
      await form.alert.focus();
      await page.keyboard.press('Tab');
      await expect(form.check).toBeFocused();
      await page.keyboard.press('Enter');
      await checked.promise;
      if (order === 'detail first') {
        releaseDetail.resolve();
        await expect(form.cancel).toBeFocused();
        await page.keyboard.press('Shift+Tab');
        await expect(form.check).toBeFocused();
      } else if (order === 'focus moved') await form.name.focus();
      releaseList.resolve();
      await expect(form.dialog.getByText('A dataset with this name already exists.')).toBeVisible();
      const target = order === 'focus moved' ? form.name : form.cancel;
      await expect(target).toBeFocused();
      if (order !== 'detail first') {
        const response = page.waitForResponse(detail);
        releaseDetail.resolve();
        await (await response).finished();
        await expect(target).toBeFocused();
      }
      await expect(form.dialog.getByRole('status')).toContainText('exists');
      await expect(form.submit).toBeDisabled();
    } finally {
      releaseList.resolve();
      releaseDetail.resolve();
    }
  });
}

test('a failed permissions reload replaces the focused detail check safely', async ({ page }) => {
  let reads = 0;
  await page.route('**/api/v1/auth/config', (route) =>
    route.fulfill({ json: { enabled: true, methods: ['password'] } }),
  );
  await page.route('**/api/v1/auth/me', (route) =>
    ++reads === 2
      ? route.fulfill({ status: 503, json: { error: 'Permissions unavailable' } })
      : route.fulfill({ json: admin }),
  );
  await page.route(catalog, (route) =>
    route.request().method() === 'POST' ? route.abort() : route.continue(),
  );
  await page.route(detail, (route) => route.fulfill({ status: 401, json: { error: 'Refused' } }));
  const form = await draft(page);
  await form.name.press('Enter');
  await form.check.press('Enter');
  const retry = form.dialog.getByRole('button', { name: 'Retry loading permissions' });
  await expect(retry).toBeVisible();
  await expect(form.cancel).toBeFocused();
  await retry.click();
  await expect(form.check).toBeEnabled();
  await form.blocked();
});

for (const allowed of [false, true]) {
  test(`a later permissions reload retires ${allowed ? 'unused consent' : 'a focused retry'}`, async ({
    page,
  }) => {
    const release = Promise.withResolvers<void>();
    let posts = 0;
    let reads = 0;
    await page.route('**/api/v1/auth/config', (route) =>
      route.fulfill({ json: { enabled: true, methods: ['password'] } }),
    );
    await page.route('**/api/v1/auth/me', (route) => {
      reads++;
      return route.fulfill({ json: admin });
    });
    await page.route(
      '**/api/v1/server/tasks',
      async (route) => {
        await release.promise;
        return route.fulfill({ status: 401, json: { error: 'Refused' } });
      },
      { times: 1 },
    );
    await page.route(catalog, (route) => {
      if (route.request().method() === 'GET') return route.continue();
      posts++;
      return route.abort();
    });
    await page.route(detail, (route) => route.fulfill(missing));
    try {
      const form = await draft(page);
      await form.name.press('Enter');
      await form.check.click();
      if (allowed) {
        await form.retry.click();
        await expect(form.submit).toBeEnabled();
      } else await form.retry.focus();
      release.resolve();
      await expect.poll(() => reads).toBe(3);
      await expect(form.check).toBeEnabled();
      await expect(form.retry).toHaveCount(0);
      await expect(allowed ? form.name : form.cancel).toBeFocused();
      await form.blocked();
      expect(posts).toBe(1);
    } finally {
      release.resolve();
    }
  });
}
