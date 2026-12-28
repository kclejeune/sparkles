// The demo datasets of the Datasets page against the mock: loading into a new dataset and
// opening a starter query, the confirmation before an existing dataset is added to or
// replaced, refused and lost requests, stopping a load, and callers who may not load.

import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import { expectNoSidewaysScroll } from '../phone';

const dialogOf = (page: Page) => page.getByRole('dialog', { name: 'Load a demo dataset' });

async function openDemos(page: Page, query = '') {
  await page.goto(`/ui/datasets${query}`);
  if (!query) await page.getByRole('button', { name: 'Load a demo dataset' }).click();
  const dialog = dialogOf(page);
  await expect(dialog).toBeVisible();
  return dialog;
}

const nameField = (page: Page) => dialogOf(page).getByRole('textbox', { name: 'Name' });
const loadButton = (page: Page) => dialogOf(page).getByRole('button', { name: 'Load demo data' });

/** The line that says how a load ended. */
const resultOf = (page: Page) =>
  dialogOf(page)
    .getByRole('status')
    .filter({ hasText: /loaded/ });

/** An own dataset with two quads, for a test that writes to an existing one. */
async function seed(request: APIRequestContext, name: string) {
  const made = await request.post('/api/v1/datasets', { data: { dbName: name, dbType: 'mem' } });
  expect([201, 409]).toContain(made.status());
  const put = await request.put(`/${name}/data`, {
    headers: { 'Content-Type': 'text/turtle' },
    data: '<urn:own:a> <urn:own:p> 1 , 2 .',
  });
  expect(put.status()).toBe(200);
}

// the mock keeps its state for the tests that run after these
test.afterEach(async ({ request }) => {
  const { datasets } = await (await request.get('/api/v1/datasets')).json();
  for (const { name } of datasets as { name: string }[])
    if (/^demo-|-demo(-\d+)?$/.test(name)) await request.delete(`/api/v1/datasets/${name}`);
});

const quads = async (request: APIRequestContext, name: string) =>
  (await (await request.get(`/api/v1/datasets/${name}`)).json()).quads as number;

async function chooseExisting(page: Page, name: string) {
  const dialog = dialogOf(page);
  await dialog.getByRole('radio', { name: 'An existing dataset' }).check({ force: true });
  await dialog.getByRole('combobox', { name: 'Dataset' }).selectOption(name);
  await expect(dialog.getByText(new RegExp(`${name} holds`))).toBeVisible();
}

test('a demo loads into a new dataset and opens a starter query', async ({ page, request }) => {
  const dialog = await openDemos(page);
  await expect(dialog.getByRole('radio', { name: /^Service operations/ })).toBeChecked();
  await expect(nameField(page)).toHaveValue('ops-demo');
  await loadButton(page).click();

  const result = resultOf(page);
  await expect(result).toContainText('is loaded. Commit 1 added 71 quads to ops-demo');
  await expect(result).toBeFocused();
  expect(await quads(request, 'ops-demo')).toBe(71);
  await expect(
    dialog.getByRole('link', { name: 'See what is known about Billing' }),
  ).toHaveAttribute(
    'href',
    '/ui/explore?ds=ops-demo&iri=https%3A%2F%2Fops.example%2Fbilling&view=memory',
  );

  await dialog
    .getByRole('button', { name: 'Open starter query: Services exposed to the advisory' })
    .click();
  await expect(page).toHaveURL(/\/ui\/query/);
  await expect(
    page.getByRole('tab', { name: 'Services exposed to the advisory', selected: true }),
  ).toBeVisible();
  await expect(page.locator('.cm-content').first()).toContainText('ops:cve-2026-1042');
  await page.getByRole('button', { name: /^Run/ }).first().click();
  await expect(page.getByText('Webhooks', { exact: true })).toBeVisible();

  // the name is taken now, so the next load of the same demo is offered another
  await openDemos(page, '?demo=ops-demo');
  await expect(nameField(page)).toHaveValue('ops-demo-2');
});

test('a link opens the named demo once, and each demo names its dataset', async ({ page }) => {
  const dialog = await openDemos(page, '?demo=geo-demo');
  await expect(page).toHaveURL(/\/ui\/datasets$/);
  await expect(dialog.getByRole('radio', { name: /^Geospatial network/ })).toBeChecked();
  await expect(nameField(page)).toHaveValue('geo-demo');
  await dialog.getByRole('radio', { name: /^Document question/ }).check();
  await expect(nameField(page)).toHaveValue('docqa-demo');
  await nameField(page).fill('foaf');
  await expect(dialog).toContainText('A dataset with this name already exists');
  await expect(loadButton(page)).toBeDisabled();
});

