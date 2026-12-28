// A validation fix must stay on the branch whose data and guard produced it.
import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import { drawnGraph, exploreUrl, validationResultsDialog } from '../helpers/explore';
import { selectDataset } from '../helpers/query';

const EX = 'http://example.org/';
const person = EX + 'p1';

async function fixture(
  request: APIRequestContext,
  page: Page,
  ds: string,
  { extra = '', history = false }: { extra?: string; history?: boolean } = {},
) {
  const update = async (target: string, data: string) => {
    const res = await request.post(`/${target}/update`, {
      headers: { 'Content-Type': 'application/sparql-update' },
      data: `PREFIX ex: <${EX}> ${data}`,
    });
    expect(res.ok(), await res.text()).toBe(true);
  };
  const made = await request.post('/api/v1/datasets', {
    data: { dbName: ds, dbType: history ? 'persistent' : 'mem' },
  });
  expect(made.ok()).toBe(true);
  await update(ds, `INSERT DATA { ex:p1 a ex:Person ; ex:name "Main" . ${extra} }`);
  const fork = await request.post(`/api/v1/datasets/${ds}/branches`, { data: { name: 'draft' } });
  expect(fork.ok()).toBe(true);
  await update(`${ds}@draft`, 'DELETE DATA { ex:p1 ex:name "Main" }');
  // The same node has a different violation on each branch.
  for (const [suffix, path] of [
    ['', 'email'],
    ['?branch=draft', 'name'],
  ]) {
    const guard = await request.put(`/api/v1/datasets/${ds}/settings/validation${suffix}`, {
      data: {
        mode: 'warn',
        shapes: {
          inline: `@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <${EX}> .
            ex:PersonShape a sh:NodeShape ; sh:targetClass ex:Person ;
              sh:property [ sh:path ex:${path} ; sh:minCount 1 ] .`,
        },
      },
    });
    expect(guard.ok(), await guard.text()).toBe(true);
  }
  await selectDataset(page, ds);
}

async function draftHeaders(request: APIRequestContext, ds: string) {
  const { datasetId, branches } = await (
    await request.get(`/api/v1/datasets/${ds}/branches`)
  ).json();
  const draft = branches.find((b: { name: string }) => b.name === 'draft');
  return {
    'Sparkles-Branch': 'draft',
    'Sparkles-Branch-Id': draft.id,
    'Sparkles-Dataset-Id': datasetId,
    'Sparkles-Commit': String(draft.head),
  };
}

async function suggest(page: Page) {
  // The canvas badge can move while the graph settles, or sit behind the dialog.
  await page.getByRole('button', { name: /p1, 1 violation/ }).press('Enter');
  const panel = validationResultsDialog(page);
  await panel.getByRole('button', { name: 'Suggest fix' }).click();
  return panel.getByRole('textbox', { name: 'Suggested update' });
}

test('guard, preview, receipt and recheck belong to draft and leave main unchanged', async ({
  page,
  request,
}) => {
  const ds = 'overlay-write';
  await fixture(request, page, ds);
  const head = async (branch: string) =>
    (await (await request.get(`/api/v1/datasets/${ds}/branches/${branch}`)).json()).head;
  const names = async (target: string) => {
    const res = await request.get(`/${target}/sparql`, {
      params: { query: `SELECT ?v WHERE { <${person}> <${EX}name> ?v }` },
      headers: { Accept: 'application/sparql-results+json' },
    });
    return (await res.json()).results.bindings.map((b: { v: { value: string } }) => b.v.value);
  };
  const main = await head('main');
  const draft = await head('draft');
  expect(await names(ds)).toEqual(['Main']);
  expect(await names(ds + '@draft')).toEqual([]);
  const calls: string[] = [];
  const diffLabels: string[] = [];
  page.on('request', (r) => {
    const u = new URL(r.url());
    if (r.postData()?.startsWith('SELECT ?s ?d ?k WHERE')) diffLabels.push(u.pathname);
    if (
      /\/(shacl|shex|update)$/.test(u.pathname) ||
      u.pathname === `/api/v1/datasets/${ds}/settings/validation`
    )
      calls.push(u.pathname + u.search);
  });
  await page.goto(exploreUrl(ds, person, '&branch=draft'));
  const editor = await suggest(page);
  expect(await editor.inputValue()).toContain(`<${EX}name> ?value`);
  await editor.fill((await editor.inputValue()).replace('?value .', '"Draft" .'));
  const panel = validationResultsDialog(page);
  await panel.getByRole('button', { name: 'Preview' }).click();
  await expect(panel).toContainText(`Preview for ${ds} / draft at commit ${draft}`);
  expect(await head('draft')).toBe(draft);
  await expect.poll(() => diffLabels).toEqual([`/${ds}@draft/sparql`]);
  const apply = panel.getByRole('button', { name: `Apply to ${ds} / draft` });
  await apply.click();
  await expect(panel).toContainText(`Applied to ${ds} / draft at commit ${draft + 1}`);
  await expect(page.getByRole('button', { name: /p1, 1 violation/ })).toHaveCount(0);
  expect(await names(ds + '@draft')).toEqual(['Draft']);
  expect(await head('main')).toBe(main);
  expect(await names(ds)).toEqual(['Main']);
  // A late branch-head refresh may cause an extra validation before preview.
  const validate = `/${ds}@draft/shacl?shapes=guard`;
  expect(calls.slice(0, 3)).toEqual([
    validate,
    `/api/v1/datasets/${ds}/settings/validation?branch=draft`,
    validate,
  ]);
  expect(calls.filter((path) => path !== validate)).toEqual([
    `/api/v1/datasets/${ds}/settings/validation?branch=draft`,
    `/${ds}@draft/update?changes=20`,
    `/${ds}@draft/update?receipt=true`,
  ]);
  expect(calls.at(-1)).toBe(validate);
});

