// The consequence drawer over the merge page and the ontology editor's preview: its four
// tabs, the proofs behind the inferences, the keyboard, and the states in which a preview
// must not read as "no consequences".
import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import type { EntailmentDiff, Justification } from '../../src/lib/api';

test.describe.configure({ timeout: 90_000 });

const uri = (value: string) => ({ type: 'uri' as const, value });
const RDF_TYPE = 'http://www.w3.org/1999/02/22-rdf-syntax-ns#type';
const SUBCLASS = 'http://www.w3.org/2000/01/rdf-schema#subClassOf';

const DIFF: EntailmentDiff = {
  entailmentDiffFormat: 1,
  from: { selector: 'before', commit: 1 },
  to: { selector: 'after', commit: 2 },
  added: 1,
  removed: 1,
  sample: {
    added: [[uri('urn:rex'), uri(RDF_TYPE), uri('urn:Animal')]],
    removed: [[uri('urn:tom'), uri(RDF_TYPE), uri('urn:Pet')]],
  },
  byPredicate: { [RDF_TYPE]: { added: 1, removed: 1 } },
  byClass: {},
  newFindings: [
    {
      check: 'disjoint-classes',
      rule: 'cax-dw',
      severity: 'inconsistency',
      focus: uri('urn:rex'),
      evidence: { classes: [uri('urn:Dog'), uri('urn:Robot')] },
      basis: 'asserted',
      message: 'The individual belongs to two disjoint classes.',
    },
  ],
  sampleTruncated: false,
  findingsComplete: true,
  warnings: [],
};
const SUPPORT: Justification = {
  facts: [
    {
      triple: [uri('urn:rex'), uri(RDF_TYPE), uri('urn:Dog')],
      graph: 'default',
      role: 'assertion',
    },
  ],
};
const SHAPES = `@prefix sh: <http://www.w3.org/ns/shacl#> .
<urn:DogShape> a sh:NodeShape ; sh:targetClass <urn:Dog> ;
  sh:property [ sh:path <urn:name> ; sh:minCount 1 ] .`;

const update = (request: APIRequestContext, target: string, sparql: string) =>
  request
    .post(`/${target}/update`, {
      headers: { 'Content-Type': 'application/sparql-update' },
      data: sparql,
    })
    .then((r) => expect(r.ok(), `update on ${target}`).toBe(true));

/** `dev` types rex as a dog under Animal, and drops that tom is a cat. */
async function kennel(request: APIRequestContext, name: string) {
  const r = await request.post('/api/v1/datasets', {
    data: { dbName: name, dbType: 'persistent' },
  });
  expect(r.ok()).toBe(true);
  await update(
    request,
    name,
    `INSERT DATA { <urn:rex> a <urn:Dog> . <urn:tom> a <urn:Cat> . <urn:Cat> <${SUBCLASS}> <urn:Pet> }`,
  );
  expect(
    (await request.post(`/api/v1/datasets/${name}/branches`, { data: { name: 'dev' } })).status(),
  ).toBe(201);
  await update(
    request,
    `${name}@dev`,
    `INSERT DATA { <urn:Dog> <${SUBCLASS}> <urn:Animal> . <urn:rex> <urn:note> "a \\"good\\" dog"@en } ;
     DELETE DATA { <urn:tom> a <urn:Cat> }`,
  );
}

const merge = (name: string) => `/ui/datasets/${name}/merge?source=dev&target=main`;
const drawer = (page: Page) => page.getByRole('dialog', { name: 'Consequences' });
const opener = (page: Page) => page.getByRole('button', { name: 'Consequences', exact: true });
const tab = (page: Page, name: string) =>
  drawer(page).getByRole('tab', { name: new RegExp(`^${name}`) });
const state = (page: Page) => drawer(page).getByRole('tabpanel').locator('[data-state]');

async function openMerge(page: Page, name: string) {
  await page.goto(merge(name));
  await expect(page.getByRole('list', { name: 'Changes of the merge' })).toBeVisible({
    timeout: 30_000,
  });
  await opener(page).focus();
  await page.keyboard.press('Enter');
  await expect(drawer(page).getByRole('heading', { name: 'Consequences' })).toBeFocused();
}

/** Answer entailment requests of the merge routes with `diff`. */
const entail = (page: Page, name: string, diff: EntailmentDiff | null, reason?: string) =>
  page.route(`**/api/v1/datasets/${name}**/merge`, async (route) => {
    const response = await route.fetch();
    const value = await response.json();
    const post = route.request().method() === 'POST' ? route.request().postDataJSON() : null;
    if (new URL(route.request().url()).searchParams.has('entailments') || post?.entailments) {
      value.entailments = diff;
      if (reason) value.entailmentsUnavailable = reason;
    }
    await route.fulfill({ response, json: value });
  });