test('adding to a dataset with data needs consent and keeps that data', async ({
  page,
  request,
}) => {
  await seed(request, 'demo-append');
  const dialog = await openDemos(page, '?demo=docqa-demo');
  await chooseExisting(page, 'demo-append');
  await expect(dialog).toContainText('demo-append holds 2 quads at commit');
  await expect(loadButton(page)).toBeDisabled();
  await dialog.getByRole('checkbox', { name: /Add 26 demo quads to the 2/ }).check();
  await loadButton(page).click();
  await expect(resultOf(page)).toContainText('added 26 quads to demo-append');
  await expect(dialog).toContainText('needs full-text search, which demo-append does not have');
  expect(await quads(request, 'demo-append')).toBe(28);

  // the same demo again: it has no blank nodes, so nothing is new
  await dialog.getByRole('button', { name: 'Load another' }).click();
  await expect(dialog).toContainText('demo-append holds 28 quads');
  await dialog.getByRole('checkbox', { name: /Add 26 demo quads/ }).check();
  await loadButton(page).click();
  await expect(resultOf(page)).toContainText('was already loaded');
});

test('replacing needs the typed name, and refuses data it did not show', async ({
  page,
  request,
}) => {
  await seed(request, 'demo-replace');
  const dialog = await openDemos(page, '?demo=geo-demo');
  await chooseExisting(page, 'demo-replace');
  await dialog.getByRole('radio', { name: 'Replace all of it' }).check({ force: true });
  await expect(dialog).toContainText('This removes all 2 quads of demo-replace, in every graph.');
  const replace = dialog.getByRole('button', { name: 'Replace with demo data' });
  const confirm = dialog.getByRole('textbox', { name: 'Type demo-replace to confirm' });
  await confirm.fill('demo');
  await expect(replace).toBeDisabled();
  await confirm.fill('demo-replace');

  // someone else writes after the dialog read the dataset
  const other = await request.post('/demo-replace/update', {
    headers: { 'Content-Type': 'application/sparql-update' },
    data: 'INSERT DATA { <urn:own:b> <urn:own:p> 3 }',
  });
  expect(other.ok()).toBe(true);
  await replace.click();
  await expect(dialog.getByRole('alert')).toContainText('No data was loaded into demo-replace.');
  await expect(dialog.getByRole('alert')).toContainText('changed after its contents were shown');
  expect(await quads(request, 'demo-replace')).toBe(3);

  // the dialog has read it again, and asks again
  await expect(dialog).toContainText('This removes all 3 quads');
  await expect(replace).toBeDisabled();
  await confirm.fill('demo-replace');
  await replace.click();
  await expect(resultOf(page)).toContainText('replaced everything in demo-replace');
  expect(await quads(request, 'demo-replace')).toBe(32);
});

test('a refused upload keeps the new dataset and can be tried again', async ({ page, request }) => {
  let refuse = true;
  await page.route('**/demo-retry/upload**', (route) =>
    refuse
      ? route.fulfill({
          status: 422,
          headers: { 'X-Request-Id': 'load-r1' },
          json: { error: 'The write breaks a shape' },
        })
      : route.continue(),
  );
  const dialog = await openDemos(page, '?demo=bio-demo');
  await nameField(page).fill('demo-retry');
  await loadButton(page).click();
  const alert = dialog.getByRole('alert');
  await expect(alert).toContainText('No data was loaded into demo-retry.');
  await expect(alert).toContainText('The write breaks a shape');
  await expect(alert).toContainText('demo-retry was created');
  await expect(alert).toContainText('load-r1');
  expect(await quads(request, 'demo-retry')).toBe(0);

  // the retry goes to the dataset that exists now, which is empty and needs no consent
  await expect(dialog.getByRole('combobox', { name: 'Dataset' })).toHaveValue('demo-retry');
  refuse = false;
  await loadButton(page).click();
  await expect(resultOf(page)).toContainText('added 60 quads to demo-retry');
});