// Follow a client-side link so the same Explore page and drawing survive navigation.
async function switchBranch(page: Page, url: string) {
  await page.evaluate((href) => {
    const a = document.createElement('a');
    a.href = href;
    document.body.append(a);
    a.click();
    a.remove();
  }, url);
  await page.waitForURL(url);
}

test('switching branches discards the preview even for the same focus and update text', async ({
  page,
  request,
}) => {
  const ds = 'overlay-switch';
  await fixture(request, page, ds);
  const draft = exploreUrl(ds, person, '&branch=draft');
  await page.goto(draft);
  const editor = await suggest(page);
  const text = (await editor.inputValue()).replace('?value .', '"Draft" .');
  await editor.fill(text);
  const panel = validationResultsDialog(page);
  await panel.getByRole('button', { name: 'Preview' }).click();
  await expect(panel.getByRole('button', { name: `Apply to ${ds} / draft` })).toBeEnabled();
  await switchBranch(page, exploreUrl(ds, person));
  await expect(panel).toHaveCount(0);
  const main = await suggest(page);
  expect(await main.inputValue()).toContain(`<${EX}email> ?value`);
  await main.fill(text);
  await expect(panel.getByRole('button', { name: `Apply to ${ds} / main` })).toBeDisabled();
  await switchBranch(page, draft);
  await expect(panel).toHaveCount(0);
  await (await suggest(page)).fill(text);
  await expect(panel.getByRole('button', { name: `Apply to ${ds} / draft` })).toBeDisabled();
  await panel.getByRole('button', { name: 'Open in Query' }).click();
  await expect(page.getByRole('button', { name: /^Options\b.*\bdraft\b/ })).toBeVisible();
});

test('a draft preview without branch confirmation cannot enable Apply', async ({
  page,
  request,
}) => {
  const ds = 'overlay-unconfirmed';
  await fixture(request, page, ds);
  await page.goto(exploreUrl(ds, person, '&branch=draft'));
  const editor = await suggest(page);
  await editor.fill((await editor.inputValue()).replace('?value .', '"Draft" .'));
  await page.route(`**/${ds}@draft/update?changes=20`, (route) =>
    route.fulfill({
      json: { dataset: ds, head: 1, dryRun: true, outcome: 'commit', wouldCommit: true },
    }),
  );
  const panel = validationResultsDialog(page);
  await panel.getByRole('button', { name: 'Preview' }).click();
  await expect(panel.getByRole('alert')).toContainText('did not confirm the selected branch draft');
  await expect(panel.getByRole('button', { name: /Apply to/ })).toBeDisabled();
});

