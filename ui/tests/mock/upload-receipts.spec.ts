import { expect, test, type Locator, type Page } from '@playwright/test';

const turtle = '<urn:upload:x> <urn:p> "a" .';
const file = (name: string, contents = turtle) => ({
  name,
  mimeType: 'text/turtle',
  buffer: Buffer.from(contents),
});
const panel = (page: Page) =>
  page.locator('section.panel', { has: page.getByRole('heading', { name: 'Upload data' }) });
const chooser = (upload: Locator) => upload.locator('input[type=file][multiple]');
const submit = (upload: Locator) => upload.getByRole('button', { name: /^Upload \d/ });
const branchPicker = (page: Page) => page.getByRole('combobox', { name: 'Branch', exact: true });

// Derive the owner, serving branch and non-adjacent parent from the independent mock.
async function devReceipt(page: Page, seq: number) {
  const list = await (await page.request.get('/api/v1/datasets/foaf/branches')).json();
  const dev = list.branches.find((b: { name: string }) => b.name === 'dev');
  return {
    headers: {
      'Sparkles-Dataset-Id': list.datasetId,
      'Sparkles-Branch': 'dev',
      'Sparkles-Branch-Id': dev.id,
      'Sparkles-Commit': String(seq),
    },
    json: {
      dataset: 'foaf',
      datasetId: list.datasetId,
      committed: true,
      commit: { seq, parent: dev.head, inserted: 3, deleted: 0 },
    },
  };
}

const replacementId = '12345678-1111-4000-a000-000000000002';

async function dropFiles(page: Page, entries: { name: string; contents: string }[]) {
  const dataTransfer = await page.evaluateHandle((entries) => {
    const transfer = new DataTransfer();
    for (const { name, contents } of entries)
      transfer.items.add(new File([contents], name, { type: 'text/turtle' }));
    return transfer;
  }, entries);
  try {
    await panel(page)
      .getByRole('button', { name: /Drop RDF files/ })
      .dispatchEvent('drop', {
        dataTransfer,
      });
  } finally {
    await dataTransfer.dispose();
  }
}

test('same-size files with the same name get independent queue decisions', async ({ page }) => {
  await page.goto('/ui/datasets/scratch#upload');
  const upload = panel(page);
  await dropFiles(page, [
    { name: 'same.ttl', contents: turtle },
    { name: 'same.ttl', contents: turtle.replace('"a"', '"b"') },
  ]);
  const rows = upload.getByRole('listitem');
  await expect(rows).toHaveCount(2);
  await expect(rows.nth(1)).toContainText('Possible duplicate');
  await expect(submit(upload)).toBeDisabled();
  await rows.nth(1).getByRole('button', { name: 'Keep both' }).click();
  await expect(rows.nth(1)).toContainText('Kept');

  await chooser(upload).setInputFiles(file('same.ttl'));
  await expect(chooser(upload)).toHaveValue('');
  await expect(rows).toHaveCount(3);
  await rows.nth(2).getByRole('button', { name: 'Skip', exact: true }).click();
  await expect(rows.nth(2)).toContainText('Skipped');

  const list = await (await page.request.get('/api/v1/datasets/scratch/branches')).json();
  const sent = page.waitForRequest('**/scratch/upload?**');
  await submit(upload).click();
  expect((await sent).headers()['if-match']).toBe(
    `W/"${list.datasetId}:${list.branches[0].head}:ttl"`,
  );
  await expect(upload).toContainText('Uploaded 2 files');
  await expect(rows).toHaveCount(1);
  await expect(rows.first()).toContainText('Skipped');
  const query = 'ASK { <urn:upload:x> <urn:p> "a", "b" }';
  const result = await page.request.get(`/scratch/sparql?query=${encodeURIComponent(query)}`, {
    headers: { Accept: 'application/sparql-results+json' },
  });
  expect((await result.json()).boolean).toBe(true);
});

test('a late drop cannot join the submitted batch or its receipt', async ({ page }) => {
  const release = Promise.withResolvers<void>();
  await page.route('**/scratch/upload?**', async (route) => {
    await release.promise;
    await route.continue();
  });
  await page.goto('/ui/datasets/scratch#upload');
  const upload = panel(page);
  await chooser(upload).setInputFiles(file('submitted.ttl'));
  const sent = page.waitForRequest((r) => r.url().includes('/scratch/upload?'));
  await submit(upload).click();
  const request = await sent;
  try {
    await dropFiles(page, [{ name: 'late.ttl', contents: turtle }]);
    await expect(upload.getByText('late.ttl')).toBeVisible();
    await chooser(upload).setInputFiles(file('submitted.ttl', turtle.replace('"a"', '"b"')));
    await expect(upload.getByText('Possible duplicate')).toBeVisible();
  } finally {
    release.resolve();
  }
  expect(request.postData()).toContain('filename="submitted.ttl"');
  expect(request.postData()).not.toContain('late.ttl');
  await expect(upload).toContainText('Uploaded 1 file');
  await expect(upload).not.toContainText('Uploaded 2 files');
  await expect(upload.getByRole('listitem')).toHaveCount(2);
  await expect(upload.getByText('late.ttl')).toBeVisible();
  await expect(upload.getByText('submitted.ttl')).toBeVisible();
  await expect(submit(upload)).toBeDisabled();
  await upload.getByRole('button', { name: 'Skip', exact: true }).click();
  await expect(submit(upload)).toHaveText('Upload 1 file');
});

test('a committed upload without a predecessor stays unknown', async ({ page }) => {
  const { datasetId } = await (await page.request.get('/api/v1/datasets/scratch/branches')).json();
  await page.route('**/scratch/upload?**', (route) =>
    route.fulfill({
      headers: { 'Sparkles-Dataset-Id': datasetId, 'Sparkles-Commit': '104' },
      json: { dataset: 'scratch', datasetId, committed: true, commit: { seq: 104, parent: null } },
    }),
  );
  await page.goto('/ui/datasets/scratch#upload');
  const upload = panel(page);
  await chooser(upload).setInputFiles(file('first.ttl'));
  await submit(upload).click();
  await expect(upload).toContainText('Upload outcome unknown');
  await expect(submit(upload)).toBeDisabled();
  await expect(upload.getByRole('link', { name: 'Show on graph' })).toHaveCount(0);
});

