// The GraphQL page (docs/specs/C03-graphql/SPEC.md, section 14.2) against the mock's `world`
// dataset, whose mapping schema covers its people, cities and companies (mock/graphql.mjs):
// queries with variables and their errors, a mutation previewed and committed over the
// reviewed head, the schema browser, and drafting, installing and reopening a configuration.
import { expect, test, type Page } from '@playwright/test';
import { expectNoSidewaysScroll } from '../phone';

test.describe.configure({ timeout: 60_000 });

const doc = (page: Page) => page.getByRole('textbox', { name: 'GraphQL document' });
const variables = (page: Page) => page.getByRole('textbox', { name: 'Variables as JSON' });
const result = (page: Page) => page.getByRole('region', { name: 'Result' });
const json = (page: Page) => page.getByRole('region', { name: 'Response as JSON' });

async function type(box: ReturnType<typeof doc>, text: string) {
  await box.click();
  await box.press('Control+a');
  // one paste, so the editor neither indents nor closes brackets in it
  await box.evaluate((el, t) => {
    const data = new DataTransfer();
    data.setData('text/plain', t);
    el.dispatchEvent(new ClipboardEvent('paste', { clipboardData: data, bubbles: true }));
  }, text);
}

async function open(page: Page, query = 'ds=world') {
  await page.goto(`/ui/graphql?${query}`);
  await expect(page.getByRole('heading', { name: 'GraphQL', exact: true })).toBeVisible({
    timeout: 20_000,
  });
}

test('a query runs with variables, as JSON, a table and SPARQL', async ({ page }) => {
  await open(page);
  // the page starts with a document of the installed schema
  await expect(doc(page)).toContainText('allPerson(first: 10)');
  await type(
    doc(page),
    'query People($n: Int!) {\n  allPerson(first: $n) { totalCount nodes { id label livesIn { label } } }\n}',
  );
  await type(variables(page), '{"n": 3');
  await expect(page.getByText(/Variables are not valid JSON/)).toBeVisible();
  await expect(page.getByRole('button', { name: 'Run', exact: true })).toBeDisabled();
  await type(variables(page), '{"n": 3}');
  await page.getByLabel('Show SPARQL').check();
  const sent = page.waitForRequest(
    (r) => new URL(r.url()).pathname === '/api/v1/datasets/world/graphql',
  );
  await doc(page).press('Control+Enter');
  const req = await sent;
  expect(req.postDataJSON()).toMatchObject({ operationName: 'People', variables: { n: 3 } });
  expect(new URL(req.url()).searchParams.get('reasoning')).toBeNull();
  await expect(result(page)).toContainText('OK');
  await expect(json(page)).toContainText('"totalCount": 41');
  await page.getByRole('radio', { name: 'Table' }).click();
  await expect(
    result(page).getByRole('table', { name: 'allPerson' }).locator('tbody tr'),
  ).toHaveCount(3);
  await page.getByRole('radio', { name: 'SPARQL' }).click();
  await expect(result(page)).toContainText('SELECT ?node');
});

test('an error leads to its line, and the document survives a reload', async ({ page }) => {
  await open(page);
  await expect(doc(page)).toContainText('allPerson');
  await type(doc(page), '{\n  allPerson {\n    nodes { nickname }\n  }\n}');
  await page.getByRole('button', { name: 'Run', exact: true }).click();
  const errors = page.getByRole('alert', { name: 'Errors' });
  await expect(errors).toContainText('Cannot query field "nickname" on type "Person"');
  await expect(errors).toContainText('GRAPHQL_VALIDATION_FAILED');
  await expect(errors.getByRole('button', { name: 'Line 3, column 13' })).toBeVisible();
  await expect(page.locator('.cm-error-line')).toContainText('nickname');
  await page.reload();
  await expect(doc(page)).toContainText('nickname');
});

test('completion offers the fields of the schema', async ({ page }) => {
  await open(page);
  await expect(doc(page)).toContainText('allPerson');
  await type(doc(page), '{ allPerson { nodes { } } }');
  for (let i = 0; i < 5; i++) await doc(page).press('ArrowLeft');
  await page.keyboard.type('la');
  await page.locator('.cm-tooltip-autocomplete li').filter({ hasText: 'label' }).click();
  await expect(doc(page)).toContainText('nodes { label');
});