/** The recorded program and the query-time setting, which choose what explanations read. */
async function program(page: Page, name: string, setting: object = {}) {
  await page.route(new RegExp(`/\\$/reason/${name}$`), (route) =>
    route.fulfill({
      json: { profile: 'rdfs', inferred: 0, commit: 0, head: 0, stale: false, warnings: [] },
    }),
  );
  await page.route(new RegExp(`/\\$/reason/${name}/query$`), (route) =>
    route.fulfill({ json: setting }),
  );
}

test('the facts are exact and copied exactly, and the keyboard drives the drawer', async ({
  page,
  context,
  request,
}) => {
  await context.grantPermissions(['clipboard-read', 'clipboard-write']);
  await kennel(request, 'cq-facts');
  await openMerge(page, 'cq-facts');
  const added = drawer(page).getByRole('region', { name: 'Added facts' });
  const removed = drawer(page).getByRole('region', { name: 'Removed facts' });
  await expect(added.getByRole('listitem')).toHaveCount(2);
  await expect(removed.getByRole('listitem')).toHaveText(
    new RegExp(`<urn:tom> <${RDF_TYPE}> <urn:Cat> \\.`),
  );
  const literal = '<urn:rex> <urn:note> "a \\"good\\" dog"@en .';
  await added.getByRole('button', { name: `Copy ${literal}` }).click();
  await expect(drawer(page).getByText('Copied the fact.')).toBeVisible();
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(literal);
  await added.getByRole('button', { name: 'Copy N-Quads' }).click();
  await expect(drawer(page).getByText(/Copied the listed added facts/)).toBeVisible();
  const copied = await page.evaluate(() => navigator.clipboard.readText());
  expect(copied.endsWith('\n')).toBe(true);
  expect(copied.trimEnd().split('\n').sort()).toEqual([
    `<urn:Dog> <${SUBCLASS}> <urn:Animal> .`,
    literal,
  ]);

  // one tab stop, and the arrows move between the tabs
  await tab(page, 'Facts').focus();
  await page.keyboard.press('ArrowRight');
  await expect(tab(page, 'Inferences')).toBeFocused();
  await expect(tab(page, 'Inferences')).toHaveAttribute('aria-selected', 'true');
  await page.keyboard.press('End');
  await expect(tab(page, 'Answers')).toBeFocused();
  await page.keyboard.press('Home');
  await expect(tab(page, 'Facts')).toBeFocused();

  // the page behind stays usable, and a person who works there keeps their place
  const message = page.getByPlaceholder(/^merge dev/);
  await message.fill('looks right');
  await page.keyboard.press('Escape');
  await expect(drawer(page)).toBeVisible();
  await drawer(page).getByRole('button', { name: 'Close consequences' }).focus();
  await page.keyboard.press('Escape');
  await expect(drawer(page)).toHaveCount(0);
  await expect(opener(page)).toBeFocused();
  await expect(message).toHaveValue('looks right');
});