test('a refused or lost create is reported and sends no data', async ({ page }) => {
  let status = 409;
  let uploads = 0;
  await page.route('**/demo-lost*/upload**', (route) => (uploads++, route.abort()));
  await page.route('**/api/v1/datasets', (route) =>
    route.request().method() === 'POST'
      ? route.fulfill({ status, json: { error: `create ${status}` } })
      : route.continue(),
  );
  const dialog = await openDemos(page);
  const alert = dialog.getByRole('alert');
  await nameField(page).fill('demo-lost');
  await loadButton(page).click();
  await expect(alert).toContainText('Could not create demo-lost. create 409');
  status = 503;
  await loadButton(page).click();
  await expect(alert).toContainText('It is not known whether demo-lost was created.');
  // the name stays guarded, here and in the New dataset dialog
  await expect(loadButton(page)).toBeDisabled();
  await expect(dialog).toContainText(
    'An earlier request to create this dataset may still complete',
  );
  await nameField(page).fill('demo-lost-2');
  await expect(loadButton(page)).toBeEnabled();
  expect(uploads).toBe(0);
});

test('a load blocks a second one and can be stopped', async ({ page, request }) => {
  const started = Promise.withResolvers<void>();
  const release = Promise.withResolvers<void>();
  let uploads = 0;
  await page.route('**/demo-stop/upload**', async (route) => {
    uploads++;
    started.resolve();
    await release.promise;
    await route.abort().catch(() => {});
  });
  try {
    const dialog = await openDemos(page, '?demo=geo-demo');
    await nameField(page).fill('demo-stop');
    await dialog.locator('form').evaluate((form: HTMLFormElement) => {
      form.requestSubmit();
      form.requestSubmit();
    });
    await started.promise;
    await expect(dialog.getByText('Loading the data…')).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(dialog).toBeVisible();
    await expect(dialog.getByRole('button', { name: 'Cancel' })).toBeDisabled();
    await dialog.getByRole('button', { name: 'Stop waiting' }).click();
    const alert = dialog.getByRole('alert');
    await expect(alert).toContainText(
      'It is not known whether the data was loaded into demo-stop.',
    );
    await expect(alert).toContainText('Check its quad count');
    await expect(dialog).toContainText('demo-stop holds 0 quads');
    expect(uploads).toBe(1);
    expect(await quads(request, 'demo-stop')).toBe(0);
    await dialog.getByRole('button', { name: 'Cancel' }).click();
    await expect(dialog).toBeHidden();
  } finally {
    release.resolve();
  }
});

test('a new dataset that was replaced before the upload gets no data', async ({
  page,
  request,
}) => {
  let uploads = 0;
  await page.route('**/demo-swap/upload**', (route) => (uploads++, route.continue()));
  let swapped = false;
  await page.route('**/api/v1/datasets/demo-swap/branches', async (route) => {
    if (!swapped) {
      swapped = true;
      // the same name, also empty and at commit 0, but another dataset
      expect((await request.delete('/api/v1/datasets/demo-swap')).ok()).toBe(true);
      const data = { dbName: 'demo-swap', dbType: 'mem' };
      expect((await request.post('/api/v1/datasets', { data })).status()).toBe(201);
    }
    await route.continue();
  });
  const dialog = await openDemos(page);
  await nameField(page).fill('demo-swap');
  await loadButton(page).click();
  const alert = dialog.getByRole('alert');
  await expect(alert).toContainText('No data was loaded into demo-swap.');
  await expect(alert).toContainText('Another dataset has taken the name');
  expect(uploads).toBe(0);
  expect(await quads(request, 'demo-swap')).toBe(0);
});

test('a new dataset that is gone again leaves the dialog on a new dataset', async ({
  page,
  request,
}) => {
  await page.route('**/api/v1/datasets/demo-gone/branches', async (route) => {
    await request.delete('/api/v1/datasets/demo-gone');
    await route.continue();
  });
  const dialog = await openDemos(page);
  await nameField(page).fill('demo-gone');
  await loadButton(page).click();
  await expect(dialog.getByRole('alert')).toContainText('No data was loaded into demo-gone.');
  await expect(dialog.getByRole('radio', { name: 'A new dataset' })).toBeChecked();
  await expect(nameField(page)).toHaveValue('ops-demo');
  await nameField(page).fill('demo-gone');
  await expect(loadButton(page)).toBeEnabled();
});