test('a mutation is previewed and committed over the reviewed head', async ({ page }) => {
  await open(page);
  await expect(doc(page)).toContainText('allPerson');
  await type(
    doc(page),
    'mutation Add($input: PersonCreateInput!) {\n  createPerson(input: $input) { id label }\n}',
  );
  await type(
    variables(page),
    '{"input": {"id": "http://example.org/world/dee", "label": "Dee", "age": 31}}',
  );
  const preview = page.waitForRequest((r) => r.url().includes('dryRun=true'));
  await page.getByRole('button', { name: 'Preview changes' }).click();
  const tag = (await preview).headers()['if-match'];
  expect(tag).toMatch(/^W\/"[0-9a-f-]{36}:\d+:ttl"$/);
  const commit = page.getByRole('button', { name: 'Commit mutation' });
  await expect(commit).toBeEnabled();
  await expect(page.getByText('"Dee"').first()).toBeVisible();
  const write = page.waitForRequest(
    (r) =>
      new URL(r.url()).pathname === '/api/v1/datasets/world/graphql' && !r.url().includes('dryRun'),
  );
  await commit.click();
  expect((await write).headers()['if-match']).toBe(tag);
  await expect(result(page)).toContainText(/Commit \d+ on main: 3 added, 0 removed/);
  // running it again finds the node, commits nothing and says so
  await page.getByRole('button', { name: 'Run mutation' }).click();
  await expect(page.getByRole('alert', { name: 'Errors' })).toContainText('ALREADY_EXISTS');
  await expect(result(page)).toContainText('Nothing was committed.');
});

test('a reader queries but neither mutates nor edits the configuration', async ({
  page,
  context,
  baseURL,
}) => {
  await context.addCookies([
    { name: 'mock-principal', value: 'reader', url: baseURL ?? 'http://localhost' },
  ]);
  await open(page);
  await expect(page.getByRole('button', { name: 'Run', exact: true })).toBeEnabled();
  await type(doc(page), 'mutation { deletePerson(id: "http://example.org/world/omar") }');
  await expect(page.getByRole('button', { name: 'Run mutation' })).toBeDisabled();
  await expect(page.getByText('Mutations need write access to /world.')).toBeVisible();
  await page.getByRole('tab', { name: 'Configuration' }).click();
  await expect(page.getByText(/needs admin access/)).toBeVisible();
  await expect(page.getByRole('textbox', { name: 'Mapping schema' })).toContainText('type Person');
  await expect(page.getByRole('button', { name: 'Save new version' })).toHaveCount(0);
});

test('another account in the same browser sees no draft of the first', async ({
  page,
  context,
  baseURL,
}) => {
  const as = (value: string) =>
    context.addCookies([{ name: 'mock-principal', value, url: baseURL ?? 'http://localhost' }]);
  await as('admin');
  await open(page);
  await expect(doc(page)).toContainText('allPerson');
  await type(doc(page), '{ allPerson(first: 7) { nodes { id } } }');
  await type(variables(page), '{"secret": 1}');
  await page.getByRole('tab', { name: 'Configuration' }).click();
  const sdl = page.getByRole('textbox', { name: 'Mapping schema' });
  await expect(sdl).toContainText('type Person');
  await type(sdl, 'type Secret { a: String }');
  await expect(page.getByText('unsaved')).toBeVisible();
  await page.getByRole('tab', { name: 'Playground' }).click();
  await expect(doc(page)).toContainText('first: 7');
  // the session ends, and the next request finds someone else signed in
  await as('reader');
  await page.route(
    '**/api/v1/datasets/world/graphql',
    (r) => r.fulfill({ status: 401, json: { error: 'no' } }),
    {
      times: 1,
    },
  );
  const who = page.waitForResponse((r) => new URL(r.url()).pathname === '/api/v1/auth/me');
  await page.getByRole('button', { name: 'Run', exact: true }).click();
  expect((await (await who).json()).principal.name).toBe('reader');
  await expect(doc(page)).toContainText('allPerson(first: 10)');
  await expect(variables(page)).not.toContainText('secret');
  await page.getByRole('tab', { name: 'Configuration' }).click();
  await expect(sdl).toContainText('type Person');
  await expect(sdl).not.toContainText('Secret');
  await page.reload();
  await page.getByRole('tab', { name: 'Playground' }).click();
  await expect(doc(page)).toContainText('allPerson(first: 10)');
  // the first account finds its document again
  await as('admin');
  await page.reload();
  await expect(doc(page)).toContainText('first: 7');
  await expect(variables(page)).toContainText('secret');
});