test('family editor shapes and the values in a suggestion use draft data', async ({
  page,
  request,
}) => {
  const ds = 'overlay-editor';
  await fixture(request, page, ds);
  const add = await request.post(`/${ds}@draft/update`, {
    headers: { 'Content-Type': 'application/sparql-update' },
    data: `INSERT DATA { <${person}> <${EX}name> "One", "Two" }`,
  });
  expect(add.ok()).toBe(true);
  const shapes = `<${EX}Shape> <http://www.w3.org/ns/shacl#maxCount> 1 .`;
  await page.addInitScript(
    ([family, text]) => {
      localStorage.setItem(`sparkles.shacl.${family}`, JSON.stringify(text));
    },
    [ds, shapes],
  );
  // The mock supports guard validation only. Serve just the editor report here
  // and let the actual SELECT read the two draft values.
  await page.route(`**/${ds}@draft/shacl?target=*`, async (route) => {
    expect(route.request().postData()).toBe(shapes);
    await route.fulfill({
      headers: await draftHeaders(request, ds),
      json: {
        results: [
          {
            focusNode: { type: 'uri', value: person },
            resultPath: { type: 'uri', value: EX + 'name' },
            sourceConstraintComponent: {
              type: 'uri',
              value: 'http://www.w3.org/ns/shacl#MaxCountConstraintComponent',
            },
          },
        ],
      },
    });
  });
  await page.goto(exploreUrl(ds, person, '&branch=draft'));
  await expect(page.getByRole('region', { name: 'Validation overlay' })).toContainText('0 of');
  await page.getByRole('button', { name: /^Lenses/ }).click();
  await page.getByRole('combobox', { name: 'Validation source' }).selectOption('editor');
  await page.keyboard.press('Escape');
  const text = await (await suggest(page)).inputValue();
  expect(text).toContain('"One"');
  expect(text).toContain('"Two"');
  expect(text).not.toContain('"Main"');
});

// The mock resolves fromBranch and toBranch on the family route only.
async function routeComparison(page: Page, ds: string) {
  await page.route(`**/api/v1/datasets/${ds}/diff?*branch=draft*`, (route) => {
    const url = new URL(route.request().url());
    expect(url.searchParams.get('toBranch')).toBe('draft');
    expect(url.searchParams.get('fromBranch')).toBe('main');
    url.pathname = `/api/v1/datasets/${ds}/diff`;
    return route.continue({ url: url.href });
  });
}

test('a comparison still validates draft but cannot send a head-only update', async ({
  page,
  request,
}) => {
  const ds = 'overlay-compare';
  await fixture(request, page, ds);
  await routeComparison(page, ds);
  await page.goto(exploreUrl(ds, person, '&branch=draft&against=main'));
  await page.getByRole('button', { name: /p1, 1 violation/ }).click();
  const panel = validationResultsDialog(page);
  await expect(panel).toContainText(`${ds} / draft`);
  await expect(panel.getByRole('button', { name: 'Suggest fix' })).toBeDisabled();
  await expect(panel.getByRole('button', { name: 'Open in Query' })).toHaveCount(0);
});

test('a late draft receipt cannot update the main panel or start a main recheck', async ({
  page,
  request,
}) => {
  const ds = 'overlay-late';
  await fixture(request, page, ds);
  await page.goto(exploreUrl(ds, person, '&branch=draft'));
  const editor = await suggest(page);
  await editor.fill((await editor.inputValue()).replace('?value .', '"Draft" .'));
  const panel = validationResultsDialog(page);
  await panel.getByRole('button', { name: 'Preview' }).click();
  const url = `**/${ds}@draft/update?receipt=true`;
  const held = Promise.withResolvers<void>();
  const committed = Promise.withResolvers<void>();
  await page.route(url, async (route) => {
    const response = await route.fetch();
    committed.resolve();
    await held.promise;
    await route.fulfill({ response });
  });
  try {
    await panel.getByRole('button', { name: /Apply to/ }).click();
    await committed.promise;
    await switchBranch(page, exploreUrl(ds, person));
    const main = await suggest(page);
    expect(await main.inputValue()).toContain(`<${EX}email> ?value`);
    const calls: string[] = [];
    page.on('request', (r) => {
      if (r.url().includes('/shacl?')) calls.push(r.url());
    });
    const receipt = page.waitForResponse(url);
    held.resolve();
    await (await receipt).finished();
    await expect(panel).not.toContainText('Applied to');
    await expect(panel.getByRole('button', { name: `Apply to ${ds} / main` })).toBeDisabled();
    expect(calls).toEqual([]);
  } finally {
    held.resolve();
  }
});

// These regressions exercise client-side changes while the same page is mounted.
async function readyToApply(page: Page, request: APIRequestContext, ds: string) {
  await fixture(request, page, ds);
  await page.goto(exploreUrl(ds, person, '&branch=draft'));
  const editor = await suggest(page);
  await editor.fill((await editor.inputValue()).replace('?value .', '"Draft" .'));
  const panel = validationResultsDialog(page);
  await panel.getByRole('button', { name: 'Preview' }).click();
  const apply = panel.getByRole('button', { name: /Apply to/ });
  await expect(apply).toBeEnabled();
  return { panel, apply };
}