test('each inference opens its proof, and Escape leaves one layer at a time', async ({
  page,
  request,
}) => {
  await kennel(request, 'cq-proof');
  await entail(page, 'cq-proof', DIFF);
  await program(page, 'cq-proof');
  const explained: Record<string, unknown>[] = [];
  const head = (await (await request.get('/api/v1/datasets/cq-proof/branches/main')).json()).head;
  await page.route('**/api/v1/datasets/cq-proof/reasoning/explain', async (route) => {
    const body = route.request().postDataJSON();
    explained.push(body);
    // the mock proves the gained row as a why-not of its store
    if (body.mode === 'whyNot') return route.fallback();
    const node = (id: number, s: string, p: string, o: string) => ({
      id,
      triple: { s: uri(s), p: uri(p), o: uri(o) },
      kind: 'asserted',
      depth: 0,
      graph: 'default',
    });
    await route.fulfill({
      json: {
        mode: 'why',
        entailed: true,
        commit: head,
        source: 'demand',
        more: false,
        trees: [
          {
            ...node(1, 'urn:tom', RDF_TYPE, 'urn:Pet'),
            kind: 'derived',
            depth: 1,
            rule: { name: 'rdfs9', profile: 'rdfs' },
            premises: [
              node(2, 'urn:tom', RDF_TYPE, 'urn:Cat'),
              node(3, 'urn:Cat', SUBCLASS, 'urn:Pet'),
            ],
          },
        ],
      },
    });
  });
  let justified: { url: string; body: { at?: string; profile?: string } } | null = null;
  await page.route(
    /\/api\/v1\/datasets\/cq-proof\/reasoning\/justify\?branch=dev$/,
    async (route) => {
      justified = { url: route.request().url(), body: route.request().postDataJSON() };
      await route.fulfill({
        json: {
          justificationFormat: 1,
          commit: Number(justified.body.at),
          checks: 2,
          complete: true,
          results: [
            {
              class: null,
              finding: DIFF.newFindings[0],
              holds: true,
              complete: true,
              justifications: [SUPPORT],
            },
          ],
        },
      });
    },
  );
  await openMerge(page, 'cq-proof');
  await tab(page, 'Inferences').click();
  // not computed is not none
  await expect(state(page)).toHaveAttribute('data-state', 'unavailable');
  await expect(state(page)).toContainText('have not been computed');
  await drawer(page).getByRole('button', { name: 'Compute inference changes' }).click();

  const gained = drawer(page)
    .getByRole('region', { name: 'Added entailments' })
    .getByRole('button', { name: /Animal/ });
  await gained.click();
  const proof = page.getByTestId('why-drawer');
  await expect(proof).toContainText('Why would this be inferred?');
  await expect(proof).toContainText('these facts that the write adds');
  await expect(proof).toContainText(`+ <urn:Dog> <${SUBCLASS}> <urn:Animal> .`);
  await expect(proof.getByRole('list', { name: 'Derivation' })).toContainText(
    'added by this write',
  );
  await page.keyboard.press('Escape');
  await expect(proof).toHaveCount(0);
  await expect(gained).toBeFocused();
  await expect(drawer(page)).toBeVisible();

  const lost = drawer(page)
    .getByRole('region', { name: 'Removed entailments' })
    .getByRole('button', { name: /Pet/ });
  await lost.focus();
  await page.keyboard.press('Enter');
  await expect(proof).toContainText('Lost inference');
  await expect(proof).toContainText('derived by rdfs9');
  await page.keyboard.press('Escape');
  await expect(lost).toBeFocused();
  expect(explained).toMatchObject([
    { mode: 'whyNot', source: 'demand', profile: 'rdfs' },
    { mode: 'why', source: 'demand', profile: 'rdfs' },
  ]);

  // dev and main can record different programs, so the recorded one proves nothing on dev
  const justify = drawer(page).getByRole('button', { name: 'Why?', exact: true });
  await expect(drawer(page)).toContainText('each branch records its own rule program');
  await expect(justify).toHaveCount(0);
  await drawer(page).getByRole('button', { name: 'Inspect on the source' }).click();
  await expect(proof).toContainText('Source branch inspection');
  await expect(proof).toContainText('It is not a proof of the merged state');
  await expect(proof).not.toContainText('the merged state is dev');
  expect(justified!.body.profile).toBeUndefined();
  await page.keyboard.press('Escape');

  // a named program is the same on both branches
  await drawer(page).getByRole('combobox', { name: 'Program' }).selectOption('rdfs');
  await justify.click();
  await expect(proof).toContainText('Minimal asserted supports');
  await expect(proof).toContainText('Data assertions');
  await expect(proof).toContainText('the merged state is dev at commit');
  expect(justified!.body.profile).toBe('rdfs');
  expect(justified!.body.at).toBe(
    String((await (await request.get('/api/v1/datasets/cq-proof/branches/dev')).json()).head),
  );
  await page.keyboard.press('Escape');
  await expect(drawer(page)).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(drawer(page)).toHaveCount(0);
  await expect(opener(page)).toBeFocused();
});

test('a proof under other input graphs or from a cut tree is not claimed', async ({
  page,
  request,
}) => {
  await kennel(request, 'cq-scope');
  await entail(page, 'cq-scope', DIFF);
  const inputs = { dataGraphs: ['default', 'urn:other'] };
  await program(page, 'cq-scope', { inputs });
  await openMerge(page, 'cq-scope');
  await tab(page, 'Inferences').click();
  await drawer(page).getByRole('button', { name: 'Compute inference changes' }).click();
  const proof = page.getByTestId('why-drawer');
  for (const row of [/Animal/, /Pet/]) {
    await drawer(page).getByRole('button', { name: row }).click();
    await expect(proof).toContainText('The proof cannot be verified');
    await expect(proof).toContainText('other input graphs than the preview');
    await page.keyboard.press('Escape');
  }

  await program(page, 'cq-scope');
  await page.route('**/api/v1/datasets/cq-scope/reasoning/explain', async (route) => {
    const response = await route.fetch();
    const value = await response.json();
    for (const h of value.hypotheses)
      h.tree.premises = h.tree.premises.map((p: { missing?: boolean }) =>
        p.missing ? p : { ...p, kind: 'ref' },
      );
    await route.fulfill({ response, json: value });
  });
  await drawer(page)
    .getByRole('button', { name: /Animal/ })
    .click();
  await expect(proof).toContainText('The proof cannot be verified');
  await expect(proof.getByRole('list', { name: 'Derivation' })).toHaveCount(0);
});

