// The Preview of the query editor's updates and of the upload panel, with the Commit that
// makes the previewed write only on the head it was previewed on.
import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import { editor, seedQueryTab } from '../helpers/query';

test.describe.configure({ timeout: 60_000 });

const drawer = (page: Page) => page.getByRole('dialog', { name: 'Consequences' });
const preview = (page: Page) => page.getByRole('button', { name: 'Preview', exact: true });
const commit = (page: Page) => drawer(page).getByRole('button', { name: /^Commit/ });
const added = (page: Page) => drawer(page).getByRole('region', { name: 'Added facts' });
const upload = (page: Page) =>
  page.locator('section.panel', { has: page.getByRole('heading', { name: 'Upload data' }) });
const choose = (page: Page, name: string, contents: string) =>
  upload(page)
    .locator('input[type=file][multiple]')
    .setInputFiles({ name, mimeType: '', buffer: Buffer.from(contents) });

/** Edit beside the drawer, which covers the middle of the editor. */
async function retype(page: Page, text: string) {
  await editor(page).focus();
  await page.keyboard.press('ControlOrMeta+a');
  await page.keyboard.insertText(text);
}

async function dataset(request: APIRequestContext, name: string) {
  const r = await request.post('/api/v1/datasets', {
    data: { dbName: name, dbType: 'persistent' },
  });
  expect(r.ok()).toBe(true);
}
const write = async (request: APIRequestContext, target: string, data: string) =>
  expect(
    (
      await request.post(`/${target}/update`, {
        headers: { 'Content-Type': 'application/sparql-update' },
        data,
      })
    ).ok(),
  ).toBe(true);
const head = async (request: APIRequestContext, name: string) =>
  (await (await request.get(`/api/v1/datasets/$main/branches/main`)).json()).head as number;
async function holds(request: APIRequestContext, name: string, pattern: string) {
  const r = await request.get(`/${name}/sparql?query=${encodeURIComponent(`ASK { ${pattern} }`)}`, {
    headers: { Accept: 'application/sparql-results+json' },
  });
  return (await r.json()).boolean as boolean;
}

test('an update is previewed, cancelled, and then committed as it was previewed', async ({
  page,
  request,
}) => {
  await dataset(request, 'wp-update');
  await seedQueryTab(page, 'wp-update', 'INSERT DATA { <urn:a> <urn:p> "one" }');
  await page.goto('/ui/query');
  const before = await head(request, 'wp-update');
  await preview(page).click();
  await expect(added(page).getByRole('listitem')).toHaveText(/<urn:a> <urn:p> "one" \./);
  await expect(drawer(page)).toContainText('The write would commit.');
  await drawer(page).getByRole('button', { name: 'Cancel' }).click();
  await expect(drawer(page)).toHaveCount(0);
  await expect(preview(page)).toBeFocused();
  expect(await head(request, 'wp-update')).toBe(before);

  // text that was not previewed cannot be committed
  await preview(page).click();
  await expect(commit(page)).toBeEnabled();
  await retype(page, 'INSERT DATA { <urn:a> <urn:p> "two" }');
  await expect(commit(page)).toBeDisabled();
  await expect(drawer(page)).toContainText('The input changed after this preview.');
  await drawer(page).getByRole('button', { name: 'Refresh the preview' }).click();
  await expect(added(page).getByRole('listitem')).toHaveText(/"two"/);

  const sent = page.waitForRequest(
    (r) =>
      r.url().includes('/wp-update/update') &&
      r.headers()['content-type'] === 'application/vnd.sparkles.update-apply+json',
  );
  await commit(page).click();
  expect((await sent).headers()['if-match']).toMatch(new RegExp(`:${before}:ttl"$`));
  await expect(drawer(page)).toHaveCount(0);
  await expect(page.getByText('Update applied', { exact: true }).first()).toBeVisible();
  expect(await holds(request, 'wp-update', '<urn:a> <urn:p> "two"')).toBe(true);
  expect(await holds(request, 'wp-update', '<urn:a> <urn:p> "one"')).toBe(false);
});

test('an update previewed on an older head is refused', async ({ page, request }) => {
  await dataset(request, 'wp-moved');
  await seedQueryTab(page, 'wp-moved', 'INSERT DATA { <urn:a> <urn:p> "mine" }');
  await page.goto('/ui/query');
  await preview(page).click();
  await expect(commit(page)).toBeEnabled();
  await write(request, 'wp-moved', 'INSERT DATA { <urn:b> <urn:p> "theirs" }');
  // the drawer looks at the heads every ten seconds, and the server refuses before that
  await commit(page).click();
  await expect(page.getByText('The reviewed revision changed').first()).toBeVisible();
  expect(await holds(request, 'wp-moved', '<urn:a> ?p ?o')).toBe(false);
});

test('an update that cannot be previewed says why and offers no commit', async ({
  page,
  request,
}) => {
  await dataset(request, 'wp-bad');
  await seedQueryTab(page, 'wp-bad', 'INSERT DATA { <urn:a> <urn:p> }');
  await page.goto('/ui/query');
  await preview(page).click();
  await expect(drawer(page).getByRole('tabpanel').locator('[data-state]')).toHaveAttribute(
    'data-state',
    'unavailable',
  );
  await expect(commit(page)).toBeDisabled();

  await retype(page, 'DELETE DATA { <urn:none> <urn:p> 1 }');
  await drawer(page).getByRole('button', { name: 'Try again' }).click();
  await expect(drawer(page)).toContainText('The write would change nothing.');
  await expect(commit(page)).toBeDisabled();
});

