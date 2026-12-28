// The validation overlay of Explore against a real server
// (docs/specs/U07-data-quality-and-schema-diagram.md §11.8, A10, A11 and A13). The guard
// is configured through the API as write-validation.spec.ts configures it through the UI.

import type { APIRequestContext } from '@playwright/test';
import { anonymous, expect, open, server } from './fixtures';
import {
  exploreUrl,
  lensesMenu,
  validationBadges as badgesOf,
  validationResultsDialog,
} from '../helpers/explore';

const EX = 'http://example.org/';
const SHAPES = `@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <${EX}> .
ex:PersonShape a sh:NodeShape ; sh:targetClass ex:Person ;
  sh:property [ sh:path ex:name ; sh:minCount 1 ] .`;
const DATA = `PREFIX ex: <${EX}> INSERT DATA {
  ex:p1 a ex:Person ; ex:knows ex:p2, ex:p3 . ex:p2 a ex:Person . ex:p3 a ex:Person .
  ex:p4 a ex:Person ; ex:name "Dee" . ex:p1 ex:knows ex:p4 . }`;

async function dataset(request: APIRequestContext, name: string, headers = {}) {
  const made = await request.post('/api/v1/datasets', {
    data: { dbName: name, dbType: 'mem' },
    headers,
  });
  expect(made.ok() || made.status() === 409, await made.text()).toBe(true);
  const u = await request.post(`/${name}/update`, {
    headers: { ...headers, 'Content-Type': 'application/sparql-update' },
    data: DATA,
  });
  expect(u.ok(), await u.text()).toBe(true);
  const g = await request.put(`/api/v1/datasets/${name}/settings/validation`, {
    headers,
    data: { mode: 'warn', shapes: { inline: SHAPES } },
  });
  expect(g.ok(), await g.text()).toBe(true);
}

open('A10 and A11: badges, and a fix previewed and run', async ({ page, request }) => {
  await dataset(request, 'overlay');
  await page.goto(exploreUrl('overlay', `${EX}p1`));
  await expect
    .poll(async () => Object.keys(await badgesOf(page)).length, { timeout: 20_000 })
    .toBe(3);
  const b = await badgesOf(page);
  for (const p of ['p1', 'p2', 'p3']) expect(b[`<${EX}${p}>`]).toBe('✕1');
  expect(b[`<${EX}p4>`]).toBeUndefined();
  // the badge channel's validation lens, on by default with a guard
  await page.getByRole('button', { name: /^Lenses/ }).click();
  const menu = lensesMenu(page);
  await expect(menu.getByRole('combobox', { name: 'Badges' })).toHaveValue('validation');
  await page.keyboard.press('Escape');
  // the list view's column
  await page.getByRole('button', { name: 'List', exact: true }).click();
  await expect(page.getByRole('row').filter({ hasText: 'p2' }).first()).toContainText(
    '1 violation',
  );
  await page.getByRole('button', { name: 'List', exact: true }).click();

  await page.getByRole('button', { name: /p2, 1 violation/ }).click();
  const panel = validationResultsDialog(page);
  await panel.getByRole('button', { name: 'Suggest fix' }).click();
  const editor = panel.getByRole('textbox', { name: 'Suggested update' });
  const text = await editor.inputValue();
  expect(text).toContain(`INSERT DATA {\n  <${EX}p2> <${EX}name> ?value .\n}`);
  await editor.fill(text.replace('?value .', '"Ana" .'));
  await panel.getByRole('button', { name: 'Preview' }).click();
  await expect(panel).toContainText('The update would commit.');
  // The candidate check covers p2 even while p1 and p3 still have violations.
  await expect(panel).toContainText('The guard would resolve this result.');
  // nothing committed by the preview
  const before = await (await request.get('/api/v1/datasets/overlay/commits?limit=1')).json();
  await panel.getByRole('button', { name: 'Apply to overlay / main' }).click();
  await expect.poll(async () => (await badgesOf(page))[`<${EX}p2>`]).toBeUndefined();
  expect((await badgesOf(page))[`<${EX}p3>`]).toBe('✕1');
  const after = await (await request.get('/api/v1/datasets/overlay/commits?limit=1')).json();
  expect(after.head).toBe(before.head + 1);
});

open('a ShEx guard badges the nodes that do not conform', async ({ page, request }) => {
  const made = await request.post('/api/v1/datasets', {
    data: { dbName: 'overlay-shex', dbType: 'mem' },
  });
  expect(made.ok() || made.status() === 409).toBe(true);
  expect(
    (
      await request.post('/overlay-shex/update', {
        headers: { 'Content-Type': 'application/sparql-update' },
        data: DATA,
      })
    ).ok(),
  ).toBe(true);
  const g = await request.put('/api/v1/datasets/overlay-shex/settings/validation', {
    data: {
      language: 'shex',
      mode: 'warn',
      schema: { inline: `PREFIX ex: <${EX}> ex:S { ex:name . }`, format: 'shexc' },
      shapeMap: `{FOCUS a <${EX}Person>}@<${EX}S>`,
    },
  });
  expect(g.ok(), await g.text()).toBe(true);
  await page.goto(exploreUrl('overlay-shex', `${EX}p1`));
  await expect
    .poll(async () => Object.keys(await badgesOf(page)).length, { timeout: 20_000 })
    .toBe(3);
  // the lens menu's source picker names the guard's language
  await page.getByRole('button', { name: /^Lenses/ }).click();
  const menu = lensesMenu(page);
  await expect(menu.getByRole('combobox', { name: 'Validation source' })).toContainText('ShEx');
  await page.keyboard.press('Escape');
  await page.getByRole('button', { name: /p3, 1 violation/ }).click();
  const panel = validationResultsDialog(page);
  await expect(panel).toContainText('cardinality');
  await panel.getByRole('button', { name: 'Suggest fix' }).click();
  await expect(panel.getByRole('textbox', { name: 'Suggested update' })).toHaveValue(
    new RegExp(`<${EX}p3> <${EX}name> \\?value`),
  );
});