test('the supports of a real merge are an inspection of the source alone', async ({
  page,
  request,
}) => {
  await kennel(request, 'cq-inspect');
  await update(request, 'cq-inspect', 'INSERT DATA { <urn:only> <urn:on> <urn:main> }');
  await entail(page, 'cq-inspect', DIFF);
  await page.route('**/api/v1/datasets/cq-inspect/reasoning/justify?branch=dev', (route) =>
    route.fulfill({
      json: {
        justificationFormat: 1,
        commit: Number(route.request().postDataJSON().at),
        checks: 1,
        complete: true,
        results: [{ class: null, holds: false, complete: true, justifications: [] }],
      },
    }),
  );
  await openMerge(page, 'cq-inspect');
  await tab(page, 'Inferences').click();
  await drawer(page).getByRole('button', { name: 'Compute inference changes' }).click();
  await expect(drawer(page)).toContainText('a justification of a new finding in it is unavailable');
  await drawer(page).getByRole('button', { name: 'Inspect on the source' }).click();
  const proof = page.getByTestId('why-drawer');
  await expect(proof).toContainText('Source branch inspection');
  await expect(proof).toContainText('It is not a proof of the merged state');
  await expect(proof).toContainText('also needs facts of main has no support here');
});

test('a proof of a later commit is refused', async ({ page, request }) => {
  await kennel(request, 'cq-late');
  await entail(page, 'cq-late', DIFF);
  await program(page, 'cq-late');
  await page.route('**/api/v1/datasets/cq-late/reasoning/explain', (route) =>
    route.fulfill({
      json: { mode: 'why', entailed: true, commit: 999, source: 'demand', more: false, trees: [] },
    }),
  );
  await openMerge(page, 'cq-late');
  await tab(page, 'Inferences').click();
  await drawer(page).getByRole('button', { name: 'Compute inference changes' }).click();
  await drawer(page).getByRole('button', { name: /Pet/ }).click();
  await expect(page.getByTestId('why-drawer')).toContainText('The branch changed after commit');
});

test('a target that moves makes the open drawer stale until it is refreshed', async ({
  page,
  request,
}) => {
  await kennel(request, 'cq-stale');
  await openMerge(page, 'cq-stale');
  await expect(state(page)).toHaveCount(0);
  await update(request, 'cq-stale', 'INSERT DATA { <urn:new> <urn:p> 1 }');
  await expect(state(page)).toHaveAttribute('data-state', 'stale', { timeout: 20_000 });
  await expect(state(page)).toContainText('This preview read commit');
  // what was read stays, under the warning
  await expect(drawer(page).getByRole('region', { name: 'Added facts' })).toContainText('urn:note');
  for (const name of ['Shapes', 'Answers']) {
    await tab(page, name).click();
    await expect(state(page)).toHaveAttribute('data-state', 'stale');
  }
  await drawer(page).getByRole('button', { name: 'Refresh the preview' }).click();
  await tab(page, 'Facts').click();
  await expect(drawer(page).getByRole('region', { name: 'Added facts' })).toBeVisible();
  await expect(state(page)).toHaveCount(0);
});

test('a branch that is replaced at the same commit makes the drawer stale', async ({
  page,
  request,
}) => {
  await kennel(request, 'cq-replaced');
  let replaced = false;
  await page.route('**/api/v1/datasets/cq-replaced/branches', async (route) => {
    const response = await route.fetch();
    const value = await response.json();
    if (replaced) for (const b of value.branches) if (b.name === 'dev') b.id = 'another-branch';
    await route.fulfill({ response, json: value });
  });
  const listed = page.waitForResponse('**/api/v1/datasets/cq-replaced/branches');
  await openMerge(page, 'cq-replaced');
  await listed;
  await expect(state(page)).toHaveCount(0);
  await page.waitForTimeout(500);
  replaced = true;
  await expect(state(page)).toHaveAttribute('data-state', 'stale', { timeout: 20_000 });
  await expect(state(page)).toContainText('The branch dev was replaced');

  // the refreshed preview read the new branch at the same commit
  const relisted = page.waitForResponse('**/api/v1/datasets/cq-replaced/branches');
  await drawer(page).getByRole('button', { name: 'Refresh the preview' }).click();
  await relisted;
  await expect(drawer(page).getByRole('region', { name: 'Added facts' })).toContainText('urn:note');
  await expect(state(page)).toHaveCount(0);
  // a later check still holds it to the new identity
  await page.waitForResponse('**/api/v1/datasets/cq-replaced/branches', { timeout: 20_000 });
  await page.waitForTimeout(500);
  await expect(state(page)).toHaveCount(0);
});