test('contents read from two different datasets are not offered', async ({ page, request }) => {
  await seed(request, 'demo-mixed');
  let mix: object = { id: 'b8c1f1c2-3f0e-4b8e-9d55-0f4e6f3f7a10' };
  await page.route('**/api/v1/datasets/demo-mixed', async (route) => {
    const response = await route.fetch();
    return route.fulfill({ response, json: { ...(await response.json()), ...mix } });
  });
  const dialog = await openDemos(page);
  await dialog.getByRole('radio', { name: 'An existing dataset' }).check({ force: true });
  await dialog.getByRole('combobox', { name: 'Dataset' }).selectOption('demo-mixed');
  const alert = dialog.getByRole('alert');
  await expect(alert).toContainText('The dataset changed while it was being read.');
  await expect(loadButton(page)).toBeDisabled();
  mix = { quads: null };
  await dialog.getByRole('button', { name: 'Read it again' }).click();
  await expect(alert).toContainText('did not report how many quads');
  mix = {};
  await dialog.getByRole('button', { name: 'Read it again' }).click();
  await expect(dialog).toContainText('demo-mixed holds 2 quads');
});

test('a choice to replace does not carry over to another dataset', async ({ page, request }) => {
  await seed(request, 'demo-full');
  await seed(request, 'demo-other');
  const made = await request.post('/api/v1/datasets', {
    data: { dbName: 'demo-empty', dbType: 'mem' },
  });
  expect(made.status()).toBe(201);
  const writes: string[] = [];
  page.on('request', (r) => {
    if (/\/demo-empty\/(data|upload)/.test(r.url())) writes.push(r.method());
  });
  const dialog = await openDemos(page, '?demo=geo-demo');
  await chooseExisting(page, 'demo-full');
  await dialog.getByRole('radio', { name: 'Replace all of it' }).check({ force: true });
  await chooseExisting(page, 'demo-other');
  await expect(dialog.getByRole('radio', { name: 'Keep it and add' })).toBeChecked();
  await dialog.getByRole('radio', { name: 'Replace all of it' }).check({ force: true });
  await chooseExisting(page, 'demo-empty');
  await loadButton(page).click();
  await expect(resultOf(page)).toContainText('added 32 quads to demo-empty');
  expect(writes).toEqual(['POST']);
});

test('emptying a dataset that was to be replaced leaves an ordinary load', async ({
  page,
  request,
}) => {
  await seed(request, 'demo-drained');
  const writes: string[] = [];
  page.on('request', (r) => {
    if (/\/demo-drained\/(data|upload)/.test(r.url())) writes.push(r.method());
  });
  const dialog = await openDemos(page, '?demo=geo-demo');
  await chooseExisting(page, 'demo-drained');
  await dialog.getByRole('radio', { name: 'Replace all of it' }).check({ force: true });
  await dialog.getByRole('textbox', { name: 'Type demo-drained to confirm' }).fill('demo-drained');
  const drain = await request.post('/demo-drained/update', {
    headers: { 'Content-Type': 'application/sparql-update' },
    data: 'DELETE WHERE { ?s ?p ?o }',
  });
  expect(drain.ok()).toBe(true);
  await dialog.getByRole('button', { name: 'Replace with demo data' }).click();
  await expect(dialog).toContainText('demo-drained holds 0 quads');
  await loadButton(page).click();
  await expect(resultOf(page)).toContainText('added 32 quads to demo-drained');
  expect(writes).toEqual(['PUT', 'POST']);
});

test('the outcome does not wait for the dataset list', async ({ page, request }) => {
  const release = Promise.withResolvers<void>();
  let hang = false;
  let refuse = true;
  await page.route('**/api/v1/datasets', async (route) => {
    if (hang && route.request().method() === 'GET') await release.promise;
    await route.continue().catch(() => {});
  });
  await page.route('**/demo-slow/upload**', (route) =>
    refuse ? route.fulfill({ status: 422, json: { error: 'No' } }) : route.continue(),
  );
  try {
    const dialog = await openDemos(page);
    await expect(loadButton(page)).toBeEnabled();
    hang = true;
    await nameField(page).fill('demo-slow');
    await loadButton(page).click();
    await expect(dialog.getByRole('alert')).toContainText('No data was loaded into demo-slow.');
    await expect(dialog.getByRole('button', { name: 'Cancel' })).toBeEnabled();
    // the created dataset can be loaded into although the list does not show it
    await expect(dialog.getByRole('combobox', { name: 'Dataset' })).toHaveValue('demo-slow');
    refuse = false;
    await loadButton(page).click();
    await expect(resultOf(page)).toContainText('added 71 quads to demo-slow');
    expect(await quads(request, 'demo-slow')).toBe(71);

    // a list that arrives late changes nothing that was chosen since
    await dialog.getByRole('button', { name: 'Load another' }).click();
    await dialog.getByRole('radio', { name: 'A new dataset' }).check({ force: true });
    await nameField(page).fill('demo-slow');
    await expect(dialog).toContainText('A dataset with this name already exists');
    await nameField(page).fill('demo-mine');
    const listed = page.waitForResponse((r) => r.url().endsWith('/api/v1/datasets'));
    hang = false;
    release.resolve();
    await listed;
    await expect(nameField(page)).toHaveValue('demo-mine');
    await expect(dialog.getByRole('alert')).toHaveCount(0);
    await expect(loadButton(page)).toBeEnabled();
  } finally {
    release.resolve();
  }
});