test('X01 confirms a Rust receipt with no commit origin branch', async ({ page, request }) => {
  const ds = 'overlay-rust';
  const { panel, apply } = await readyToApply(page, request, ds);
  await page.route(`**/${ds}@draft/update?receipt=true`, async (route) => {
    const response = await route.fetch();
    const body = await response.json();
    delete body.commit.branch;
    delete body.commit.branchId;
    await route.fulfill({ response, json: body });
  });
  await apply.click();
  await expect(panel).toContainText(`Applied to ${ds} / draft at commit`);
});

test('X01 refuses an unchanged receipt with a mismatched serving branch', async ({
  page,
  request,
}) => {
  const ds = 'overlay-unverified';
  const { panel, apply } = await readyToApply(page, request, ds);
  await page.route(`**/${ds}@draft/update?receipt=true`, async (route) => {
    const response = await route.fetch();
    const body = await response.json();
    body.committed = false;
    await route.fulfill({
      response,
      headers: { ...response.headers(), 'sparkles-branch': 'elsewhere' },
      json: body,
    });
  });
  await apply.click();
  await expect(panel.getByRole('alert')).toContainText('Could not confirm');
  await expect(panel).not.toContainText('No changes to');
  await expect(apply).toBeDisabled();
});

for (const selector of ['at=commit:1', 'against=main']) {
  test(`X01 retires an approved fix on same-page navigation to ${selector}`, async ({
    page,
    request,
  }) => {
    const ds = selector.startsWith('at') ? 'overlay-past-link' : 'overlay-compare-link';
    const { panel, apply } = await readyToApply(page, request, ds);
    const draft = exploreUrl(ds, person, '&branch=draft');
    if (selector === 'against=main') await routeComparison(page, ds);
    await switchBranch(page, draft + '&' + selector);
    await expect(apply).toHaveCount(0);
    await expect(panel.getByRole('button', { name: 'Open in Query' })).toHaveCount(0);
    await expect(page.getByRole('region', { name: 'Graph history time slider' })).toBeVisible();
    await switchBranch(page, draft);
    await expect(page.getByRole('region', { name: 'Graph history time slider' })).toHaveCount(0);
    await suggest(page);
    await expect(apply).toBeDisabled();
  });
}

test('X01 refuses a replacement draft with the same name and head', async ({ page, request }) => {
  const ds = 'overlay-replaced';
  const { panel, apply } = await readyToApply(page, request, ds);
  const path = `/api/v1/datasets/${ds}/branches`;
  const before = await (await request.get(path + '/draft')).json();
  expect((await request.delete(path + '/draft?force=true')).ok()).toBe(true);
  expect((await request.post(path, { data: { name: 'draft' } })).ok()).toBe(true);
  expect(
    (
      await request.post(`/${ds}@draft/update`, {
        headers: { 'Content-Type': 'application/sparql-update' },
        data: 'INSERT DATA { <urn:new> <urn:p> 1 }',
      })
    ).ok(),
  ).toBe(true);
  const after = await (await request.get(path + '/draft')).json();
  expect(after.id).not.toBe(before.id);
  expect(after.head).toBe(before.head);
  const writes: string[] = [];
  page.on('request', (r) => {
    if (r.url().includes('/update?receipt')) writes.push(r.url());
  });
  await apply.click();
  await expect(panel.getByRole('alert')).toContainText('Refresh');
  expect(writes).toEqual([]);
  await expect(apply).toBeDisabled();
  expect((await (await request.get(path + '/draft')).json()).head).toBe(after.head);
});

test('X01 discards guard results before a delayed editor report', async ({ page, request }) => {
  const ds = 'overlay-source';
  await page.addInitScript(
    (name) => localStorage.setItem(`sparkles.shacl.${name}`, JSON.stringify('<urn:s> <urn:p> 1 .')),
    ds,
  );
  const { panel } = await readyToApply(page, request, ds);
  const held = Promise.withResolvers<void>();
  const started = Promise.withResolvers<void>();
  await page.route(`**/${ds}@draft/shacl?target=*`, async (route) => {
    started.resolve();
    await held.promise;
    await route.fulfill({ headers: await draftHeaders(request, ds), json: { results: [] } });
  });
  try {
    await page.getByRole('button', { name: /^Lenses/ }).click();
    await page.getByRole('combobox', { name: 'Validation source' }).selectOption('editor');
    await page.keyboard.press('Escape');
    await started.promise;
    await expect(panel.getByRole('button', { name: 'Suggest fix' })).toHaveCount(0);
    await expect(panel.getByRole('textbox', { name: 'Suggested update' })).toHaveCount(0);
    held.resolve();
    await expect(page.getByRole('region', { name: 'Validation overlay' })).toContainText('0 of');
    await expect(panel.getByRole('button', { name: /Apply to/ })).toHaveCount(0);
  } finally {
    held.resolve();
  }
});