test('a branch replaced while the drawer is closed is stale when it opens again', async ({
  page,
  request,
}) => {
  await kennel(request, 'cq-reopen');
  let replaced = false;
  await page.route('**/api/v1/datasets/cq-reopen/branches', async (route) => {
    const response = await route.fetch();
    const value = await response.json();
    if (replaced) for (const b of value.branches) if (b.name === 'dev') b.id = 'another-branch';
    await route.fulfill({ response, json: value });
  });
  const listed = page.waitForResponse('**/api/v1/datasets/cq-reopen/branches');
  await openMerge(page, 'cq-reopen');
  await listed;
  await page.waitForTimeout(500);
  await expect(state(page)).toHaveCount(0);
  await page.keyboard.press('Escape');
  await expect(drawer(page)).toHaveCount(0);
  replaced = true;

  // the preview is still the one that read the first branch, however often it is opened
  for (let i = 0; i < 2; i++) {
    await opener(page).click();
    await expect(state(page)).toHaveAttribute('data-state', 'stale');
    await expect(state(page)).toContainText('The branch dev was replaced');
    if (i) break;
    await page.keyboard.press('Escape');
    await expect(drawer(page)).toHaveCount(0);
  }

  const relisted = page.waitForResponse('**/api/v1/datasets/cq-reopen/branches');
  await drawer(page).getByRole('button', { name: 'Refresh the preview' }).click();
  await relisted;
  await expect(drawer(page).getByRole('region', { name: 'Added facts' })).toContainText('urn:note');
  await expect(state(page)).toHaveCount(0);
  // the refreshed preview keeps the new identity when the drawer opens again
  await page.waitForTimeout(500);
  await page.keyboard.press('Escape');
  await expect(drawer(page)).toHaveCount(0);
  const reopened = page.waitForResponse('**/api/v1/datasets/cq-reopen/branches');
  await opener(page).click();
  await reopened;
  await page.waitForTimeout(500);
  await expect(state(page)).toHaveCount(0);
});

test('a late branch list cannot replace a newer one', async ({ page, request }) => {
  await kennel(request, 'cq-retired');
  const held: { release: () => void }[] = [];
  let hold = false;
  let ahead = 0;
  await page.route('**/api/v1/datasets/cq-retired/branches', async (route) => {
    const response = await route.fetch();
    const value = await response.json();
    for (const b of value.branches) if (b.name === 'main') b.head += ahead;
    if (hold) await new Promise<void>((release) => held.push({ release }));
    // an aborted request has nobody to answer
    await route.fulfill({ response, json: value }).catch(() => {});
  });
  await page.goto(merge('cq-retired'));
  await expect(page.getByRole('list', { name: 'Changes of the merge' })).toBeVisible({
    timeout: 30_000,
  });
  hold = true;
  await opener(page).click();
  await expect.poll(() => held.length).toBe(1);
  await update(request, 'cq-retired', 'INSERT DATA { <urn:new> <urn:p> 1 }');
  hold = false;
  ahead = 1;
  await page.getByRole('button', { name: 'Compare again' }).evaluate((b: HTMLElement) => b.click());
  await expect(drawer(page)).toContainText(/previewed on cq-retired at commit\s+2/);
  // the list for this preview shows another commit since
  await expect(state(page)).toHaveAttribute('data-state', 'stale');
  await expect(state(page)).toContainText('main is at commit 3 now');
  held[0].release();
  await page.waitForTimeout(500);
  await expect(state(page)).toHaveAttribute('data-state', 'stale');
});

test('a dry run that is dropped leaves nothing loading', async ({ page, request }) => {
  await kennel(request, 'cq-dropped');
  for (const name of ['same', 'broken'])
    expect(
      (await request.post('/api/v1/datasets/cq-dropped/branches', { data: { name } })).status(),
    ).toBe(201);
  let dry = 0;
  await page.route('**/api/v1/datasets/cq-dropped/merge', async (route) => {
    dry++;
    await new Promise((r) => setTimeout(r, 60_000));
    await route.abort().catch(() => {});
  });
  await page.route('**/api/v1/datasets/cq-dropped/merge?source=broken**', (route) =>
    route.fulfill({ status: 503, json: { error: 'overloaded' } }),
  );
  await page.goto(merge('cq-dropped'));
  await expect.poll(() => dry, { timeout: 30_000 }).toBe(1);
  await opener(page).click();
  await expect(state(page)).toHaveAttribute('data-state', 'loading');
  const source = page.getByRole('combobox', { name: 'Source branch' });
  // an up-to-date comparison starts no dry run of its own
  await source.selectOption('same');
  await expect(drawer(page).getByText('The write would change nothing.')).toBeVisible();
  await expect(state(page)).toHaveCount(0);
  // nor does a failed one
  await source.selectOption('dev');
  await expect.poll(() => dry).toBe(2);
  await expect(state(page)).toHaveAttribute('data-state', 'loading');
  await source.selectOption('broken');
  await expect(state(page)).toHaveAttribute('data-state', 'unavailable');
  await expect(state(page)).toContainText('Overloaded.');
});