for (const listed of [false, true])
  test(`a late dataset list ${listed ? 'with' : 'without'} the old dataset keeps a newer create outcome`, async ({
    page,
    request,
  }) => {
    const fetched = Promise.withResolvers<void>();
    const release = Promise.withResolvers<void>();
    let hang = false;
    let lose = false;
    await page.route('**/api/v1/datasets', async (route) => {
      if (route.request().method() === 'POST')
        return lose
          ? route.fulfill({ status: 503, json: { error: 'create lost' } })
          : route.continue();
      if (!hang) return route.continue();
      const response = await route.fetch();
      const body = await response.json();
      fetched.resolve();
      await release.promise;
      // the marker row shows when the list has arrived
      const datasets = body.datasets.filter(
        (d: { name: string }) => listed || d.name !== 'demo-late',
      );
      datasets.push({ ...datasets[0], name: 'late-marker' });
      return route.fulfill({ response, json: { ...body, datasets } }).catch(() => {});
    });
    try {
      const demos = await openDemos(page);
      await expect(loadButton(page)).toBeEnabled();
      hang = true;
      await nameField(page).fill('demo-late');
      await loadButton(page).click();
      await expect(resultOf(page)).toContainText('added 71 quads to demo-late');
      await page.keyboard.press('Escape');
      await expect(demos).toBeHidden();

      await fetched.promise;
      // the dataset goes away, and an authorized retry of its name has no known outcome
      expect((await request.delete('/api/v1/datasets/demo-late')).ok()).toBe(true);
      await page.getByRole('button', { name: 'New dataset', exact: true }).click();
      const dialog = page.getByRole('dialog', { name: 'New dataset' });
      await dialog.getByRole('textbox', { name: 'Name' }).fill('demo-late');
      await expect(dialog).toContainText('The server previously confirmed this dataset.');
      await dialog.getByRole('button', { name: 'Check for dataset' }).click();
      await dialog.getByRole('button', { name: 'Allow retry' }).click();
      lose = true;
      await dialog.getByRole('button', { name: 'Create dataset' }).click();
      await expect(dialog).toContainText('Dataset creation outcome is unknown.');

      hang = false;
      release.resolve();
      const row = (name: string) => page.locator('tr', { hasText: name });
      await expect(row('late-marker')).toHaveCount(1);
      await expect(row('demo-late')).toHaveCount(listed ? 1 : 0);
      if (listed) {
        // the old row is all the page can show until a newer list lacks the name
        await expect(dialog.getByRole('button', { name: 'Create dataset' })).toBeDisabled();
        await dialog.getByRole('button', { name: 'Cancel' }).click();
        await page.getByRole('button', { name: 'Refresh', exact: true }).click();
        await expect(row('demo-late')).toHaveCount(0);
        await page.getByRole('button', { name: 'New dataset', exact: true }).click();
        await dialog.getByRole('textbox', { name: 'Name' }).fill('demo-late');
      }
      await expect(dialog).toContainText('Dataset creation outcome is unknown.');
      await expect(dialog).toContainText('create lost');
      await expect(dialog.getByRole('button', { name: 'Check for dataset' })).toBeVisible();
      await expect(dialog.getByRole('button', { name: 'Create dataset' })).toBeDisabled();
    } finally {
      release.resolve();
    }
  });

test('a reader sees the demos and why none can be loaded', async ({ page, context, baseURL }) => {
  await context.addCookies([{ name: 'mock-principal', value: 'kim', url: baseURL! }]);
  const dialog = await openDemos(page);
  await expect(dialog).toContainText('your account has neither');
  await expect(dialog.getByRole('radio', { name: /^Geospatial network/ })).toBeVisible();
  await expect(loadButton(page)).toBeDisabled();
  await expect(dialog.getByRole('radio', { name: 'A new dataset' })).toHaveCount(0);
});