test('X01 blocks Apply and Query when the branch cannot be verified', async ({ page, request }) => {
  const ds = 'overlay-missing-list';
  const { panel, apply } = await readyToApply(page, request, ds);
  const writes: string[] = [];
  page.on('request', (r) => {
    if (r.url().includes('/update?receipt')) writes.push(r.url());
  });
  await page.route(`**/api/v1/datasets/${ds}/branches`, (route) =>
    route.fulfill({ status: 403, json: { error: 'unavailable' } }),
  );
  await apply.click();
  await expect(panel.getByRole('alert')).toContainText('Refresh');
  await expect(apply).toBeDisabled();
  expect(writes).toEqual([]);
  const check = page.waitForResponse(`**/api/v1/datasets/${ds}/branches`);
  await panel.getByRole('button', { name: 'Open in Query' }).click();
  await check;
  await expect(panel.getByRole('alert')).toContainText('Refresh');
  await expect(page).toHaveURL(/explore/);
});

async function insertEdge(request: APIRequestContext, target: string, to: string) {
  const response = await request.post(`/${target}/update`, {
    headers: { 'Content-Type': 'application/sparql-update' },
    data: `INSERT DATA { <${person}> <${EX}knows> <${EX}${to}> }`,
  });
  expect(response.ok(), await response.text()).toBe(true);
}

for (const selector of ['at=commit:1', 'from=commit:1', 'against=main', 'strip']) {
  test(`X01 resource link preserves ${selector} after loading another strip`, async ({
    page,
    request,
  }) => {
    const ds = 'overlay-resource-' + selector.split('=')[0];
    await fixture(request, page, ds, { extra: 'ex:p2 a ex:Person .', history: true });
    if (selector === 'against=main') await routeComparison(page, ds);
    const stripOnly = selector === 'strip';
    const state = stripOnly ? 'at=commit:1' : selector;
    const suffix = '&branch=draft' + (stripOnly ? '' : '&' + state);
    await page.goto(exploreUrl(ds, person, suffix));
    const strip = page.getByRole('region', { name: 'Resource history time slider' });
    if (stripOnly) {
      await page
        .getByRole('complementary', { name: 'Resource details' })
        .getByRole('button', { name: 'History', exact: true })
        .click();
      await strip.getByRole('slider', { name: 'Commit', exact: true }).press('Home');
      await page.waitForURL((url) => url.searchParams.get('at') === 'commit:1');
    }
    await expect(strip).toBeVisible({ timeout: 15000 });
    const next = exploreUrl(ds, EX + 'p2', '&branch=draft');
    await switchBranch(page, next + '&' + state);
    const badge = page.getByRole('button', { name: /p2, 1 violation/ });
    await badge.press('Enter');
    const panel = validationResultsDialog(page);
    await expect(panel.getByRole('button', { name: 'Suggest fix' })).toBeDisabled();
    if (state.startsWith('at=')) await expect(panel).toContainText('at commit 1');
    else
      await expect(
        page
          .getByRole('region', { name: 'Graph history time slider' })
          .getByRole('button', { name: 'Compare', exact: true }),
      ).toHaveAttribute('aria-pressed', 'true');
    await switchBranch(page, next);
    await expect(panel.getByRole('button', { name: 'Suggest fix' })).toBeEnabled();
  });
}

test('X01 combined branch and time navigation expands only the destination graph', async ({
  page,
  request,
}) => {
  const ds = 'overlay-combined';
  await fixture(request, page, ds, { history: true });
  await insertEdge(request, ds, 'mainOnly');
  await insertEdge(request, ds + '@draft', 'pastDraft');
  const seq = (await draftHeaders(request, ds))['Sparkles-Commit'];
  await insertEdge(request, ds + '@draft', 'latestDraft');
  const main = exploreUrl(ds, person);
  await page.goto(main);
  const labels = async () => (await drawnGraph(page)).nodes.map(([label]) => label).join(' ');
  await expect.poll(labels, { timeout: 15000 }).toContain('mainOnly');
  // Make the first expansion finish after any synchronous reset of the drawing.
  await page.route(`**/${ds}*/sparql*`, (route) => {
    const url = new URL(route.request().url());
    url.searchParams.set('mockDelay', '120');
    return route.continue({ url: url.href });
  });
  await switchBranch(page, exploreUrl(ds, person, '&branch=draft&at=commit:' + seq));
  await expect.poll(labels, { timeout: 15000 }).toContain('pastDraft');
  expect(await labels()).not.toMatch(/latestDraft|mainOnly/);
  await switchBranch(page, main);
  await expect.poll(labels, { timeout: 15000 }).toContain('mainOnly');
  expect(await labels()).not.toMatch(/Draft/);
});