test('a question to remove the configuration ends with its caller and its target', async ({
  page,
  context,
  baseURL,
}) => {
  const as = (value: string) =>
    context.addCookies([{ name: 'mock-principal', value, url: baseURL ?? 'http://localhost' }]);
  const deletes: string[] = [];
  page.on('request', (r) => {
    if (r.method() === 'DELETE') deletes.push(r.url());
  });
  const ask = page.getByRole('button', { name: 'Remove', exact: true });
  const confirm = page.getByRole('button', { name: 'Remove configuration' });
  await as('admin');
  await open(page, 'ds=world');
  await page.getByRole('tab', { name: 'Configuration' }).click();
  await expect(page).toHaveURL(/tab=config/);
  // a dataset without a configuration takes the question away, and coming back does not
  // bring it back. The link stands in for a navigation from outside the dialog.
  await expect(ask).toBeEnabled();
  await page.evaluate(() => {
    const a = document.createElement('a');
    a.href = '/ui/graphql?ds=foaf&tab=config';
    a.id = 'elsewhere';
    document.body.append(a);
  });
  await ask.click();
  await expect(confirm).toBeVisible();
  await page.evaluate(() => document.getElementById('elsewhere')!.click());
  await expect(page).toHaveURL(/ds=foaf/);
  await expect(confirm).toHaveCount(0);
  await page.goBack();
  await expect(ask).toBeEnabled();
  await expect(confirm).toHaveCount(0);
  // the session ends while the question is open, and another administrator is signed in
  await ask.click();
  await as('second-admin');
  await page.route('**/api/v1/datasets/world/graphql/config*', (r) =>
    r.request().method() === 'DELETE'
      ? r.fulfill({ status: 401, json: { error: 'no' } })
      : r.fallback(),
  );
  const who = page.waitForResponse((r) => new URL(r.url()).pathname === '/api/v1/auth/me');
  await confirm.click();
  expect((await (await who).json()).principal.name).toBe('second-admin');
  await expect(confirm).toHaveCount(0);
  await expect(ask).toBeEnabled();
  await expect(confirm).toHaveCount(0);
  expect(deletes).toHaveLength(1);
});

test('a preview reads with the reasoning chosen for the commit', async ({ page }) => {
  await open(page);
  await expect(doc(page)).toContainText('allPerson');
  await type(doc(page), 'mutation { deletePerson(id: "http://example.org/world/omar") }');
  await page.getByRole('combobox', { name: 'Reasoning', exact: true }).selectOption('materialized');
  const preview = page.waitForRequest((r) => r.url().includes('dryRun=true'));
  await page.getByRole('button', { name: 'Preview changes' }).click();
  expect(new URL((await preview).url()).searchParams.get('reasoning')).toBe('true');
});

test('a question asked beside the page reads its branch', async ({ page }) => {
  await open(page, 'ds=org');
  const branch = page.getByRole('combobox', { name: 'Branch' });
  const ask = async (question: string) => {
    const sent = page.waitForRequest(
      (r) => new URL(r.url()).pathname === '/api/v1/datasets/org/ai/asks' && r.method() === 'POST',
    );
    await page.locator('#ask-thread-input').fill(question);
    await page.locator('#ask-thread-input').press('Enter');
    return (await sent).postDataJSON().branch;
  };
  await branch.selectOption('scratch-s2');
  await expect(page).toHaveURL(/branch=scratch-s2/);
  await page.keyboard.press('Shift+A');
  expect(await ask('Who is in the payments team?')).toBe('scratch-s2');
  await expect(page.getByRole('button', { name: 'Stop', exact: true })).toHaveCount(0, {
    timeout: 15_000,
  });
  await branch.selectOption('main');
  await expect(page).not.toHaveURL(/branch=/);
  expect(await ask('How many people are there?')).toBeUndefined();
});

test('a question on the Query page reads its branch', async ({ page }) => {
  await page.goto('/ui/query?ds=org&branch=scratch-s2');
  await expect(page.locator('.cm-content')).toBeVisible({ timeout: 20_000 });
  await page.getByRole('button', { name: 'Ask', exact: true }).click();
  const sent = page.waitForRequest(
    (r) => new URL(r.url()).pathname === '/api/v1/datasets/org/ai/asks' && r.method() === 'POST',
  );
  await page.locator('#ask-thread-input').fill('Who is in the payments team?');
  await page.locator('#ask-thread-input').press('Enter');
  expect((await sent).postDataJSON().branch).toBe('scratch-s2');
});