test('a writer who cannot create loads into a writable dataset only', async ({ page, request }) => {
  await seed(request, 'demo-writer');
  await page.route('**/api/v1/auth/me', (route) =>
    route.fulfill({
      json: {
        authEnabled: true,
        principal: { kind: 'user', name: 'kim' },
        method: 'session',
        server: [],
        datasets: { 'demo-writer': 'write', foaf: 'read' },
        canMintTokens: false,
        logout: false,
      },
    }),
  );
  const dialog = await openDemos(page);
  await expect(dialog).toContainText('Only a server administrator can create a dataset.');
  await expect(dialog.getByRole('radio', { name: 'A new dataset' })).toBeDisabled();
  await expect(dialog.getByRole('combobox', { name: 'Dataset' }).locator('option')).toHaveText([
    'demo-writer',
  ]);
});

test('a read-only server says so', async ({ page }) => {
  await page.route('**/api/v1/server', async (route) => {
    const response = await route.fetch();
    return route.fulfill({ response, json: { ...(await response.json()), readOnly: true } });
  });
  const dialog = await openDemos(page);
  await expect(dialog).toContainText('This server is read-only');
  await expect(loadButton(page)).toBeDisabled();
});

test('nothing can be loaded until the server has said that it accepts writes', async ({ page }) => {
  let replies = 0;
  const release = Promise.withResolvers<void>();
  await page.route('**/api/v1/server', async (route) => {
    if (++replies === 1) {
      await release.promise;
      return route.fulfill({ status: 503, json: { error: 'starting' } });
    }
    return route.continue();
  });
  try {
    const dialog = await openDemos(page);
    await expect(dialog).toContainText('Checking whether this server accepts writes');
    await expect(loadButton(page)).toBeDisabled();
    release.resolve();
    await expect(dialog).toContainText('Could not check whether this server accepts writes.');
    await expect(loadButton(page)).toBeDisabled();
    await dialog.getByRole('button', { name: 'Try again' }).click();
    await expect(loadButton(page)).toBeEnabled();
    expect(replies).toBe(2);
  } finally {
    release.resolve();
  }
});

test('the choices are separate radio groups', async ({ page, request }) => {
  await seed(request, 'demo-groups');
  const dialog = await openDemos(page);
  const names = (group: string) =>
    dialog
      .getByRole('radiogroup', { name: group })
      .getByRole('radio')
      .evaluateAll((els) => els.map((el) => (el as HTMLInputElement).name));
  await expect(loadButton(page)).toBeEnabled();
  expect(await names('Load into')).toEqual(['demo-destination', 'demo-destination']);
  expect(await names('Storage')).toEqual(['demo-storage', 'demo-storage']);
  await chooseExisting(page, 'demo-groups');
  expect(await names('Data already there')).toEqual(['demo-existing-data', 'demo-existing-data']);
});

test('the mock replaces a dataset through /data only, and never as a dry run', async ({
  request,
}) => {
  await seed(request, 'demo-put');
  const put = (path: string, headers = {}) =>
    request.put(`/demo-put/${path}`, {
      headers: { 'Content-Type': 'text/turtle', ...headers },
      data: '<urn:own:a> <urn:own:p> 9 .',
    });
  expect((await put('get')).status()).toBe(405);
  for (const query of ['', '=true', '=TRUE', '=1', '=false&dryRun=true', '=true&dryRun=false'])
    expect((await put(`data?dryRun${query}`)).status(), query).toBe(501);
  for (const [path, value] of [
    ['data', 'true'],
    ['data', '1'],
    ['data?dryRun=false', 'true'],
  ])
    expect((await put(path, { 'Sparkles-Dry-Run': value })).status(), path).toBe(501);
  expect(await quads(request, 'demo-put')).toBe(2);
  expect((await put('data?dryRun=false', { 'Sparkles-Dry-Run': 'false' })).status()).toBe(200);
  expect(await quads(request, 'demo-put')).toBe(1);
});

test('an empty server offers a demo from Datasets and Query', async ({ page }) => {
  await page.route('**/api/v1/datasets', (route) => route.fulfill({ json: { datasets: [] } }));
  await page.goto('/ui/query');
  await page.getByRole('link', { name: 'Load a demo dataset' }).click();
  await expect(dialogOf(page)).toBeVisible();
  await page.keyboard.press('Escape');
  await page.getByRole('button', { name: 'Load a demo dataset' }).click();
  await expect(dialogOf(page)).toBeVisible();
});

test('the dialog fits a phone', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await openDemos(page, '?demo=1');
  await expectNoSidewaysScroll(page, 'the demo dialog');
});