for (const change of ['lens', 'source', 'history', 'editor']) {
  test(`X01 cached graph cannot follow a replacement across ${change} changes`, async ({
    page,
    request,
  }) => {
    const ds = 'overlay-cache-' + change;
    await fixture(request, page, ds, { history: true });
    const editor = change === 'editor';
    if (editor)
      await page.addInitScript((name) => {
        localStorage.setItem('sparkles.explore.validation', 'true');
        localStorage.setItem(`sparkles.shacl.${name}`, JSON.stringify('<urn:s> <urn:p> 1 .'));
      }, ds);
    // The mock has no ShEx or editor endpoint. Resolve the serving UUID through
    // its real branch list, including after the old draft is deleted.
    await page.route(`**/${ds}@draft/shacl?shapes=guard`, (route) =>
      route.fulfill({
        status: editor ? 404 : 400,
        json: { error: editor ? 'No guard' : 'The guard validates ShEx' },
      }),
    );
    let graph = 'urn:g1';
    await page.route(`**/api/v1/datasets/${ds}/settings/validation?branch=draft`, async (route) =>
      route.fulfill({
        headers: await draftHeaders(request, ds),
        json: editor
          ? { config: null, unionDefaultGraph: graph === 'urn:g2' }
          : { language: 'shex', config: { dataGraph: [graph] } },
      }),
    );
    const node = { type: 'uri', value: person };
    await page.route(`**/${ds}@draft/${editor ? 'shacl?target=' : 'shex?'}*`, async (route) =>
      route.fulfill({
        headers: await draftHeaders(request, ds),
        json: {
          results: [
            editor
              ? {
                  focusNode: node,
                  resultPath: { type: 'uri', value: EX + 'name' },
                  sourceConstraintComponent: {
                    type: 'uri',
                    value: 'http://www.w3.org/ns/shacl#MinCountConstraintComponent',
                  },
                }
              : {
                  status: 'nonconformant',
                  node,
                  appinfo: {
                    failures: [{ kind: 'cardinality', min: 1, count: 0, predicate: EX + 'name' }],
                  },
                },
          ],
        },
      }),
    );
    const url = exploreUrl(ds, person, '&branch=draft');
    await page.goto(url);
    const initial = await (await suggest(page)).inputValue();
    if (editor) expect(initial).not.toContain('GRAPH');
    else expect(initial).toContain('GRAPH <urn:g1>');
    const source = change === 'source';
    const picker = page.getByRole('combobox', { name: source ? 'Validation source' : 'Badges' });
    if (change !== 'history') {
      await page.getByRole('button', { name: /^Lenses/ }).click();
      await picker.selectOption(source ? 'graph' : 'none');
      await expect(validationResultsDialog(page).getByRole('textbox')).toHaveCount(0);
    }
    const path = `/api/v1/datasets/${ds}/branches`;
    expect((await request.delete(path + '/draft?force=true')).ok()).toBe(true);
    expect((await request.post(path, { data: { name: 'draft' } })).ok()).toBe(true);
    graph = 'urn:g2';
    if (change === 'history') await switchBranch(page, url + '&at=commit:1');
    else {
      await picker.selectOption(source ? 'guard' : 'validation');
      await page.keyboard.press('Escape');
    }
    const overlay = page.getByRole('region', { name: 'Validation overlay' });
    await expect(overlay).toContainText('Refresh Explore');
    await expect(page.getByRole('button', { name: /p1, 1 violation/ })).toHaveCount(0);
    if (change === 'history') await switchBranch(page, url);
    await page.reload();
    const refreshed = await (await suggest(page)).inputValue();
    expect(refreshed).toContain(editor ? 'GRAPH ?graph' : 'GRAPH <urn:g2>');
  });
}