test('an in-flight batch stays with its original branch and receipt', async ({ page }) => {
  const release = Promise.withResolvers<void>();
  const receipt = await devReceipt(page, 103);
  await page.route('**/foaf@dev/upload?**', async (route) => {
    await release.promise;
    await route.fulfill(receipt);
  });
  await page.goto('/ui/datasets/foaf#upload');
  const upload = panel(page);
  await chooser(upload).setInputFiles(file('main.ttl'));
  await branchPicker(page).selectOption('dev');
  await expect(upload).toContainText('Dataset foaf · Branch dev · Head');
  await expect(upload.getByText('main.ttl')).toHaveCount(0);

  await chooser(upload).setInputFiles({
    name: 'people.csv',
    mimeType: 'text/csv',
    buffer: Buffer.from('id,name\n7,Ann\n'),
  });
  const base = upload.getByRole('textbox', { name: /Base IRI/ });
  await base.fill('http://example.org/people/');
  const graph = upload.getByRole('textbox', { name: /Target graph/ });
  await graph.fill('urn:upload:dev');
  const sent = page.waitForRequest((r) => r.url().includes('/foaf@dev/upload?'));
  await submit(upload).click();
  const request = await sent;
  expect(new URL(request.url()).searchParams.get('base')).toBe('http://example.org/people/');
  expect(request.postData()).toContain('urn:upload:dev');
  await expect(chooser(upload)).toBeEnabled();
  await expect(base).toBeDisabled();
  await expect(graph).toBeDisabled();
  await expect(upload.getByRole('button', { name: 'Choose a file' })).toBeDisabled();
  await dropFiles(page, [{ name: 'late.ttl', contents: turtle }]);
  await expect(upload.getByText('late.ttl')).toBeVisible();

  await branchPicker(page).selectOption('main');
  await expect(upload.getByText('main.ttl')).toBeVisible();
  const completed = page.waitForResponse((r) => r.url().includes('/foaf@dev/upload?'));
  release.resolve();
  await completed;
  await expect(upload.getByText(/commit 103/)).toHaveCount(0);
  await expect(upload.getByText('main.ttl')).toBeVisible();

  await branchPicker(page).selectOption('dev');
  await expect(upload).toContainText('Uploaded 1 file');
  await expect(upload.getByText('late.ttl')).toBeVisible();
  await expect(upload.getByText('people.csv')).toHaveCount(0);
  await upload.getByRole('textbox', { name: /Target graph/ }).fill('urn:next');
  await expect(upload.locator('.receipt')).toContainText('urn:upload:dev');
  const diff = await upload.getByRole('link', { name: 'Show on graph' }).getAttribute('href');
  const params = new URL(diff!, page.url()).searchParams;
  expect(params.get('diff')).toBe('commit:103');
  expect(params.get('diffFrom')).toBe(`commit:${receipt.json.commit.parent}`);
  expect(params.get('diffBranch')).toBe('dev');
});