test('a gate override shows its own preview beside the refusal it overrides', async ({
  page,
  request,
}) => {
  await kennel(request, 'cq-gate');
  await page.route('**/api/v1/datasets/cq-gate/merge', async (route) => {
    const body = route.request().postDataJSON();
    const gate = {
      passed: false,
      source: { branch: 'dev', seq: body.expect.source, branchId: 'a' },
      target: { branch: 'main', seq: body.expect.target, branchId: 'b' },
      suites: [{ suite: 'urn:suite', blocked: ['urn:check'], passed: false }],
    };
    if (!body.gateOverride)
      return route.fulfill({ status: 422, json: { code: 'gate-failed', error: 'Blocked', gate } });
    const { gateOverride, expect: heads, ...rest } = body;
    const response = await route.fetch({
      postData: { ...rest, expect: { source: heads.source, target: heads.target } },
    });
    // the server keeps the failed verdict and adds the override that admits it
    const value = await response.json();
    value.merge.gate = { ...gate, overridden: { principal: 'user:admin', ...gateOverride } };
    await route.fulfill({ response, json: value });
  });
  await page.goto(merge('cq-gate'));
  await expect(page.getByText('Merge gate refused this candidate.')).toBeVisible({
    timeout: 30_000,
  });
  await opener(page).click();
  await expect(state(page)).toHaveAttribute('data-state', 'unavailable');
  await expect(state(page)).toContainText('The merge gate refused this candidate');
  await drawer(page).getByRole('button', { name: 'Close consequences' }).click();
  await page.getByLabel('Reason for overriding').fill('known exception');
  await page.getByRole('button', { name: 'Preview override' }).click();
  await expect(page.getByRole('button', { name: 'Override and merge into main' })).toBeVisible();
  await opener(page).click();
  await expect(drawer(page).getByRole('region', { name: 'Added facts' })).toContainText('urn:note');
  await expect(state(page)).toHaveCount(0);
  await tab(page, 'Shapes').click();
  await expect(state(page)).not.toContainText('merge gate refused');
  await tab(page, 'Answers').click();
  const refusal = drawer(page).getByRole('region', { name: 'Overridden refusal' });
  await expect(refusal).toContainText('1 blocking: urn:check');
  await expect(refusal).toContainText('Overridden');
  await expect(refusal.getByText('Blocked', { exact: true })).toHaveCount(0);
  await expect(drawer(page)).toContainText('Reason for the override: known exception');
  await expect(drawer(page).getByRole('region', { name: 'Required checks' })).toHaveCount(0);
});

test('failed reads say why instead of showing nothing', async ({ page, request }) => {
  await kennel(request, 'cq-fail');
  let status = 403;
  let hold: Promise<void> | null = null;
  await page.route('**/api/v1/datasets/cq-fail/merge', async (route) => {
    if (hold) await hold;
    if (!status) return route.fallback();
    await route.fulfill({ status, json: { error: `refused with ${status}` } });
  });
  await page.goto(merge('cq-fail'));
  await expect(page.getByText('refused with 403')).toBeVisible({ timeout: 30_000 });
  await opener(page).click();
  for (const [code, expected] of [
    [403, 'unauthorized'],
    [503, 'unavailable'],
    [501, 'unsupported'],
  ] as const) {
    status = code;
    if (code !== 403) await drawer(page).getByRole('button', { name: 'Try again' }).click();
    for (const name of ['Facts', 'Shapes', 'Answers']) {
      await tab(page, name).click();
      await expect(state(page)).toHaveAttribute('data-state', expected);
      await expect(state(page)).toContainText(`efused with ${code}`);
    }
    await expect(drawer(page)).not.toContainText(/changes no facts|removes no facts/);
  }
  // the server does not have the route, so there is nothing to try again
  await expect(drawer(page).getByRole('button', { name: 'Try again' })).toHaveCount(0);
  await page.keyboard.press('Escape');
  let release = () => {};
  hold = new Promise((r) => (release = r));
  status = 0;
  await page.getByRole('button', { name: 'Compare again' }).click();
  await opener(page).click();
  await expect(state(page)).toHaveAttribute('data-state', 'loading');
  release();
  await expect(drawer(page).getByRole('region', { name: 'Added facts' })).toBeVisible();
});