test('a concurrent write after the final check requires a new review', async ({
  page,
  request,
}) => {
  const ds = 'overlay-late-write';
  const { panel, apply } = await readyToApply(page, request, ds);
  const before = await draftHeaders(request, ds);
  const url = `**/${ds}@draft/update?receipt=true`;
  const attempts: string[] = [];
  await page.route(url, async (route) => {
    attempts.push(route.request().postData()!);
    const other = await request.post(`/${ds}@draft/update`, {
      headers: { 'Content-Type': 'application/sparql-update' },
      data: 'INSERT DATA { <urn:other> <urn:p> 1 }',
    });
    expect(other.ok()).toBe(true);
    await route.continue();
  });
  const response = page.waitForResponse(url);
  await apply.click();
  expect((await response).status()).toBe(412);
  await expect(panel.getByRole('alert')).toContainText('Refresh');
  await expect(apply).toBeDisabled();
  await expect(panel).not.toContainText('Applied to');
  expect(attempts).toHaveLength(1);
  expect(Number((await draftHeaders(request, ds))['Sparkles-Commit'])).toBe(
    Number(before['Sparkles-Commit']) + 1,
  );
  await page.unroute(url);
  await page.reload();
  const editor = await suggest(page);
  await editor.fill((await editor.inputValue()).replace('?value .', '"New review" .'));
  await panel.getByRole('button', { name: 'Preview' }).click();
  await apply.click();
  await expect(panel).toContainText('Applied to');
});

test('editing then restoring the previewed text cannot restore approval', async ({
  page,
  request,
}) => {
  const ds = 'overlay-restored-text';
  const { panel, apply } = await readyToApply(page, request, ds);
  const editor = panel.getByRole('textbox', { name: 'Suggested update' });
  const text = await editor.inputValue();
  await editor.fill(text + '\n');
  await editor.fill(text);
  await expect(apply).toBeDisabled();
  await panel.getByRole('button', { name: 'Preview' }).click();
  await expect(apply).toBeEnabled();
});

test('a preview-only peer can show changes but cannot authorize Apply', async ({
  page,
  request,
}) => {
  const ds = 'overlay-old-peer';
  await fixture(request, page, ds);
  const calls: string[] = [];
  await page.route(`**/${ds}@draft/update*`, async (route) => {
    calls.push(route.request().url());
    const response = await route.fetch();
    const headers = response.headers();
    delete headers['accept-post'];
    await route.fulfill({ response, headers });
  });
  await page.goto(exploreUrl(ds, person, '&branch=draft'));
  const editor = await suggest(page);
  await editor.fill((await editor.inputValue()).replace('?value .', '"Report only" .'));
  const panel = validationResultsDialog(page);
  await panel.getByRole('button', { name: 'Preview' }).click();
  await expect(panel).toContainText('The update would commit.');
  await expect(panel.getByRole('button', { name: /Apply to/ })).toBeDisabled();
  await expect(panel).toContainText('does not advertise conditional Apply');
  expect(calls).toHaveLength(1);
});

test('a lost Apply response is unknown and cannot be resubmitted', async ({ page, request }) => {
  const ds = 'overlay-lost-reply';
  const { panel, apply } = await readyToApply(page, request, ds);
  const posts: string[] = [];
  await page.route(`**/${ds}@draft/update*`, async (route) => {
    posts.push(route.request().url());
    await route.abort();
  });
  await apply.click();
  await expect(panel.getByRole('alert')).toContainText('Could not confirm');
  await expect(apply).toBeDisabled();
  await expect(panel.getByRole('button', { name: 'Preview' })).toBeDisabled();
  await expect(panel.getByRole('button', { name: 'Open in Query' })).toBeDisabled();
  expect(posts).toHaveLength(1);
});

for (const [status, code] of [
  [404, 'no-such-branch'],
  [415, 'unsupported-media-type'],
] as const) {
  test(`Apply refusal ${status} consumes approval without a fallback`, async ({
    page,
    request,
  }) => {
    const ds = `overlay-refused-${status}`;
    const { panel, apply } = await readyToApply(page, request, ds);
    const posts: string[] = [];
    await page.route(`**/${ds}@draft/update*`, async (route) => {
      posts.push(route.request().headers()['content-type']);
      await route.fulfill({ status, json: { code, error: 'Unsupported representation' } });
    });
    await apply.click();
    await expect(panel.getByRole('alert')).toContainText(
      status === 404 ? 'Refresh' : 'Unsupported',
    );
    await expect(apply).toBeDisabled();
    expect(posts).toEqual(['application/vnd.sparkles.update-apply+json']);
  });
}