test('an interrupted upload preserves its unknown outcome and offers branch history', async ({
  page,
}) => {
  await page.route('**/foaf@dev/upload?**', async (route) =>
    route.fulfill(await devReceipt(page, 104)),
  );
  await page.goto('/ui/datasets/foaf?branch=dev#upload');
  const upload = panel(page);
  await chooser(upload).setInputFiles(file('accepted.ttl'));
  await submit(upload).click();
  await expect(upload).toContainText('commit 104');

  await page.unroute('**/foaf@dev/upload?**');
  const release = Promise.withResolvers<void>();
  await page.route('**/foaf@dev/upload?**', async (route) => {
    await release.promise;
    await route.abort();
  });
  await chooser(upload).setInputFiles(file('interrupted.ttl'));
  const sent = page.waitForRequest((r) => r.url().includes('/foaf@dev/upload?'));
  await submit(upload).click();
  await sent;
  try {
    await expect(upload.getByRole('status')).toContainText('Upload in progress');
    await expect(upload.getByRole('progressbar')).toHaveCount(0);
    await upload.getByRole('button', { name: 'Stop request' }).click();
    await expect(upload.getByText('Upload outcome unknown', { exact: true })).toBeVisible();
  } finally {
    release.resolve();
  }
  await expect(upload.getByText(/commit 104/)).toHaveCount(0);
  await expect(upload.getByRole('listitem').getByText('interrupted.ttl')).toBeVisible();
  await upload.getByRole('button', { name: 'Remove interrupted.ttl' }).click();
  await expect(upload.getByText('interrupted.ttl')).toBeVisible();
  await chooser(upload).setInputFiles(file('retry.ttl'));
  await expect(submit(upload)).toBeDisabled();
  await expect(upload.getByRole('link', { name: 'Review branch history' })).toHaveAttribute(
    'href',
    '/ui/datasets/foaf?branch=dev#history',
  );
  await upload.getByRole('link', { name: 'Review branch history' }).click();
  await expect(page).toHaveURL(/\/ui\/datasets\/foaf\?branch=dev#history$/);
  await upload.getByRole('button', { name: 'I checked history' }).click();
  await expect(submit(upload)).toBeEnabled();
});

test('a receipt can be recovered after leaving the dataset while its request is pending', async ({
  page,
}) => {
  const receipt = await devReceipt(page, 104);
  const release = Promise.withResolvers<void>();
  await page.route('**/foaf@dev/upload?**', async (route) => {
    await release.promise;
    await route.fulfill(receipt);
  });
  await page.goto('/ui/datasets/foaf?branch=dev#upload');
  const upload = panel(page);
  await chooser(upload).setInputFiles(file('audit.ttl'));
  const sent = page.waitForRequest('**/foaf@dev/upload?**');
  await submit(upload).click();
  await sent;
  try {
    await page.locator('header').getByRole('button', { name: 'Query', exact: true }).click();
    await expect(page).toHaveURL(/\/ui\/query(?:\?|$)/);
    const response = page.waitForResponse('**/foaf@dev/upload?**');
    release.resolve();
    await response;
    await expect(page.getByText('Uploaded 1 file to foaf · dev')).toBeVisible();
    await page.goBack();
    await expect(page).toHaveURL(/\/ui\/datasets\/foaf\?branch=dev#upload$/);
    await expect(upload.getByRole('status')).toContainText('commit 104');
    await expect(upload.getByRole('link', { name: 'Show on graph' })).toHaveAttribute(
      'href',
      `/ui/explore?ds=foaf&diff=commit%3A104&diffFrom=commit%3A${receipt.json.commit.parent}&diffBranch=dev`,
    );
  } finally {
    release.resolve();
  }
});

test('interrupted outcome still guards retries after leaving and returning to the branch', async ({
  page,
}) => {
  await page.route('**/foaf@dev/upload?**', (route) => route.abort('failed'));
  await page.goto('/ui/datasets/foaf?branch=dev#upload');
  const upload = panel(page);
  await chooser(upload).setInputFiles(file('audit.ttl'));
  await submit(upload).click();
  await expect(upload.getByText('Upload outcome unknown', { exact: true })).toBeVisible();

  await page.locator('header').getByRole('button', { name: 'Query', exact: true }).click();
  await expect(page).toHaveURL(/\/ui\/query(?:\?|$)/);
  await page.goBack();
  await expect(page).toHaveURL(/\/ui\/datasets\/foaf\?branch=dev#upload$/);
  await chooser(upload).setInputFiles(file('audit.ttl'));
  await expect(submit(upload)).toBeDisabled();
});

test('the duplicate decision keeps keyboard focus inside the upload panel', async ({ page }) => {
  await page.goto('/ui/datasets/foaf?branch=dev#upload');
  const upload = panel(page);
  await chooser(upload).setInputFiles(file('audit.ttl'));
  await chooser(upload).setInputFiles(file('audit.ttl'));
  const keep = upload.getByRole('button', { name: 'Keep both' });
  await keep.focus();
  await page.keyboard.press('Enter');
  await expect(upload.getByText('Kept', { exact: true })).toBeVisible();
  await expect(upload.getByRole('button', { name: 'Remove audit.ttl' }).last()).toBeFocused();
  await chooser(upload).setInputFiles(file('audit.ttl'));
  await upload.getByRole('button', { name: 'Skip', exact: true }).focus();
  await page.keyboard.press('Enter');
  await expect(upload.getByText('Skipped', { exact: true })).toBeVisible();
  await expect(upload.getByRole('button', { name: 'Remove audit.ttl' }).last()).toBeFocused();
});

test('the retry acknowledgement keeps keyboard focus inside the upload panel', async ({ page }) => {
  await page.route('**/foaf@dev/upload?**', (route) => route.abort('failed'));
  await page.goto('/ui/datasets/foaf?branch=dev#upload');
  const upload = panel(page);
  await chooser(upload).setInputFiles(file('audit.ttl'));
  await submit(upload).click();
  const acknowledge = upload.getByRole('button', { name: 'I checked history' });
  await acknowledge.focus();
  await page.keyboard.press('Enter');
  await expect(submit(upload)).toBeEnabled();
  await expect(submit(upload)).toBeFocused();
});

test('legacy uploads retain byte progress and switch to waiting on completion', async ({
  page,
}) => {
  await legacyMain(page);
  await page.addInitScript(() => {
    const open = XMLHttpRequest.prototype.open;
    XMLHttpRequest.prototype.open = function (
      method: string,
      url: string | URL,
      ...rest: unknown[]
    ) {
      Reflect.apply(open, this, [method, url, ...rest]);
      if (!new URL(url, location.href).pathname.endsWith('/upload')) return;
      this.upload.addEventListener(
        'progress',
        (event) => {
          if (event.isTrusted) event.stopImmediatePropagation();
        },
        true,
      );
      window.addEventListener(
        'test-upload-progress',
        () => {
          this.upload.dispatchEvent(
            new ProgressEvent('progress', { lengthComputable: true, loaded: 20, total: 100 }),
          );
        },
        { once: true },
      );
      window.addEventListener(
        'test-upload-complete',
        () => {
          this.upload.dispatchEvent(new ProgressEvent('progress', { loaded: 100 }));
          this.upload.dispatchEvent(new ProgressEvent('load', { loaded: 100 }));
        },
        { once: true },
      );
    };
  });
  const release = Promise.withResolvers<void>();
  await page.route('**/scratch/upload?**', async (route) => {
    await release.promise;
    await route.fulfill({ json: { count: 1 } });
  });
  await page.goto('/ui/datasets/scratch#upload');
  const upload = panel(page);
  await chooser(upload).setInputFiles(file('audit.ttl'));
  try {
    const sent = page.waitForRequest('**/scratch/upload?**');
    await submit(upload).click();
    await sent;
    await expect(upload.getByRole('button', { name: 'Stop request' })).toBeVisible();
    await page.evaluate(() => window.dispatchEvent(new Event('test-upload-progress')));
    await expect(upload.getByRole('progressbar')).toHaveAttribute('aria-valuenow', '20');
    await expect(upload.getByRole('button', { name: 'Stop sending' })).toBeVisible();
    await page.evaluate(() => window.dispatchEvent(new Event('test-upload-complete')));
    await expect(upload.getByRole('progressbar')).toHaveCount(0);
    await expect(upload.getByRole('status')).toContainText('Waiting for the server');
    await expect(upload.getByRole('button', { name: 'Stop waiting' })).toBeVisible();
  } finally {
    release.resolve();
  }
});

test('switching datasets keeps their drafts independent', async ({ page }) => {
  await page.goto('/ui/datasets/foaf?branch=dev#upload');
  const upload = panel(page);
  await chooser(upload).setInputFiles(file('foaf-draft.ttl'));

  async function switchDataset(name: string) {
    await page.locator('header .ds-button').click();
    await page.getByRole('option', { name: new RegExp(`^${name} `) }).click();
    await expect(page).toHaveURL(new RegExp(`/ui/datasets/${name}(?:\\?|$)`));
    await page.getByRole('tab', { name: 'Data & Branches' }).click();
  }
  await switchDataset('scratch');
  await expect(upload.getByText('Dataset scratch · Branch main · Head')).toBeVisible();
  await expect(upload.getByText('foaf-draft.ttl')).toHaveCount(0);
  await chooser(upload).setInputFiles(file('scratch-draft.ttl'));
  await page.goBack();
  await page.goBack();
  await expect(upload.getByText('Dataset foaf · Branch dev · Head')).toBeVisible();
  await expect(upload.getByText('foaf-draft.ttl')).toBeVisible();
  await expect(upload.getByText('scratch-draft.ttl')).toHaveCount(0);
});

test('a replacement authentication session discards drafts and ignores a late upload', async ({
  page,
}) => {
  let csrfToken = 'first-session';
  await page.route('**/api/v1/auth/config', (route) =>
    route.fulfill({ json: { enabled: true, methods: ['password'] } }),
  );
  await page.route('**/api/v1/auth/me', (route) =>
    route.fulfill({
      json: {
        authEnabled: true,
        principal: { kind: 'user', name: 'sam' },
        method: 'session',
        csrfToken,
        server: [],
        datasets: { foaf: 'write' },
        canMintTokens: false,
        logout: true,
      },
    }),
  );
  await page.route('**/api/v1/auth/logout', (route) => {
    csrfToken = 'second-session';
    return route.fulfill({ json: { redirect: null } });
  });
  await page.addInitScript(() => {
    const send = window.fetch.bind(window);
    window.fetch = (input, init) => {
      if (!(init?.body instanceof FormData)) return send(input, init);
      init.signal?.addEventListener('abort', () => {
        document.documentElement.dataset.uploadAbortRequested = 'true';
      });
      // Let the retired request finish so the ownership check sees a late response.
      return send(input, { ...init, signal: null });
    };
  });
  const release = Promise.withResolvers<void>();
  const releaseCheck = Promise.withResolvers<void>();
  await page.route('**/foaf@dev/upload?**', async (route) => {
    await release.promise;
    await route.fulfill(await devReceipt(page, 105));
  });

  await page.goto('/ui/datasets/foaf?branch=dev#upload');
  const upload = panel(page);
  await chooser(upload).setInputFiles(file('first-session.csv'));
  await upload.getByRole('textbox', { name: /Base IRI/ }).fill('urn:private:');
  await upload.getByRole('textbox', { name: /Target graph/ }).fill('urn:private:graph');
  try {
    const sent = page.waitForRequest('**/foaf@dev/upload?**');
    await submit(upload).click();
    expect((await sent).headers()['x-sparkles-csrf']).toBe('first-session');
    await page.route(
      '**/api/v1/datasets/foaf/branches',
      async (route) => {
        const response = await route.fetch();
        await releaseCheck.promise;
        await route.fulfill({ response });
      },
      { times: 1 },
    );
    await page.getByRole('button', { name: 'Reload branches' }).click();
    await expect(upload).toContainText('Checking the upload destination');
    await expect(upload.getByRole('button', { name: /^Stop / })).toBeEnabled();
    await page.getByRole('button', { name: 'Account: sam' }).click();
    const replacement = page.waitForResponse('**/api/v1/auth/me');
    await page.getByRole('menuitem', { name: 'Sign out' }).click();
    expect((await (await replacement).json()).csrfToken).toBe('second-session');
    await expect(page.locator('html')).toHaveAttribute('data-upload-abort-requested', 'true');

    const response = page.waitForResponse('**/foaf@dev/upload?**');
    release.resolve();
    await response;
    releaseCheck.resolve();

    await page.locator('header .ds-button').click();
    await page.getByRole('link', { name: 'Manage datasets' }).click();
    await page.getByRole('link', { name: 'foaf', exact: true }).click();
    await page.getByRole('tab', { name: 'Data & Branches' }).click();
    await branchPicker(page).selectOption('dev');
    await expect(upload.getByText('Dataset foaf · Branch dev · Head')).toBeVisible();
    await expect(upload.getByText('first-session.csv')).toHaveCount(0);
    await expect(upload.getByText(/commit 105/)).toHaveCount(0);
    await expect(page.getByText('Uploaded 1 file to foaf · dev')).toHaveCount(0);
    await expect(upload.getByRole('textbox', { name: /Target graph/ })).toHaveValue('');
    await chooser(upload).setInputFiles(file('second-session.csv'));
    await expect(upload.getByRole('textbox', { name: /Base IRI/ })).toHaveValue('urn:private:');
  } finally {
    release.resolve();
    releaseCheck.resolve();
  }
});

test('a receipt for a different branch identity cannot clear the batch', async ({ page }) => {
  await page.route('**/foaf@dev/upload?**', (route) =>
    route.fulfill({
      json: {
        committed: true,
        commit: { seq: 106, parent: 31, branch: 'dev', branchId: 'replaced-branch' },
      },
    }),
  );
  await page.goto('/ui/datasets/foaf?branch=dev#upload');
  await expect(branchPicker(page)).toHaveValue('dev');
  const upload = panel(page);
  await chooser(upload).setInputFiles(file('wrong-receipt.ttl'));
  await submit(upload).click();
  await expect(upload.getByRole('status')).toContainText('Upload outcome unknown');
  await expect(upload.getByRole('listitem').getByText('wrong-receipt.ttl')).toBeVisible();
  await expect(upload.getByRole('link', { name: 'Show on graph' })).toHaveCount(0);
  await expect(submit(upload)).toBeDisabled();
});

for (const change of ['same', 'branch', 'dataset'] as const) {
  test(`a saved upload waits for destination identity on return (${change})`, async ({ page }) => {
    const release = Promise.withResolvers<void>();
    let replaced = false;
    await page.route('**/api/v1/datasets/foaf/branches', async (route) => {
      const response = await route.fetch();
      const data = await response.json();
      if (replaced) {
        await release.promise;
        if (change === 'branch')
          data.branches.find((branch: { name: string }) => branch.name === 'dev').id =
            replacementId;
        if (change === 'dataset') {
          data.datasetId = replacementId;
          data.branches.find((row: { name: string }) => row.name === 'main').id = replacementId;
        }
      }
      await route.fulfill({ response, json: data });
    });
    let uploads = 0;
    await page.route('**/foaf@dev/upload?**', async (route) => {
      uploads++;
      return route.fulfill(await devReceipt(page, 110));
    });

    await page.goto('/ui/datasets/foaf?branch=dev#upload');
    await expect(branchPicker(page)).toHaveValue('dev');
    const upload = panel(page);
    await chooser(upload).setInputFiles(file('receipt.ttl'));
    await submit(upload).click();
    await expect(upload.getByRole('link', { name: 'Show on graph' })).toBeVisible();
    await chooser(upload).setInputFiles(file('old.ttl'));
    await page.locator('header').getByRole('button', { name: 'Query', exact: true }).click();
    await expect(page).toHaveURL(/\/ui\/query(?:\?|$)/);

    try {
      replaced = true;
      const pending = page.waitForRequest('**/api/v1/datasets/foaf/branches');
      await page.goBack();
      await pending;
      await expect(page.getByRole('heading', { name: 'Graphs', exact: true })).toBeVisible();
      await expect(upload.getByRole('link', { name: 'Show on graph' })).toHaveCount(0, {
        timeout: 1200,
      });
      await expect(submit(upload)).toHaveCount(0);
      expect(uploads).toBe(1);
      release.resolve();
      await expect(branchPicker(page)).toHaveValue('dev');
      await expect(chooser(upload)).toBeAttached();
      if (change === 'same') {
        await expect(upload.getByText('old.ttl')).toBeVisible();
        await expect(upload.getByRole('link', { name: 'Show on graph' })).toBeVisible();
      } else {
        await expect(upload.getByText('old.ttl')).toHaveCount(0);
        await expect(upload.getByRole('link', { name: 'Show on graph' })).toHaveCount(0);
      }
    } finally {
      release.resolve();
    }
  });
}

test('an obsolete branch-list response cannot discard the current upload draft', async ({
  page,
}) => {
  const release = Promise.withResolvers<void>();
  let requests = 0;
  await page.route('**/api/v1/datasets/foaf/branches', async (route) => {
    const request = ++requests;
    const response = await route.fetch();
    const data = await response.json();
    const branch = data.branches.find((row: { name: string }) => row.name === 'dev');
    if (request === 2) await release.promise;
    if (request >= 3) branch.id = replacementId;
    await route.fulfill({ response, json: data });
  });
  await page.goto('/ui/datasets/foaf?branch=dev#upload');
  await expect(branchPicker(page)).toHaveValue('dev');
  const oldRequest = page.waitForRequest('**/api/v1/datasets/foaf/branches');
  await page.getByRole('button', { name: 'Reload branches' }).click();
  await oldRequest;

  try {
    await page.locator('header .ds-button').click();
    await page.getByRole('option', { name: /^scratch / }).click();
    await expect(page).toHaveURL(/\/ui\/datasets\/scratch$/);
    await expect(page.getByRole('heading', { name: 'scratch', exact: true })).toBeVisible();
    const latest = page.waitForResponse('**/api/v1/datasets/foaf/branches');
    await page.goBack();
    await latest;
    await expect(branchPicker(page)).toHaveValue('dev');
    const upload = panel(page);
    await chooser(upload).setInputFiles(file('current.ttl'));
    const obsolete = page.waitForResponse('**/api/v1/datasets/foaf/branches');
    release.resolve();
    await (await obsolete).finished();
    await page.evaluate(
      () =>
        new Promise<void>((resolve) =>
          requestAnimationFrame(() => requestAnimationFrame(() => resolve())),
        ),
    );
    await expect(upload.getByText('current.ttl')).toBeVisible({ timeout: 1200 });
  } finally {
    release.resolve();
  }
});

test('signing out dismisses a completed upload toast from that session', async ({ page }) => {
  let signedIn = true;
  await page.route('**/api/v1/auth/config', (route) =>
    route.fulfill({ json: { enabled: true, methods: ['password'] } }),
  );
  await page.route('**/api/v1/auth/me', (route) =>
    route.fulfill({
      json: {
        authEnabled: true,
        principal: signedIn ? { kind: 'user', name: 'sam' } : { kind: 'anonymous' },
        method: signedIn ? 'session' : 'none',
        csrfToken: signedIn ? 'first-session' : undefined,
        server: [],
        datasets: signedIn ? { foaf: 'write' } : {},
        canMintTokens: false,
        logout: signedIn,
      },
    }),
  );
  await page.route('**/api/v1/auth/logout', (route) => {
    signedIn = false;
    return route.fulfill({ json: { redirect: null } });
  });
  await page.route('**/foaf@dev/upload?**', async (route) =>
    route.fulfill(await devReceipt(page, 111)),
  );
  await page.goto('/ui/datasets/foaf?branch=dev#upload');
  const upload = panel(page);
  await chooser(upload).setInputFiles(file('private.ttl'));
  await submit(upload).click();
  const toast = page.getByText('Uploaded 1 file to foaf · dev');
  await expect(toast).toBeVisible();
  await page.getByRole('button', { name: 'Account: sam' }).click();
  await page.getByRole('menuitem', { name: 'Sign out' }).click();
  await expect(page).toHaveURL(/\/ui\/login\?/);
  await expect(toast).toHaveCount(0, { timeout: 1000 });
});

test('missing branch metadata cannot reactivate a previously identified batch', async ({
  page,
}) => {
  let includeId = true;
  await page.route('**/api/v1/datasets/foaf/branches', async (route) => {
    const response = await route.fetch();
    const data = await response.json();
    if (!includeId) delete data.branches.find((row: { name: string }) => row.name === 'dev').id;
    await route.fulfill({ response, json: data });
  });
  await page.goto('/ui/datasets/foaf?branch=dev#upload');
  const upload = panel(page);
  await chooser(upload).setInputFiles(file('identified.ttl'));
  await expect(submit(upload)).toBeEnabled();

  includeId = false;
  await page.getByRole('button', { name: 'Reload branches' }).click();
  const retry = upload.getByRole('button', { name: 'Retry destination check' });
  await expect(retry).toBeVisible();
  await expect(submit(upload)).toHaveCount(0);

  includeId = true;
  await retry.click();
  await expect(upload.getByText('identified.ttl')).toBeVisible();
  await expect(submit(upload)).toBeEnabled();
});

async function legacyMain(page: Page) {
  await page.route('**/api/v1/datasets/scratch/branches', (route) =>
    route.fulfill({ status: 501, json: { error: 'Branches unavailable' } }),
  );
  await page.route('**/api/v1/datasets/scratch', async (route) => {
    const response = await route.fetch();
    const data = await response.json();
    delete data.id;
    await route.fulfill({ response, json: data });
  });
}

test('a legacy name-only main upload is explicitly unreviewed', async ({ page }) => {
  await legacyMain(page);
  await page.route('**/scratch/upload?**', (route) => route.fulfill({ json: { count: 1 } }));
  await page.goto('/ui/datasets/scratch#upload');
  const upload = panel(page);
  await chooser(upload).setInputFiles(file('legacy.ttl'));
  await page.locator('header').getByRole('button', { name: 'Query', exact: true }).click();
  await expect(page).toHaveURL(/\/ui\/query(?:\?|$)/);
  await page.goBack();
  await expect(upload.getByText('legacy.ttl')).toBeVisible();
  await expect(upload).toContainText('Unreviewed legacy upload');
  const sent = page.waitForRequest('**/scratch/upload?**');
  await submit(upload).click();
  expect((await sent).headers()['if-match']).toBeUndefined();
  await expect(upload.getByRole('status')).toContainText('Uploaded 1 file');
});

for (const [via, identity] of [
  ['picker', 'same'],
  ['picker', 'branch replacement'],
  ['Back', 'dataset replacement'],
  ['Overview', 'branch replacement'],
] as const) {
  test(`a reused dataset page verifies the upload on return via ${via} (${identity})`, async ({
    page,
  }) => {
    const release = Promise.withResolvers<void>();
    let returning = false;
    await page.route('**/api/v1/datasets/foaf/branches', async (route) => {
      const response = await route.fetch();
      const data = await response.json();
      if (returning) {
        await release.promise;
        if (identity === 'dataset replacement') {
          data.datasetId = replacementId;
          data.branches.find((row: { name: string }) => row.name === 'main').id = replacementId;
        }
        if (identity === 'branch replacement')
          data.branches.find((row: { name: string }) => row.name === 'dev').id = replacementId;
      }
      await route.fulfill({ response, json: data });
    });
    let posts = 0;
    await page.route('**/foaf@dev/upload?**', async (route) => {
      posts++;
      return route.fulfill(await devReceipt(page, 112));
    });
    await page.goto('/ui/datasets/foaf?branch=dev#upload');
    const upload = panel(page);
    const graph = upload.getByRole('link', { name: 'Show on graph' });
    await chooser(upload).setInputFiles(file('committed.ttl'));
    await submit(upload).click();
    await expect(graph).toBeVisible();
    await chooser(upload).setInputFiles(file('retained.ttl'));
    await expect(submit(upload)).toBeEnabled();

    if (via === 'Overview') {
      await page.getByRole('tab', { name: 'Settings' }).click();
      await expect(page.getByRole('tabpanel', { name: 'Settings' })).toBeVisible();
    } else {
      await branchPicker(page).selectOption('main');
      await expect(upload).toContainText('Dataset foaf · Branch main · Head');
    }
    returning = true;
    try {
      if (via === 'Back') await page.goBack();
      else if (via === 'Overview') await page.getByRole('tab', { name: 'Data & Branches' }).click();
      else await branchPicker(page).selectOption('dev');
      await expect(page).toHaveURL(/\/datasets\/foaf\?branch=dev(?:&tab=data|#upload)$/);
      await expect(page.getByRole('heading', { name: 'Graphs' })).toBeVisible();
      await expect(graph).toHaveCount(0);
      await expect(submit(upload)).toHaveCount(0);
      await expect(upload).toContainText('Checking the upload destination');
      await expect(branchPicker(page)).toBeEnabled();
      release.resolve();
      await expect(chooser(upload)).toBeAttached();
      if (identity === 'same') {
        await expect(upload.getByText('retained.ttl')).toBeVisible();
        await expect(submit(upload)).toBeEnabled();
        await expect(graph).toBeVisible();
      } else {
        await expect(upload.getByRole('listitem')).toHaveCount(0);
        await expect(graph).toHaveCount(0);
      }
      expect(posts).toBe(1);
    } finally {
      release.resolve();
    }
  });
}

test('an owned upload can be stopped while its destination check is pending or failed', async ({
  page,
}) => {
  const finishUpload = Promise.withResolvers<void>();
  const finishCheck = Promise.withResolvers<void>();
  let failing = false;
  await page.route('**/foaf@dev/upload?**', async (route) => {
    await finishUpload.promise;
    await route.abort();
  });
  await page.route('**/api/v1/datasets/foaf/branches', async (route) => {
    if (!failing) return route.continue();
    await finishCheck.promise;
    await route.fulfill({ status: 503, json: { error: 'Temporarily unavailable' } });
  });
  await page.goto('/ui/datasets/foaf?branch=dev#upload');
  const upload = panel(page);
  await chooser(upload).setInputFiles(file('in-flight.ttl'));
  try {
    const sent = page.waitForRequest('**/foaf@dev/upload?**');
    await submit(upload).click();
    await sent;
    const stop = upload.getByRole('button', { name: 'Stop request' });
    await expect(stop).toBeVisible();
    failing = true;
    await page.getByRole('button', { name: 'Reload branches' }).click();
    await expect(upload).toContainText('Checking the upload destination');
    await expect(stop).toBeEnabled();
    await expect(upload).toContainText('Upload in progress');
    await expect(submit(upload)).toHaveCount(0);
    finishCheck.resolve();
    const retry = upload.getByRole('button', { name: 'Retry destination check' });
    await expect(retry).toBeVisible();
    await stop.click();
    await expect(stop).toHaveCount(0);
    await expect(upload.getByRole('link', { name: 'Review branch history' })).toHaveCount(0);
    failing = false;
    await retry.click();
    await expect(upload.getByText('Upload outcome unknown', { exact: true })).toBeVisible();
    await expect(upload.getByRole('listitem')).toContainText('in-flight.ttl');
    await expect(submit(upload)).toBeDisabled();
    await upload.getByRole('button', { name: 'I checked history' }).click();
    await expect(submit(upload)).toBeEnabled();
  } finally {
    finishUpload.resolve();
    finishCheck.resolve();
  }
});

test('a restored document verifies the upload again after pagehide cleared its drafts', async ({
  page,
}) => {
  await page.goto('/ui/datasets/foaf?branch=dev#upload');
  const upload = panel(page);
  await chooser(upload).setInputFiles(file('before-exit.ttl'));
  await expect(submit(upload)).toBeEnabled();
  const release = Promise.withResolvers<void>();
  await page.route('**/api/v1/datasets/foaf/branches', async (route) => {
    await release.promise;
    await route.continue();
  });
  try {
    await page.evaluate(() => {
      window.dispatchEvent(new PageTransitionEvent('pagehide', { persisted: true }));
      window.dispatchEvent(new PageTransitionEvent('pageshow', { persisted: true }));
    });
    await expect(upload).toContainText('Checking the upload destination');
    await expect(chooser(upload)).toHaveCount(0);
    release.resolve();
    await expect(chooser(upload)).toBeAttached();
    await expect(upload.getByRole('listitem')).toHaveCount(0);
  } finally {
    release.resolve();
  }
});

test('Back can stop the owned transfer while both statistics and identity are pending', async ({
  page,
}) => {
  const finishUpload = Promise.withResolvers<void>();
  const finishCheck = Promise.withResolvers<void>();
  const finishStats = Promise.withResolvers<void>();
  await page.route('**/foaf@dev/upload?**', async (route) => {
    await finishUpload.promise;
    await route.abort();
  });
  await page.goto('/ui/datasets/foaf?branch=dev#upload');
  const upload = panel(page);
  const stop = upload.getByRole('button', { name: /^Stop / });
  await chooser(upload).setInputFiles(file('still-running.ttl'));
  try {
    const sent = page.waitForRequest('**/foaf@dev/upload?**');
    await submit(upload).click();
    await sent;
    await expect(stop).toBeEnabled();
    await branchPicker(page).selectOption('main');
    await expect(upload).toContainText('Dataset foaf · Branch main · Head');
    await expect(stop).toHaveCount(0);

    await page.route('**/api/v1/datasets/foaf/stats?branch=dev', async (route) => {
      await finishStats.promise;
      await route.continue();
    });
    await page.route('**/api/v1/datasets/foaf/branches', async (route) => {
      await finishCheck.promise;
      await route.continue();
    });
    await page.goBack();
    await expect(page.getByText('Loading statistics…', { exact: true })).toBeVisible();
    await expect(stop).toBeEnabled();
    await expect(chooser(upload)).toHaveCount(0);
    await stop.click();
    await expect(stop).toHaveCount(0);
    finishStats.resolve();
    await expect(upload).toContainText('Checking the upload destination');
    finishCheck.resolve();
    await expect(upload.getByText('Upload outcome unknown', { exact: true })).toBeVisible();
    await expect(upload.getByRole('listitem')).toContainText('still-running.ttl');
    await expect(submit(upload)).toBeDisabled();
  } finally {
    finishCheck.resolve();
    finishStats.resolve();
    finishUpload.resolve();
  }
});

test('a transient branch refresh keeps navigation but withholds upload actions', async ({
  page,
}) => {
  let failing = false;
  await page.route('**/api/v1/datasets/foaf/branches', (route) =>
    failing
      ? route.fulfill({ status: 503, json: { error: 'Temporarily unavailable' } })
      : route.continue(),
  );
  await page.route('**/foaf@dev/upload?**', async (route) =>
    route.fulfill(await devReceipt(page, 112)),
  );
  await page.goto('/ui/datasets/foaf?branch=dev#upload');
  const upload = panel(page);
  const graph = upload.getByRole('link', { name: 'Show on graph' });
  await chooser(upload).setInputFiles(file('committed.ttl'));
  await submit(upload).click();
  await expect(graph).toBeVisible();
  await chooser(upload).setInputFiles(file('retained.ttl'));
  await expect(submit(upload)).toBeEnabled();

  failing = true;
  const failed = () =>
    page.waitForResponse(
      (r) => r.url().endsWith('/api/v1/datasets/foaf/branches') && r.status() === 503,
    );
  await Promise.all([failed(), page.getByRole('tab', { name: 'Settings' }).click()]);
  await Promise.all([failed(), branchPicker(page).selectOption('main')]);
  await Promise.all([failed(), branchPicker(page).selectOption('dev')]);
  await page.getByRole('tab', { name: 'Data & Branches' }).click();
  const retry = upload.getByRole('button', { name: 'Retry destination check' });
  await expect(retry).toBeVisible();
  await expect(branchPicker(page)).toBeEnabled();
  await expect(submit(upload)).toHaveCount(0);
  await expect(graph).toHaveCount(0);
  failing = false;
  await retry.click();
  await expect(upload.getByText('retained.ttl')).toBeVisible();
  await expect(submit(upload)).toBeEnabled();
  await expect(graph).toBeVisible();
});

test('reviewed uploads send the displayed serving UUID and head exactly once', async ({ page }) => {
  const list = await (await page.request.get('/api/v1/datasets/foaf/branches')).json();
  const dev = list.branches.find((b: { name: string }) => b.name === 'dev');
  await page.goto('/ui/datasets/foaf?branch=dev#upload');
  const upload = panel(page);
  await chooser(upload).setInputFiles(file('reviewed.ttl'));
  const posts: string[] = [];
  await page.route('**/foaf@dev/upload?**', (route) => {
    posts.push(route.request().method());
    return route.fulfill({
      status: 412,
      json: { error: 'Head changed', code: 'precondition-failed' },
    });
  });
  const sent = page.waitForRequest('**/foaf@dev/upload?**');
  await submit(upload).click();
  const req = await sent;
  expect(req.headers()['if-match']).toBe(`W/"${dev.id}:${dev.head}:ttl"`);
  expect(new URL(req.url()).search).toBe('?receipt=true');
  expect(req.postData()).toContain('filename="reviewed.ttl"');
  await expect(upload).toContainText(`Branch dev · Head ${dev.head}`);
  await expect(upload).toContainText('The reviewed branch or head changed');
  await expect(submit(upload)).toBeDisabled();
  await expect(upload.getByText('reviewed.ttl')).toBeVisible();
  await upload.getByRole('button', { name: 'Retry destination check' }).click();
  const review = upload.getByRole('button', { name: `Review head ${dev.head}` });
  await expect(review).toBeVisible();
  await expect(submit(upload)).toBeDisabled();
  await review.click();
  await expect(submit(upload)).toBeEnabled();
  expect(posts).toEqual(['POST']);
});

test('loss of capability or identity never downgrades a reviewed main draft', async ({ page }) => {
  let mode = 'supported';
  await page.route('**/api/v1/datasets/scratch/branches', async (route) => {
    if (mode === 'legacy') return route.fulfill({ status: 501, json: { error: 'Unavailable' } });
    const response = await route.fetch();
    const data = await response.json();
    if (mode === 'unsupported') delete data.uploadBranchIfMatch;
    await route.fulfill({ response, json: data });
  });
  await page.route('**/api/v1/datasets/scratch', async (route) => {
    const response = await route.fetch();
    const data = await response.json();
    delete data.id;
    await route.fulfill({ response, json: data });
  });
  const posts: string[] = [];
  page.on('request', (request) => {
    if (request.url().includes('/scratch/upload?')) posts.push(request.method());
  });
  await page.goto('/ui/datasets/scratch#upload');
  const upload = panel(page);
  await chooser(upload).setInputFiles(file('identified.ttl'));
  await expect(submit(upload)).toBeEnabled();
  mode = 'unsupported';
  await page.getByRole('button', { name: 'Reload branches' }).click();
  await expect(upload).toContainText('support for conditional uploads');
  await expect(submit(upload)).toBeDisabled();
  mode = 'legacy';
  const retry = upload.getByRole('button', { name: 'Retry destination check' });
  await retry.click();
  await expect(upload).toContainText('could not be verified');
  await expect(chooser(upload)).toHaveCount(0);
  mode = 'supported';
  await retry.click();
  await expect(upload.getByText('identified.ttl')).toBeVisible();
  await expect(submit(upload)).toBeEnabled();
  expect(posts).toEqual([]);
});

test('a stale list is refused by the mock writer and the same queue requires fresh review', async ({
  page,
}) => {
  const list = await (await page.request.get('/api/v1/datasets/foaf/branches')).json();
  const dev = list.branches.find((b: { name: string }) => b.name === 'dev');
  const head = dev.head;
  dev.head--;
  await page.route('**/api/v1/datasets/foaf/branches', (route) => route.fulfill({ json: list }), {
    times: 1,
  });
  await page.goto('/ui/datasets/foaf?branch=dev#upload');
  const upload = panel(page);
  await chooser(upload).setInputFiles(file('stale.ttl', '<urn:never-added> <urn:p> "x" .'));
  await expect(upload).toContainText(`Head ${head - 1}`);
  const response = page.waitForResponse('**/foaf@dev/upload?**');
  await submit(upload).click();
  expect((await response).status()).toBe(412);
  await upload.getByRole('button', { name: 'Retry destination check' }).click();
  await expect(upload.getByText('stale.ttl')).toBeVisible();
  await expect(upload.getByRole('button', { name: `Review head ${head}` })).toBeVisible();
  await expect(submit(upload)).toBeDisabled();
  const result = await page.request.get('/foaf@dev/sparql', {
    params: { query: 'ASK { <urn:never-added> <urn:p> "x" }' },
    headers: { Accept: 'application/sparql-results+json' },
  });
  expect((await result.json()).boolean).toBe(false);
});

test('a missing named branch keeps the batch through an unsupported check and a replacement', async ({
  page,
}) => {
  let posts = 0;
  await page.route('**/foaf@dev/upload?**', (route) => {
    posts++;
    return route.fulfill({ status: 404, json: { error: 'Unavailable', code: 'no-such-branch' } });
  });
  await page.goto('/ui/datasets/foaf?branch=dev#upload');
  const upload = panel(page);
  await chooser(upload).setInputFiles(file('original.ttl'));
  await submit(upload).click();
  await expect(upload).toContainText('The reviewed branch is unavailable');
  await expect(submit(upload)).toBeDisabled();
  await page.route(
    '**/api/v1/datasets/foaf/branches',
    (route) => route.fulfill({ status: 501, json: { error: 'Unavailable' } }),
    { times: 1 },
  );
  const retry = upload.getByRole('button', { name: 'Retry destination check' });
  await retry.click();
  await expect(upload).toContainText('could not be verified');
  await expect(chooser(upload)).toHaveCount(0);
  await page.route(
    '**/api/v1/datasets/foaf/branches',
    async (route) => {
      const response = await route.fetch();
      const data = await response.json();
      data.branches.find((b: { name: string }) => b.name === 'dev').id = replacementId;
      await route.fulfill({ response, json: data });
    },
    { times: 1 },
  );
  await retry.click();
  await expect(upload).toContainText('The destination changed');
  await expect(upload.getByText('original.ttl')).toHaveCount(0);
  await chooser(upload).setInputFiles(file('replacement.ttl'));
  await expect(submit(upload)).toBeDisabled();
  await expect(upload.getByRole('button', { name: /^Review head / })).toBeVisible();
  await page.getByRole('button', { name: 'Reload branches' }).click();
  await expect(upload.getByText('original.ttl')).toBeVisible();
  await expect(upload.getByText('replacement.ttl')).toHaveCount(0);
  await expect(submit(upload)).toBeDisabled();
  expect(posts).toBe(1);
});

test('a changed head requires review before submitting and inherited no-ops need no graph link', async ({
  page,
}) => {
  const receipt = await devReceipt(page, 114);
  const head = receipt.json.commit.parent + 1;
  await page.goto('/ui/datasets/foaf?branch=dev#upload');
  const upload = panel(page);
  await chooser(upload).setInputFiles(file('draft.ttl'));
  await page.route('**/api/v1/datasets/foaf/branches', async (route) => {
    const response = await route.fetch();
    const data = await response.json();
    data.branches.find((b: { name: string }) => b.name === 'dev').head = head;
    await route.fulfill({ response, json: data });
  });
  await page.getByRole('button', { name: 'Reload branches' }).click();
  const review = upload.getByRole('button', { name: `Review head ${head}` });
  await expect(review).toBeVisible();
  await expect(submit(upload)).toBeDisabled();
  await review.click();
  await page.route('**/foaf@dev/upload?**', (route) =>
    route.fulfill({
      headers: { ...receipt.headers, 'Sparkles-Commit': String(head) },
      json: {
        ...receipt.json,
        committed: false,
        commit: { seq: head, branch: 'main', branchId: receipt.json.datasetId },
      },
    }),
  );
  const sent = page.waitForRequest('**/foaf@dev/upload?**');
  await submit(upload).click();
  expect((await sent).headers()['if-match']).toBe(
    `W/"${receipt.headers['Sparkles-Branch-Id']}:${head}:ttl"`,
  );
  await expect(upload).toContainText(`No change was committed (head stays at commit ${head})`);
  await expect(upload.getByRole('listitem')).toHaveCount(0);
  await expect(upload.getByRole('link', { name: 'Show on graph' })).toHaveCount(0);
});

test('a late ambiguous reply stays with its original UUID across replacement', async ({ page }) => {
  const receipt = await devReceipt(page, 115);
  const release = Promise.withResolvers<void>();
  await page.route('**/foaf@dev/upload?**', async (route) => {
    await release.promise;
    await route.fulfill({
      ...receipt,
      headers: { ...receipt.headers, 'Sparkles-Branch-Id': replacementId },
    });
  });
  await page.goto('/ui/datasets/foaf?branch=dev#upload');
  const upload = panel(page);
  await chooser(upload).setInputFiles(file('before.ttl'));
  const sent = page.waitForRequest('**/foaf@dev/upload?**');
  await submit(upload).click();
  await sent;
  try {
    await page.route(
      '**/api/v1/datasets/foaf/branches',
      async (route) => {
        const response = await route.fetch();
        const data = await response.json();
        data.branches.find((b: { name: string }) => b.name === 'dev').id = replacementId;
        await route.fulfill({ response, json: data });
      },
      { times: 1 },
    );
    await page.getByRole('button', { name: 'Reload branches' }).click();
    await expect(upload).toContainText('The destination changed');
    await expect(upload.getByText('before.ttl')).toHaveCount(0);
    release.resolve();
    await expect(upload).toContainText('Its outcome is unknown');
    await expect(upload.getByRole('link', { name: 'Show on graph' })).toHaveCount(0);
    await page.getByRole('button', { name: 'Reload branches' }).click();
    await expect(upload.getByText('Upload outcome unknown', { exact: true })).toBeVisible();
    await expect(upload.getByRole('listitem')).toContainText('before.ttl');
    await expect(submit(upload)).toBeDisabled();
  } finally {
    release.resolve();
  }
});

test('duplicate branch rows and ambiguous refusals cannot authorize another POST', async ({
  page,
}) => {
  let posts = 0;
  await page.route('**/foaf@dev/upload?**', (route) => {
    posts++;
    return route.fulfill({ status: 412, json: { error: 'Gateway response' } });
  });
  await page.goto('/ui/datasets/foaf?branch=dev#upload');
  const upload = panel(page);
  await chooser(upload).setInputFiles(file('uncertain.ttl'));
  await page.route(
    '**/api/v1/datasets/foaf/branches',
    async (route) => {
      const response = await route.fetch();
      const data = await response.json();
      data.branches.push(data.branches.find((b: { name: string }) => b.name === 'dev'));
      await route.fulfill({ response, json: data });
    },
    { times: 1 },
  );
  await page.getByRole('button', { name: 'Reload branches' }).click();
  await expect(upload).toContainText('could not be verified');
  await expect(chooser(upload)).toHaveCount(0);
  await upload.getByRole('button', { name: 'Retry destination check' }).click();
  await expect(upload.getByText('uncertain.ttl')).toBeVisible();
  await submit(upload).click();
  await expect(upload.getByRole('status')).toContainText('Upload outcome unknown');
  await expect(submit(upload)).toBeDisabled();
  await expect(upload.getByRole('link', { name: 'Review branch history' })).toBeVisible();
  expect(posts).toBe(1);
});

for (const status of [307, 308]) {
  test(`a reviewed upload refuses HTTP ${status} without replaying the form`, async ({ page }) => {
    await page.goto('/ui/datasets/foaf?branch=dev#upload');
    const upload = panel(page);
    await chooser(upload).setInputFiles(file('once.ttl'));
    const posts: string[] = [];
    page.on('request', (r) => {
      if (r.method() === 'POST' && r.url().includes('/foaf@dev/upload')) posts.push(r.url());
    });
    await page.route('**/foaf@dev/upload?**', (route) =>
      route.fulfill({ status, headers: { Location: '/foaf@dev/upload-redirect' } }),
    );
    await submit(upload).click();
    await expect(upload.getByRole('status')).toContainText('Upload outcome unknown');
    await expect(upload.getByRole('listitem')).toContainText('once.ttl');
    await expect(submit(upload)).toBeDisabled();
    await upload.getByRole('button', { name: 'I checked history' }).click();
    await expect(submit(upload)).toBeEnabled();
    expect(posts).toHaveLength(1);
  });
}

test('a dry-run header cannot clear a reviewed upload', async ({ page }) => {
  const receipt = await devReceipt(page, 115);
  const head = receipt.json.commit.parent;
  await page.route('**/foaf@dev/upload?**', (route) =>
    route.fulfill({
      headers: { ...receipt.headers, 'Sparkles-Commit': String(head), 'Sparkles-Dry-Run': 'true' },
      json: { ...receipt.json, committed: false, commit: { seq: head } },
    }),
  );
  await page.goto('/ui/datasets/foaf?branch=dev#upload');
  const upload = panel(page);
  await chooser(upload).setInputFiles(file('dry.ttl'));
  await submit(upload).click();
  await expect(upload.getByRole('status')).toContainText('Upload outcome unknown');
  await expect(upload.getByRole('listitem')).toContainText('dry.ttl');
  await expect(submit(upload)).toBeDisabled();
});

for (const [label, status, json] of [
  ['error', 200, { count: 0, error: 'Import failed' }],
  ['partial receipt', 200, { count: 1, committed: true }],
  ['nested receipt', 200, { count: 1, receipt: {} }],
  ['pending job', 202, { count: 1 }],
] as const) {
  test(`a legacy count stays unknown with ${label}`, async ({ page }) => {
    await legacyMain(page);
    await page.route('**/scratch/upload?**', (route) => route.fulfill({ status, json }));
    await page.goto('/ui/datasets/scratch#upload');
    const upload = panel(page);
    await chooser(upload).setInputFiles(file('legacy.ttl'));
    await submit(upload).click();
    await expect(upload.getByRole('status')).toContainText('Upload outcome unknown');
    await expect(upload.getByRole('listitem')).toContainText('legacy.ttl');
    await expect(submit(upload)).toBeDisabled();
  });
}

for (const [label, fields, headers] of [
  ['dataset name', { dataset: 'other' }, {}],
  ['branch name', {}, { 'Sparkles-Branch': 'dev' }],
  ['branch UUID', {}, { 'Sparkles-Branch-Id': replacementId }],
] as const) {
  test(`a conflicting legacy ${label} retains the batch until history is checked`, async ({
    page,
  }) => {
    await legacyMain(page);
    let posts = 0;
    await page.route('**/scratch/upload?**', (route) => {
      posts++;
      return route.fulfill({ headers, json: { count: 1, ...fields } });
    });
    await page.goto('/ui/datasets/scratch#upload');
    const upload = panel(page);
    await chooser(upload).setInputFiles(file('legacy.csv', 'name\nAlice'));
    await upload.getByLabel('Mapping or template file').setInputFiles(file('map.json', '{}'));
    await submit(upload).click();
    await expect(upload.getByRole('status')).toContainText('Upload outcome unknown');
    await expect(upload.getByRole('listitem')).toContainText('legacy.csv');
    await expect(upload.getByText('map.json', { exact: true })).toBeVisible();
    await expect(upload.getByRole('link', { name: 'Review branch history' })).toBeVisible();
    await expect(submit(upload)).toBeDisabled();
    await upload.getByRole('button', { name: 'I checked history' }).click();
    await expect(submit(upload)).toBeEnabled();
    expect(posts).toBe(1);
  });
}

test('a reviewed 401 refreshes the current caller once without retrying the upload', async ({
  page,
}) => {
  let reads = 0;
  let posts = 0;
  await page.route('**/api/v1/auth/config', (route) =>
    route.fulfill({ json: { enabled: true, methods: ['password'] } }),
  );
  await page.route('**/api/v1/auth/me', (route) => {
    reads++;
    return route.fulfill({
      json: {
        authEnabled: true,
        principal: { kind: 'user', name: 'sam' },
        method: 'session',
        csrfToken: 'same-session',
        server: [],
        datasets: { foaf: 'write' },
        canMintTokens: false,
        logout: true,
      },
    });
  });
  await page.route('**/foaf@dev/upload?**', (route) => {
    posts++;
    return route.fulfill({ status: 401, json: { error: 'Upload declined' } });
  });
  await page.goto('/ui/datasets/foaf?branch=dev#upload');
  const upload = panel(page);
  await chooser(upload).setInputFiles(file('retain.ttl'));
  const initial = reads;
  await submit(upload).click();
  await expect(upload).toContainText('Upload declined');
  await expect(upload.getByRole('listitem')).toContainText('retain.ttl');
  expect(reads).toBe(initial + 1);
  expect(posts).toBe(1);
});

for (const status of [200, 422]) {
  test(`a partial upload reply (HTTP ${status}) retains the files and original graph`, async ({
    page,
  }) => {
    const receipt = await devReceipt(page, 118);
    await page.route('**/foaf@dev/upload?**', (route) =>
      route.fulfill({
        status,
        headers: receipt.headers,
        json: {
          ...(status === 200 ? receipt.json : { error: 'Failed to parse second file' }),
          partial: true,
        },
      }),
    );
    await page.goto('/ui/datasets/foaf?branch=dev#upload');
    const upload = panel(page);
    await chooser(upload).setInputFiles([file('first.ttl'), file('second.ttl')]);
    const graph = upload.getByRole('textbox', { name: /Target graph/ });
    await graph.fill('urn:first');
    await submit(upload).click();
    await expect(upload.getByRole('status')).toContainText('Upload outcome unknown');
    await graph.fill('urn:second');
    await expect(upload.locator('.error-box')).toContainText('urn:first');
    await expect(upload.locator('.error-box')).toContainText('first.ttl, second.ttl');
    await expect(upload.getByRole('listitem')).toHaveCount(2);
    await expect(submit(upload)).toBeDisabled();
    await expect(upload.getByRole('link', { name: 'Show on graph' })).toHaveCount(0);
  });
}