test('an inference comparison the server refuses or caps is not read as empty', async ({
  page,
  request,
}) => {
  await kennel(request, 'cq-cap');
  await entail(page, 'cq-cap', null, 'the candidate exceeds the reasoning budget');
  await openMerge(page, 'cq-cap');
  await tab(page, 'Inferences').click();
  await drawer(page).getByRole('button', { name: 'Compute inference changes' }).click();
  await expect(state(page)).toContainText('The candidate exceeds the reasoning budget.');
  await expect(drawer(page)).not.toContainText('inferred triple');

  await page.unrouteAll();
  await entail(page, 'cq-cap', { ...DIFF, added: 240, sampleTruncated: true });
  await drawer(page).getByRole('button', { name: 'Compute again' }).click();
  await expect(state(page)).toHaveAttribute('data-state', 'incomplete');
  await expect(state(page)).toContainText('1 of 240 gained and 1 of 1 lost inferences');
  await expect(tab(page, 'Inferences')).toHaveAccessibleName('Inferences 241 Incomplete');
});

test('a capped change list counts the rest and lists more on request', async ({
  page,
  request,
}) => {
  await kennel(request, 'cq-many');
  await update(
    request,
    'cq-many@dev',
    `INSERT DATA { ${Array.from({ length: 505 }, (_, i) => `<urn:n${i}> <urn:p> 1 .`).join(' ')} }`,
  );
  await openMerge(page, 'cq-many');
  await expect(state(page)).toHaveAttribute('data-state', 'incomplete');
  await expect(state(page)).toContainText('The preview lists 500 of 508 changes.');
  await drawer(page).getByRole('button', { name: 'List more changes' }).click();
  await expect(tab(page, 'Facts')).toHaveAccessibleName('Facts 508');
  await expect(state(page)).toHaveCount(0);
  const added = drawer(page).getByRole('region', { name: 'Added facts' });
  await expect(added).toContainText('1–50 of 507');
  await added.getByRole('button', { name: 'Next' }).click();
  await expect(added).toContainText('51–100 of 507');
});

test('the shapes tab shows what the merge does to the guard results', async ({ page, request }) => {
  await kennel(request, 'cq-shapes');
  await openMerge(page, 'cq-shapes');
  await tab(page, 'Shapes').click();
  await expect(state(page)).toHaveAttribute('data-state', 'unavailable');
  await expect(state(page)).toContainText('no write-time validation');

  const head = (await (await request.get('/api/v1/datasets/cq-shapes/branches/main')).json()).head;
  await page.route(/\/api\/v1\/datasets\/cq-shapes\/settings\/validation$/, (route) =>
    route.fulfill({
      json: {
        language: 'shacl',
        config: { mode: 'reject', baseline: 'grandfather', shapes: { inline: SHAPES } },
        status: {
          mode: 'reject',
          shapeCount: 1,
          baseline: {
            commit: head,
            conforms: false,
            blocking: 3,
            total: 3,
            bySeverity: { violation: 3, warning: 0, info: 0 },
            millis: 1,
          },
          lastFullMillis: 1,
          counters: { passed: 0, warned: 0, rejected: 0, skipped: 0, bypassed: 0 },
          warnings: [],
        },
      },
    }),
  );
  await page.route('**/api/v1/datasets/cq-shapes/merge', async (route) => {
    const response = await route.fetch();
    const value = await response.json();
    value.outcome = 'rejected';
    value.validation = {
      language: 'shacl',
      status: 'rejected',
      blocking: 2,
      introduced: 1,
      total: 2,
      results: ['urn:rex', 'urn:old'].map((n) => ({
        focusNode: uri(n),
        resultPath: uri('urn:name'),
        sourceShape: uri('urn:DogShape'),
        sourceConstraintComponent: uri('urn:c'),
        messages: ['A dog needs a name'],
      })),
    };
    await route.fulfill({ response, json: value });
  });
  await page.reload();
  await expect(page.getByText("main's validation would refuse this result")).toBeVisible({
    timeout: 30_000,
  });
  await opener(page).click();
  await tab(page, 'Shapes').click();
  await expect(drawer(page).getByRole('definition')).toHaveText(['1', '2', '3', '2']);
  await expect(drawer(page).getByRole('table', { name: 'Validation results' })).toContainText(
    'A dog needs a name',
  );
  await expect(state(page)).toHaveCount(0);
  await expect(drawer(page).locator('[data-outcome="rejected"]')).toBeVisible();
});