test('a syntax change while checking the reviewed editor shapes prevents dispatch', async ({
  page,
  request,
}) => {
  const ds = 'overlay-syntax';
  await fixture(request, page, ds);
  await page.addInitScript((name) => {
    localStorage.setItem(`sparkles.shacl.${name}`, JSON.stringify('<urn:s> <urn:p> 1 .'));
  }, ds);
  await page.route(`**/${ds}@draft/shacl?target=*`, async (route) => {
    await route.fulfill({
      headers: await draftHeaders(request, ds),
      json: {
        results: [
          {
            focusNode: { type: 'uri', value: person },
            resultPath: { type: 'uri', value: EX + 'name' },
            sourceConstraintComponent: {
              type: 'uri',
              value: 'http://www.w3.org/ns/shacl#MinCountConstraintComponent',
            },
          },
        ],
      },
    });
  });
  await page.goto(exploreUrl(ds, person, '&branch=draft'));
  await expect(page.getByRole('button', { name: /p1, 1 violation/ })).toBeVisible();
  await page.getByRole('button', { name: /^Lenses/ }).click();
  await page.getByRole('combobox', { name: 'Validation source' }).selectOption('editor');
  await page.keyboard.press('Escape');
  const editor = await suggest(page);
  await editor.fill((await editor.inputValue()).replace('?value .', '"Draft" .'));
  const panel = validationResultsDialog(page);
  await panel.getByRole('button', { name: 'Preview' }).click();
  const apply = panel.getByRole('button', { name: /Apply to/ });
  await expect(apply).toBeEnabled();
  const writes: string[] = [];
  page.on('request', (r) => {
    if (r.url().includes('/update')) writes.push(r.url());
  });
  await page.route(`**/api/v1/datasets/${ds}/branches`, async (route) => {
    const response = await route.fetch();
    await page.evaluate(
      (name) => localStorage.setItem(`sparkles.shacl.syntax.${name}`, JSON.stringify('shaclc')),
      ds,
    );
    await route.fulfill({ response });
  });
  await apply.click();
  await expect(editor).toHaveCount(0);
  expect(writes).toEqual([]);
});

for (const lost of [false, true]) {
  test(`a head refresh during Apply preserves a ${lost ? 'lost' : 'verified'} receipt outcome`, async ({
    page,
    request,
  }) => {
    const ds = `overlay-held-${lost}`;
    const releaseHead = Promise.withResolvers<void>();
    const committed = Promise.withResolvers<void>();
    const releaseReceipt = Promise.withResolvers<void>();
    // The SHACL probe supplies its own identity. Delay only the page's initial
    // branch head, leaving the final pre-dispatch lookup free to complete.
    await page.route(
      `**/api/v1/datasets/${ds}/branches`,
      async (route) => {
        const response = await route.fetch();
        await releaseHead.promise;
        await route.fulfill({ response });
      },
      { times: 1 },
    );
    try {
      const { panel, apply } = await readyToApply(page, request, ds);
      await page.route(`**/${ds}@draft/update?receipt=true`, async (route) => {
        const response = await route.fetch();
        committed.resolve();
        await releaseReceipt.promise;
        if (lost) await route.abort();
        else await route.fulfill({ response });
      });
      await apply.click();
      await committed.promise;
      const refreshed = page.waitForResponse(`**/${ds}@draft/shacl?shapes=guard`);
      releaseHead.resolve();
      await refreshed;
      await expect(page.getByRole('button', { name: /p1, 1 violation/ })).toHaveCount(0);
      releaseReceipt.resolve();
      await expect(panel).toContainText(lost ? 'Could not confirm' : 'Applied to');
      await expect(apply).toBeDisabled();
    } finally {
      releaseHead.resolve();
      releaseReceipt.resolve();
    }
  });
}

for (const [status, code] of [
  [422, 'rejected'],
  [412, 'precondition-failed'],
  [404, 'no-such-branch'],
] as const) {
  test(`Apply error ${status} mixed with a receipt stays unknown`, async ({ page, request }) => {
    const ds = `overlay-contradiction-${status}`;
    const { panel, apply } = await readyToApply(page, request, ds);
    await page.route(`**/${ds}@draft/update?receipt=true`, async (route) => {
      const response = await route.fetch();
      await route.fulfill({
        response,
        status,
        json: { ...(await response.json()), code, error: 'Refused' },
      });
    });
    await apply.click();
    await expect(panel.getByRole('alert')).toContainText('Could not confirm');
    await expect(panel.getByRole('button', { name: 'Open in Query' })).toBeDisabled();
    await expect(apply).toBeDisabled();
  });
}