test('files are previewed with their options and committed on that head', async ({
  page,
  request,
}) => {
  await dataset(request, 'wp-upload');
  await write(request, 'wp-upload', 'INSERT DATA { <urn:kept> <urn:p> 1 }');
  await page.goto('/ui/datasets/wp-upload');
  await choose(page, 'a.ttl', '<urn:kept> <urn:p> 1 . <urn:up> <urn:p> "x" .');
  const before = await head(request, 'wp-upload');
  await preview(page).click();
  // only the net change is listed
  await expect(added(page).getByRole('listitem')).toHaveText([/<urn:up> <urn:p> "x" \./]);
  expect(await head(request, 'wp-upload')).toBe(before);

  await upload(page)
    .getByLabel(/Target graph/)
    .fill('urn:g');
  await expect(commit(page)).toBeDisabled();
  await drawer(page).getByRole('button', { name: 'Refresh the preview' }).click();
  await expect(added(page).getByRole('listitem')).toHaveCount(2);
  await commit(page).click();
  await expect(upload(page)).toContainText('Uploaded 1 file');
  expect(await holds(request, 'wp-upload', 'GRAPH <urn:g> { <urn:up> <urn:p> "x" }')).toBe(true);
});

test('a preview of files can be made again after the branch moved', async ({ page, request }) => {
  await dataset(request, 'wp-again');
  await page.goto('/ui/datasets/wp-again');
  await choose(page, 'a.ttl', '<urn:up> <urn:p> "x" .');
  await write(request, 'wp-again', 'INSERT DATA { <urn:other> <urn:p> 1 }');
  await preview(page).click();
  await expect(drawer(page)).toContainText(`at commit ${await head(request, 'wp-again')}`);
  await commit(page).click();
  await expect(upload(page)).toContainText('Uploaded 1 file');
  expect(await holds(request, 'wp-again', '<urn:up> <urn:p> "x"')).toBe(true);
});

test('an RDF Patch is previewed and applied by itself', async ({ page, request }) => {
  await dataset(request, 'wp-patch');
  await write(request, 'wp-patch', 'INSERT DATA { <urn:old> <urn:p> 1 }');
  await page.goto('/ui/datasets/wp-patch');
  const one = '"1"^^<http://www.w3.org/2001/XMLSchema#integer>';
  await choose(
    page,
    'change.rdfp',
    `TX .\nD <urn:old> <urn:p> ${one} .\nA <urn:new> <urn:p> "n" .\nTC .\n`,
  );
  await choose(page, 'other.ttl', '<urn:o> <urn:p> 1 .');
  await expect(upload(page)).toContainText('An RDF Patch is applied in a commit of its own.');
  await expect(preview(page)).toBeDisabled();
  await upload(page).getByRole('button', { name: 'Remove other.ttl' }).click();

  await preview(page).click();
  await expect(added(page).getByRole('listitem')).toHaveText(/<urn:new>/);

  // neither another file nor a target graph can join the patch while the drawer is open
  const posts: string[] = [];
  page.on('request', (r) => {
    if (r.method() === 'POST' && /\/wp-patch\/(patch|upload)/.test(r.url())) posts.push(r.url());
  });
  const refresh = drawer(page).getByRole('button', { name: /^(Refresh the preview|Try again)$/ });
  await choose(page, 'other.ttl', '<urn:o> <urn:p> 1 .');
  await expect(commit(page)).toBeDisabled();
  await refresh.first().click();
  await expect(drawer(page).getByRole('tabpanel')).toContainText('in a commit of its own');
  await expect(commit(page)).toBeDisabled();
  await upload(page).getByRole('button', { name: 'Remove other.ttl' }).press('Enter');
  await upload(page)
    .getByLabel(/Target graph/)
    .fill('urn:g');
  await refresh.first().click();
  await expect(drawer(page).getByRole('tabpanel')).toContainText('names its own graphs');
  await expect(commit(page)).toBeDisabled();
  expect(posts).toEqual([]);
  await upload(page)
    .getByLabel(/Target graph/)
    .fill('');
  await refresh.first().click();
  await expect(added(page).getByRole('listitem')).toHaveText(/<urn:new>/);
  await expect(
    drawer(page).getByRole('region', { name: 'Removed facts' }).getByRole('listitem'),
  ).toHaveText(/<urn:old>/);
  const sent = page.waitForRequest('**/wp-patch/patch?receipt=true**');
  await commit(page).click();
  expect((await sent).headers()['content-type']).toBe('application/rdf-patch');
  await expect(upload(page)).toContainText('Uploaded 1 file');
  expect(await holds(request, 'wp-patch', '<urn:new> <urn:p> "n"')).toBe(true);
  expect(await holds(request, 'wp-patch', '<urn:old> ?p ?o')).toBe(false);

  await choose(page, 'abort.rdfp', 'TX .\nA <urn:x> <urn:p> "n" .\nTA .\n');
  await preview(page).click();
  await expect(drawer(page)).toContainText('would change nothing');
  await expect(commit(page)).toBeDisabled();
});