test('the answers tab admits what is unknown and previews the removal of a support', async ({
  page,
  request,
}) => {
  await kennel(request, 'cq-impact');
  await openMerge(page, 'cq-impact');
  await tab(page, 'Answers').click();
  await expect(state(page)).toHaveAttribute('data-state', 'unsupported');
  await expect(state(page)).toContainText('changed answers are unknown');
  const preview = drawer(page).getByRole('button', { name: /^Preview removing <urn:tom>/ });
  await preview.click();
  const removal = page.getByRole('dialog', { name: 'Remove a support fact on a branch' });
  await expect(removal).toContainText('This creates a draft branch from main');
  await expect(removal).toContainText('urn:Cat');
  await page.keyboard.press('Escape');
  await expect(removal).toHaveCount(0);
  await expect(preview).toBeFocused();
  await expect(drawer(page)).toBeVisible();
  // opening the preview alone creates nothing
  const { branches } = await (await request.get('/api/v1/datasets/cq-impact/branches')).json();
  expect(branches).toHaveLength(2);
});

test('an ontology edit opens the drawer over its preview, which a failed analysis keeps', async ({
  page,
}) => {
  const UNI = 'http://example.org/uni#';
  let answer = 422;
  const asked: URLSearchParams[] = [];
  await page.route(/\/api\/v1\/datasets\/uni\/ontology\/axioms\?/, async (route) => {
    const p = new URL(route.request().url()).searchParams;
    if (!p.has('entailments')) return route.fallback();
    asked.push(p);
    if (answer !== 200)
      return route.fulfill({
        status: answer,
        json: { error: 'over the reasoning budget', code: 'reasoning-budget' },
      });
    const response = await route.fetch();
    await route.fulfill({
      response,
      json: {
        ...(await response.json()),
        entailments: {
          ...DIFF,
          removed: 0,
          newFindings: [],
          sample: {
            added: [[uri(`${UNI}Lab`), uri(SUBCLASS), uri(`${UNI}Agent`)]],
            removed: [],
          },
        },
      },
    });
  });
  await page.route('**/api/v1/datasets/*/ontology/iri-policy?*', (route) =>
    route.fulfill({ json: { policies: [] } }),
  );
  await page.goto('/ui/workbench/ontology?ds=uni');
  await expect(page.getByRole('button', { name: 'Agent', exact: true })).toBeVisible({
    timeout: 30_000,
  });
  await page.getByRole('button', { name: 'New', exact: true }).click();
  const create = page.getByRole('dialog', { name: 'New class' });
  await create.getByRole('textbox', { name: 'Label', exact: true }).fill('Lab');
  await create.getByRole('button', { name: 'Preview' }).click();
  const edit = page.getByRole('dialog', { name: /^Create class/ });
  const review = edit.getByRole('button', { name: 'Review consequences' });
  await review.click();
  await expect(drawer(page).getByRole('region', { name: 'Added facts' })).toContainText(
    `<${UNI}Lab>`,
  );
  await tab(page, 'Inferences').click();
  await drawer(page).getByRole('combobox', { name: 'Program' }).selectOption('rdfs');
  await expect(state(page)).toHaveAttribute('data-state', 'unavailable');
  await expect(state(page)).toContainText('Over the reasoning budget.');
  expect(asked[0].get('profile')).toBe('rdfs');
  await tab(page, 'Facts').click();
  await expect(drawer(page).getByRole('region', { name: 'Added facts' })).toContainText(
    `<${UNI}Lab>`,
  );
  answer = 200;
  await tab(page, 'Inferences').click();
  await drawer(page).getByRole('button', { name: 'Compute again' }).click();
  await expect(drawer(page)).toContainText('1 inferred triple added');

  // Escape closes the drawer and leaves the edit's dialog open
  await page.keyboard.press('Escape');
  await expect(drawer(page)).toHaveCount(0);
  await expect(edit).toBeVisible();
  await expect(review).toBeFocused();
  await expect(edit.getByRole('button', { name: 'Commit' })).toBeEnabled();
  await page.keyboard.press('Escape');
  await expect(edit).toBeHidden();
});

test('the drawer fills a phone without scrolling sideways', async ({ page, request }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await kennel(request, 'cq-phone');
  await openMerge(page, 'cq-phone');
  const box = (await drawer(page).boundingBox())!;
  expect(Math.round(box.width)).toBe(390);
  for (const name of ['Facts', 'Inferences', 'Shapes', 'Answers']) {
    await tab(page, name).click();
    const over = await drawer(page).evaluate((d) => d.scrollWidth - d.clientWidth);
    expect(over, name).toBeLessThanOrEqual(0);
  }
});