test('the schema browser follows types and starts a document', async ({ page }) => {
  await open(page, 'ds=world&tab=schema');
  const types = page.getByRole('navigation', { name: 'Schema types' });
  await types.getByRole('button', { name: 'Person', exact: true }).click();
  const person = page.getByRole('article', { name: 'Person' });
  await expect(person).toContainText('Someone who works for a company');
  await expect(person).toContainText('The name to show');
  await person.getByRole('button', { name: 'City' }).first().click();
  await expect(page.getByRole('article', { name: 'City' })).toBeVisible();
  await page.getByRole('radio', { name: 'SDL' }).click();
  await expect(page.getByRole('textbox', { name: 'API schema as SDL' })).toContainText('interface');
  await page.getByRole('radio', { name: 'Types' }).click();
  await types.getByRole('button', { name: 'Mutation', exact: true }).click();
  await page.getByRole('button', { name: 'Try createPerson in the playground' }).click();
  await expect(page).toHaveURL(/\/ui\/graphql\?ds=world$/);
  await expect(doc(page)).toContainText('mutation CreatePerson($input: PersonCreateInput!)');
  await expect(variables(page)).toContainText('"input"');
});

test('a schema is drafted, corrected, installed and opened again', async ({ page }) => {
  await open(page, 'ds=foaf');
  await expect(page.getByText('No GraphQL schema is installed on foaf')).toBeVisible();
  await page.getByRole('button', { name: 'Set up a schema' }).click();
  await expect(page).toHaveURL(/tab=config/);
  await page.locator('summary', { hasText: 'Draft options' }).click();
  await page.getByLabel('Classes, one IRI per line').fill('http://xmlns.com/foaf/0.1/Person');
  await page.getByLabel('Fewest instances').fill('2');
  const draft = page.waitForRequest((r) => r.url().includes('/draft?'));
  await page.getByRole('button', { name: 'Draft from data' }).click();
  const asked = new URL((await draft).url()).searchParams;
  expect(asked.get('class')).toBe('http://xmlns.com/foaf/0.1/Person');
  expect(asked.get('minInstances')).toBe('2');
  await expect(page.getByText(/Drafted from the data/)).toBeVisible();
  const sdl = page.getByRole('textbox', { name: 'Mapping schema' });
  await expect(sdl).toContainText('type ');
  const save = page.getByRole('button', { name: 'Install', exact: true });
  await type(sdl, 'type Person @rdf(iri: "http://xmlns.com/foaf/0.1/Person") {\n  name: Strin\n}');
  await save.click();
  await expect(page.getByRole('alert')).toContainText(
    'The type Strin of Person.name is not defined',
  );
  await expect(page.locator('.cm-error-line')).toContainText('name: Strin');
  await type(
    sdl,
    'type Person @rdf(iri: "http://xmlns.com/foaf/0.1/Person") {\n  name: String @rdf(iri: "http://xmlns.com/foaf/0.1/name")\n}',
  );
  await page.getByLabel('Message').fill('First schema');
  const put = page.waitForRequest((r) => r.method() === 'PUT');
  await save.click();
  expect((await put).headers()['if-none-match']).toBe('*');
  await expect(page.getByText('Version 1 is installed.')).toBeVisible();
  await expect(page.getByText(/the schema is read-only/)).toBeVisible();
  // the second version generates mutations, and the first one can be read again
  await page.getByLabel('Generate mutations').check();
  const again = page.waitForRequest((r) => r.method() === 'PUT');
  await page.getByRole('button', { name: 'Save new version' }).click();
  expect((await again).headers()['if-match']).toBe('"v1"');
  await expect(page.getByText('Version 2 is installed.')).toBeVisible();
  await page.getByRole('button', { name: 'Open version 1' }).click();
  await expect(page.getByLabel('Generate mutations')).not.toBeChecked();
  await expect(page.getByText('unsaved')).toBeVisible();
  // unsaved edits wait while another tab is open
  await page.getByRole('tab', { name: 'Playground' }).click();
  await expect(doc(page)).toContainText('allPerson');
  await page.getByRole('tab', { name: 'Configuration' }).click();
  await expect(page.getByText('unsaved')).toBeVisible();
  await page.getByRole('button', { name: 'Remove', exact: true }).click();
  await page.getByRole('button', { name: 'Remove configuration' }).click();
  await expect(page.getByText('not installed')).toBeVisible();
});

test('the branch is part of the address, and starts without a schema', async ({ page }) => {
  await open(page, 'ds=org');
  await page.getByRole('combobox', { name: 'Branch' }).selectOption('scratch-s2');
  await expect(page).toHaveURL(/ds=org&branch=scratch-s2/);
  await expect(page.getByText('No GraphQL schema is installed on org@scratch-s2')).toBeVisible();
});

test('the page fits a phone in both themes', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  for (const colorScheme of ['light', 'dark'] as const) {
    await page.emulateMedia({ colorScheme });
    for (const tab of ['playground', 'schema', 'config']) {
      await open(page, `ds=world&tab=${tab}`);
      await expect(page.locator('main .spinner')).toHaveCount(0);
      await expectNoSidewaysScroll(page, `${tab} in ${colorScheme}`);
    }
  }
});