anonymous('A13: a caller limited to some graphs gets no overlay', async ({ browser, request }) => {
  const admin = { Authorization: `Bearer ${server.token}` };
  await dataset(request, 'overlay-limited', admin);
  const ctx = await browser.newContext({
    baseURL: server.url,
    extraHTTPHeaders: { Authorization: `Bearer ${server.limitedToken}` },
  });
  const page = await ctx.newPage();
  // the new request forms answer 403
  for (const [path, body] of [
    ['/overlay-limited/shacl?shapes=guard', `target=${encodeURIComponent(`<${EX}p1>`)}`],
    [
      '/api/v1/datasets/overlay-limited/validation/shex?schema=guard',
      `node=${encodeURIComponent(`<${EX}p1>`)}`,
    ],
  ]) {
    const r = await page.request.post(path, {
      headers: { 'Content-Type': 'application/x-www-form-urlencoded' },
      data: body,
    });
    expect(r.status(), path).toBe(403);
  }
  await page.goto(exploreUrl('overlay-limited', `${EX}p1`));
  await expect(page.locator('.wrap[data-graph]')).toBeVisible({ timeout: 20_000 });
  // the lens menu has no validation lens, and says why
  await expect(page.getByRole('region', { name: 'Validation overlay' })).toHaveCount(0);
  await page.getByRole('button', { name: /^Lenses/ }).click();
  const menu = lensesMenu(page);
  await expect(menu.getByTestId('lens-validation-note')).toHaveText(
    'Validation needs access to every graph.',
  );
  await expect(
    menu.getByRole('combobox', { name: 'Badges' }).locator('option[value="validation"]'),
  ).toHaveCount(0);
  expect(await badgesOf(page)).toEqual({});
  await ctx.close();
});

open('Apply refuses a replacement branch after the last list check', async ({ page, request }) => {
  const ds = 'overlay-recreate';
  await dataset(request, ds);
  const branches = `/api/v1/datasets/${ds}/branches`;
  const fork = async () => {
    const response = await request.post(branches, { data: { name: 'draft' } });
    expect(response.ok(), await response.text()).toBe(true);
    return response.json();
  };
  const original = await fork();
  const guard = await request.put(`/api/v1/datasets/${ds}/settings/validation?branch=draft`, {
    data: { mode: 'warn', shapes: { inline: SHAPES } },
  });
  expect(guard.ok(), await guard.text()).toBe(true);
  const { datasetId } = await (await request.get(branches)).json();
  await page.goto(exploreUrl(ds, EX + 'p1', '&branch=draft'));
  await page.getByRole('button', { name: /p2, 1 violation/ }).press('Enter');
  const panel = validationResultsDialog(page);
  await panel.getByRole('button', { name: 'Suggest fix' }).click();
  const editor = panel.getByRole('textbox', { name: 'Suggested update' });
  const text = (await editor.inputValue()).replace('?value .', '"A&update=B" .');
  await editor.fill(text);
  const preview = page.waitForRequest(`**/${ds}@draft/update?changes=20`);
  await panel.getByRole('button', { name: 'Preview' }).click();
  const sent = await preview;
  expect(sent.method()).toBe('POST');
  expect(sent.headers()['content-type']).toBe('application/vnd.sparkles.update-preview+json');
  expect(sent.postData()).not.toContain('&');
  expect(sent.postDataJSON()).toEqual({
    previewUpdate: text,
    graph: 'default',
    focus: [`<${EX}p2>`],
  });
  const url = `**/${ds}@draft/update?receipt=true`;
  const writes: string[] = [];
  await page.route(url, async (route) => {
    const req = route.request();
    writes.push(req.url());
    expect(req.method()).toBe('POST');
    expect(req.headers()['content-type']).toBe('application/vnd.sparkles.update-apply+json');
    expect(req.headers()['if-match']).toBe(`W/"${original.id}:${original.head}:ttl"`);
    expect(req.postData()).not.toContain('&');
    expect(req.postDataJSON()).toEqual({ applyUpdate: text, datasetId, graph: 'default' });
    expect((await request.delete(branches + '/draft?force=true')).ok()).toBe(true);
    const replacement = await fork();
    expect(replacement.id).not.toBe(original.id);
    expect(replacement.head).toBe(original.head);
    await route.continue();
  });
  const response = page.waitForResponse(url);
  const apply = panel.getByRole('button', { name: /Apply to/ });
  await apply.click();
  const refusal = await response;
  expect(refusal.status()).toBe(412);
  expect(await refusal.json()).toMatchObject({ code: 'precondition-failed' });
  await expect(panel.getByRole('alert')).toContainText('Refresh');
  await expect(apply).toBeDisabled();
  expect(writes).toHaveLength(1);
  for (const branch of ['draft', 'main']) {
    expect((await (await request.get(`${branches}/${branch}`)).json()).head).toBe(original.head);
    const ask = await request.get(`/${ds}${branch === 'main' ? '' : '@draft'}/sparql`, {
      params: { query: `ASK { <${EX}p2> <${EX}name> ?v }` },
      headers: { Accept: 'application/sparql-results+json' },
    });
    expect((await ask.json()).boolean).toBe(false);
  }
});
