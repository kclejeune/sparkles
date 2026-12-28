// The withdrawal explorer on the pages that offer it. The mock has no entailment
// comparison and no claims, so these tests answer the routes a withdrawal reads and
// leave the rest of each page to the mock.

import { expect, test, type Page, type Route } from '@playwright/test';
import { list, readOnly, resource, usage } from '../../src/lib/sources-fixture';
import { expectNoSidewaysScroll, phone } from '../phone';

const NOTES = 'https://example.org/notes/2026-10-08';
const EX = 'http://example.org/';
const ID = '12345678-0000-4000-a000-000000000001';
const DRAFT = '12345678-0000-4000-a000-000000000002';
const APPLY = 'application/vnd.sparkles.update-apply+json';

type Term = { type: string; value: string };
type Triple = [Term, Term, Term];
const uri = (value: string): Term => ({ type: 'uri', value });
const isA = (s: string): Triple => [uri(EX + s), uri(EX + 'is'), uri(EX + 'Member')];

type State = {
  head: number;
  inferred: number;
  /** Lost inferences that the comparison counts. It lists one. */
  lost: number;
  queries: { name: string; kind: string }[];
  /** Whether the server has claims. */
  claims?: boolean;
  /** Answer a preview in another way. */
  onpreview?: (route: Route, update: string) => Promise<unknown> | undefined;
  onapply?: (route: Route) => Promise<unknown>;
};

/** Answers what a withdrawal reads and writes on `org`, and records the writes. */
async function serve(page: Page, over: Partial<State> = {}) {
  const s: State = { head: 7, inferred: 2, lost: 1, queries: [], ...over };
  const applied: { path: string; ifMatch: string; update: string }[] = [];
  let draft = '';

  const version = { version: 1, digest: 'sha256:v1', created: '2026-10-08T00:00:00Z' };
  const table = (vars: string[], rows: (Term | null)[][], state = {}) => ({
    json: {
      queryType: 'SELECT',
      vars,
      rows,
      meta: { totalRows: rows.length, status: 'complete', ...state },
    },
  });

  await page.route(
    (url) => /^\/(\$\/(branches|reason|queries)\/)?org(@[^/]+)?(\/|$)/.test(url.pathname),
    async (route) => {
      const request = route.request();
      const url = new URL(request.url());
      const path = decodeURIComponent(url.pathname);
      const body = request.postData() ?? '';

      if (path === '/api/v1/datasets/org/branches') {
        if (request.method() === 'POST') {
          draft = JSON.parse(body).name;
          const from = { branch: 'main', branchId: ID, seq: s.head };
          return route.fulfill({ json: { name: draft, id: DRAFT, head: s.head, from } });
        }
        const main = { name: 'main', id: ID, ordinal: 0, head: s.head, from: null };
        const branches = draft ? [main, { ...main, name: draft, id: DRAFT }] : [main];
        return route.fulfill({ json: { dataset: 'org', datasetId: ID, branches } });
      }
      if (path === '/api/v1/datasets/org/reasoning')
        return route.fulfill({
          json: s.inferred
            ? {
                profile: 'rdfs',
                inferred: s.inferred,
                head: s.head,
                commit: s.head,
                stale: false,
                commitsSince: 0,
                auto: { enabled: false },
                warnings: [],
              }
            : { reasoning: null, head: s.head },
        });
      if (path === '/api/v1/datasets/org/reasoning/explain') {
        const [subject, predicate, object] = isA('kept');
        const leaf = { triple: { s: subject, p: predicate, o: object }, depth: 1 };
        return route.fulfill({
          json: {
            mode: 'why',
            entailed: true,
            commit: s.head,
            source: 'materialized',
            more: false,
            stale: false,
            trees: [
              {
                id: 1,
                triple: { s: subject, p: predicate, o: object },
                kind: 'derived',
                rule: 'cax-sco',
                depth: 0,
                premises: [{ ...leaf, id: 2, kind: 'asserted', graph: 'https://example.org/hr' }],
              },
              {
                id: 3,
                triple: { s: subject, p: predicate, o: object },
                kind: 'derived',
                rule: 'prp-dom',
                depth: 0,
                premises: [{ ...leaf, id: 4, kind: 'asserted', graph: `${EX}withdrawn` }],
              },
            ],
          },
        });
      }
      if (path === '/api/v1/datasets/org/stored-queries')
        return route.fulfill({ json: { queries: s.queries.map((q) => ({ ...q, version })) } });
      if (path.startsWith('/api/v1/datasets/org/stored-queries/'))
        return route.fulfill({ json: { query: 'SELECT ?member { ?member a ?type }', version } });
      if (path.endsWith('/claims/resolve'))
        return s.claims
          ? route.fulfill({ json: { resolved: [{ record: { recordDigest: 'sha256:c' } }] } })
          : route.fulfill({ status: 501, json: { error: 'Claims are not supported.' } });
      if (path.endsWith('/claims/dependents'))
        return route.fulfill({ json: { commit: s.head, dependents: [], reports: [] } });
      if (path.endsWith('/claims/withdraw')) {
        // only a dry run is ever sent
        expect(JSON.parse(body).dryRun).toBe(true);
        return route.fulfill({
          json: {
            commit: s.head,
            committed: false,
            branchId: ID,
            withdrawals: [{ target: 'urn:claim', existing: false }],
            changed: {
              supportsEnded: ['urn:support'],
              removed: [{ output: `${EX}out`, triple: `<${EX}a> <${EX}is> <${EX}Claimed>` }],
            },
            dryRun: { wouldCommit: true, inserted: 2, deleted: 1, error: null },
          },
        });
      }
      if (path.includes('/sparql')) {
        if (body.includes('?supported ?elsewhere'))
          return route.fulfill(
            table(
              ['g', 's', 'p', 'o', 'supported', 'elsewhere', 'independent'],
              ['only', 'shared'].map((name) => [
                uri('https://example.org/memory'),
                ...isA(name),
                { type: 'literal', value: String(name === 'shared') },
                { type: 'literal', value: 'false' },
                { type: 'literal', value: String(name === 'shared') },
              ]),
            ),
          );
        if (body.includes('?elsewhere'))
          return route.fulfill(
            table(
              ['s', 'p', 'o', 'elsewhere'],
              [[...isA('direct'), { type: 'literal', value: 'false' }]],
            ),
          );
        if (body.includes('?d rdf:reifies')) return route.fulfill(table(['g', 's', 'p', 'o'], []));
        if (body.includes('SELECT DISTINCT ?s ?p ?o') && body.includes('urn:x-sparkles:inferred'))
          return route.fulfill(table(['s', 'p', 'o'], [isA('kept')]));
        if (body.includes('SELECT ?member'))
          return route.fulfill(
            table(
              ['member'],
              ['a', ...(path.startsWith('/org@') ? [] : ['b'])].map((x) => [uri(EX + x)]),
              path.startsWith('/org@')
                ? { commit: s.head + 1, datasetId: DRAFT }
                : { commit: s.head, datasetId: ID },
            ),
          );
        return route.fallback();
      }
      if (path.endsWith('/update')) {
        const onDraft = path.startsWith('/org@');
        const headers = {
          'Sparkles-Dataset-Id': ID,
          'Sparkles-Commit': String(s.head),
          ...(onDraft ? { 'Sparkles-Branch': draft, 'Sparkles-Branch-Id': DRAFT } : {}),
        };
        const commit = { seq: s.head + 1, parent: s.head, inserted: 0, deleted: 1 };
        const common = { dataset: 'org', datasetId: ID, commit };
        if (request.headers()['content-type'] === APPLY) {
          applied.push({
            path,
            ifMatch: request.headers()['if-match'],
            update: JSON.parse(body).applyUpdate,
          });
          if (s.onapply) return s.onapply(route);
          if (!onDraft) s.head++;
          return route.fulfill({
            headers: { ...headers, 'Sparkles-Commit': String(commit.seq) },
            json: { ...common, committed: true },
          });
        }
        const other = s.onpreview?.(route, body);
        if (other) return other;
        return route.fulfill({
          headers: {
            ...headers,
            'Sparkles-Dry-Run': 'true',
            'Sparkles-Dry-Run-Outcome': 'commit',
            'Accept-Post': APPLY,
          },
          json: {
            ...common,
            head: s.head,
            dryRun: true,
            committed: false,
            outcome: 'commit',
            wouldCommit: true,
            changes: {
              limit: 200,
              total: 1,
              truncated: false,
              quads: [
                {
                  op: '-',
                  subject: `<${EX}kept>`,
                  predicate: `<${EX}is>`,
                  object: `<${EX}Member>`,
                  graph: `<${EX}withdrawn>`,
                },
              ],
            },
            ...(url.searchParams.get('entailments') === 'true' && s.inferred
              ? {
                  entailments: {
                    removed: s.lost,
                    sample: { added: [], removed: [isA('gone')] },
                    newFindings: [],
                    warnings: [],
                  },
                }
              : {}),
          },
        });
      }
      return route.fallback();
    },
  );
  return { state: s, applied };
}

const explorer = (page: Page) => page.getByTestId('withdrawal-explorer');
const dialog = (page: Page) => page.getByRole('dialog', { name: 'Withdraw a source' });
const bucket = (page: Page, name: 'lost' | 'survives' | 'unknown') =>
  page.getByTestId(`withdrawal-${name}`);
const settled = (page: Page, state: string) =>
  expect(explorer(page)).toHaveAttribute('data-state', state);
const sourceButton = (page: Page) =>
  page.getByRole('button', { name: `Preview withdrawal of ${NOTES}`, exact: true });

async function open(page: Page) {
  await page.goto('/ui/memory?ds=org');
  await sourceButton(page).click();
}

test('a source splits its dependents into three buckets, with proof', async ({ page }) => {
  const { applied } = await serve(page, { queries: [{ name: 'members', kind: 'SELECT' }] });
  await open(page);
  await settled(page, 'incomplete');
  await expect(dialog(page)).toContainText('What stops being true if this source is removed');

  await expect(bucket(page, 'lost').getByRole('heading')).toHaveText(/^Lost\s+2$/);
  await expect(bucket(page, 'lost')).toContainText('Only this source supports it.');
  await expect(bucket(page, 'survives').getByRole('heading')).toHaveText(
    /^Survives via other support\s+2$/,
  );
  await expect(bucket(page, 'survives')).toContainText('Another source supports it');
  await expect(bucket(page, 'unknown').getByRole('heading')).toHaveText(/^Unknown \/ capped\s+1$/);
  await expect(bucket(page, 'unknown')).toContainText('members');

  // the proof opens over the dialog, and closing it returns to the control
  const proof = bucket(page, 'survives').getByRole('button', { name: /Show proof of/ });
  await proof.focus();
  await page.keyboard.press('Enter');
  await expect(page.getByRole('dialog').last()).toContainText('https://example.org/hr');
  await page.keyboard.press('Escape');
  await expect(proof).toBeFocused();
  await expect(dialog(page)).toBeVisible();

  // a draft branch settles the registered answer without a write to the branch in view
  await page.getByRole('button', { name: 'Compare answers on a draft branch' }).click();
  await settled(page, 'ready');
  await expect(bucket(page, 'lost')).toContainText('Loses 1 of 2 rows.');
  await expect(bucket(page, 'unknown')).toContainText('None.');
  expect(applied).toHaveLength(1);
  expect(applied[0].path).toMatch(/^\/org@withdrawal-/);

  await page.keyboard.press('Escape');
  await expect(dialog(page)).toHaveCount(0);
  await expect(sourceButton(page)).toBeFocused();
});

test('a capped comparison counts what it leaves out and never calls it surviving', async ({
  page,
}) => {
  await serve(page, { inferred: 500, lost: 9, queries: [] });
  await open(page);
  await settled(page, 'incomplete');
  // one listed fact, one listed inference and eight that the server only counted
  await expect(bucket(page, 'lost').getByRole('heading')).toHaveText(/^Lost\s+10$/);
  await expect(bucket(page, 'lost')).toContainText('8 not listed.');
  await expect(bucket(page, 'unknown')).toContainText(/\d+ not listed\./);
  await expect(bucket(page, 'survives').getByRole('heading')).toHaveText(/\s2$/);
  await expect(page.getByRole('checkbox', { name: /I accept that \d+ dependent/ })).toBeVisible();
});

test('a withdrawal needs consent, sends the previewed update and reports the commit', async ({
  page,
}) => {
  const { applied } = await serve(page);
  await open(page);
  await settled(page, 'ready');
  const withdraw = page.getByRole('button', { name: 'Withdraw', exact: true });
  await expect(withdraw).toBeDisabled();
  await page.getByRole('checkbox', { name: /I want to withdraw/ }).press('Space');
  await withdraw.click();
  const receipt = page.getByRole('status').filter({ hasText: 'in commit 8' });
  await expect(receipt).toBeFocused();
  expect(applied).toHaveLength(1);
  expect(applied[0]).toMatchObject({ path: '/org/update', ifMatch: `W/"${ID}:7:ttl"` });
  expect(applied[0].update).toContain(`prov:used <${NOTES}>`);
  await page.getByRole('button', { name: 'Close', exact: true }).last().click();
  await expect(dialog(page)).toHaveCount(0);
});

test('a change to the dataset takes the consent back before any write', async ({ page }) => {
  const { state, applied } = await serve(page);
  await open(page);
  await settled(page, 'ready');

  // the head moves before the consent
  state.head = 8;
  const consent = page.getByRole('checkbox', { name: /I want to withdraw/ });
  await consent.click();
  await settled(page, 'stale');
  await expect(page.getByRole('alert')).toContainText('Preview out of date');
  await expect(consent).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Withdraw', exact: true })).toBeDisabled();
  const again = page.getByRole('button', { name: 'Preview again' });
  await expect(again).toBeFocused();

  // a new preview starts without the earlier consent, and a move after it is caught as well
  await again.press('Enter');
  await settled(page, 'ready');
  await expect(consent).not.toBeChecked();
  const read = page.waitForResponse((r) => r.url().endsWith('/api/v1/datasets/org/branches'));
  await consent.check();
  await read;
  state.head = 9;
  await page.getByRole('button', { name: 'Withdraw', exact: true }).click();
  await settled(page, 'stale');
  expect(applied).toHaveLength(0);
});

test('a write without an answer is reported as unconfirmed', async ({ page }) => {
  await serve(page, { onapply: (route) => route.abort() });
  await open(page);
  await settled(page, 'ready');
  await page.getByRole('checkbox', { name: /I want to withdraw/ }).check();
  await page.getByRole('button', { name: 'Withdraw', exact: true }).click();
  await expect(page.getByRole('alert')).toContainText('Withdrawal not confirmed');
  await expect(page.getByRole('alert')).toContainText('may have been published');
});

test('each refusal has its own state and offers no withdrawal', async ({ page }) => {
  const { state } = await serve(page);
  await page.goto('/ui/memory?ds=org');
  for (const [status, name, title] of [
    [403, 'unauthorized', 'Not authorized'],
    [501, 'unsupported', 'Not supported by this server'],
    [500, 'unavailable', 'Withdrawal unavailable'],
  ] as const) {
    state.onpreview = (route) => route.fulfill({ status, json: { error: 'refused' } });
    await sourceButton(page).click();
    await settled(page, name);
    await expect(page.getByRole('alert')).toContainText(title);
    await expect(bucket(page, 'survives')).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'Withdraw', exact: true })).toBeDisabled();
    await page.keyboard.press('Escape');
    await expect(dialog(page)).toHaveCount(0);
  }
});

test('a late preview of the previous target is ignored', async ({ page }) => {
  let release = () => {};
  const held = new Promise<void>((done) => (release = done));
  let finished = () => {};
  const answered = new Promise<void>((done) => (finished = done));
  const { state } = await serve(page);
  state.onpreview = (route, update) =>
    update.includes(NOTES)
      ? held
          .then(() => route.fulfill({ status: 403, json: { error: 'late' } }))
          // the page aborted this request when the target changed
          .catch(() => {})
          .finally(finished)
      : undefined;
  await open(page);
  await settled(page, 'loading');
  const iri = dialog(page).getByRole('combobox', { name: 'IRI' });
  await iri.fill('https://example.org/other');
  await settled(page, 'idle');
  await iri.press('Enter');
  await settled(page, 'ready');
  release();
  await answered;
  await settled(page, 'ready');
  await expect(page.getByRole('checkbox', { name: /example\.org\/other/ })).toBeVisible();
  await expect(page.getByRole('alert')).toHaveCount(0);
});

test('a claim is previewed by its own route and never written', async ({ page }) => {
  const { state } = await serve(page, { queries: [{ name: 'members', kind: 'SELECT' }] });
  await page.goto('/ui/memory?ds=org');
  await page.getByRole('button', { name: 'Preview a claim withdrawal' }).click();
  await settled(page, 'idle');
  await page.getByRole('button', { name: 'Preview withdrawal', exact: true }).last().click();
  await expect(page.getByRole('alert')).toContainText('Enter an IRI.');
  const iri = dialog(page).getByRole('combobox', { name: 'IRI' });
  await iri.fill('https://example.org/claims/1');
  await iri.press('Enter');
  await settled(page, 'unsupported');

  // a server with claims previews one, and nothing on the page can write it
  state.claims = true;
  await page.getByRole('button', { name: 'Preview again' }).click();
  await expect(bucket(page, 'lost')).toContainText('http://example.org/Claimed');
  await expect(dialog(page)).toContainText('only previews the withdrawal of a claim');
  await expect(page.getByRole('checkbox', { name: /I want to withdraw/ })).toHaveCount(0);
  await expect(page.getByRole('button', { name: /Compare answers/ })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Withdraw', exact: true })).toBeDisabled();
});

test('a reader is refused the preview, because a dry run needs write permission', async ({
  page,
}) => {
  await serve(page, {
    onpreview: (route) =>
      route.fulfill({ status: 403, json: { error: 'reader may not write org' } }),
  });
  await page.route('**/api/v1/auth/me', (route) =>
    route.fulfill({
      json: {
        authEnabled: true,
        principal: { kind: 'token', name: 'reader' },
        method: 'bearer',
        server: [],
        datasets: { org: 'read' },
        canMintTokens: false,
        logout: false,
      },
    }),
  );
  await open(page);
  await settled(page, 'unauthorized');
  await expect(page.getByRole('alert')).toContainText('needs write permission');
  await expect(bucket(page, 'survives')).toHaveCount(0);
  await expect(page.getByRole('checkbox', { name: /I want to withdraw/ })).toHaveCount(0);
  await expect(page.getByRole('button', { name: /Compare answers/ })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Withdraw', exact: true })).toHaveCount(0);
});

test('the graphs of a dataset and of a source load offer the preview', async ({ page }) => {
  await serve(page);
  await page.goto('/ui/datasets/org');
  const graph = page.getByRole('button', { name: /Preview withdrawal of https:/ }).first();
  await graph.click();
  await settled(page, 'ready');
  await expect(dialog(page).getByRole('combobox', { name: 'Target' })).toHaveValue('graph');
  await expect(bucket(page, 'lost')).toContainText('No other graph states it.');
  await page.keyboard.press('Escape');
  await expect(graph).toBeFocused();

  await page.route('**/api/v1/server/catalog/resources', (route) =>
    route.fulfill({ json: { access: { admin: false, create: [] }, resources: [] } }),
  );
  await page.route('**/api/v1/datasets/org/catalog/manifests/1', (route) =>
    route.fulfill({
      json: {
        by: 'ana',
        reloadedFrom: null,
        plan: {
          files: [
            {
              graph: `${EX}loaded`,
              url: 'https://example.org/a.ttl',
              source: { resource: 'a', version: '1' },
            },
          ],
        },
      },
    }),
  );
  await page.goto('/ui/datasets/org?tab=sources');
  await page.getByRole('spinbutton', { name: 'Commit' }).fill('1');
  await page.getByRole('button', { name: 'Read manifest' }).click();
  await page.getByRole('button', { name: `Preview withdrawal of ${EX}loaded` }).click();
  await settled(page, 'ready');
  // the caller reads the catalog, so the tab offers the inspection and no write
  await expect(page.getByTestId('withdrawal-explorer')).toContainText('its sources in the catalog');
  await expect(page.getByRole('checkbox', { name: /I want to withdraw/ })).toHaveCount(0);
  await expect(page.getByRole('button', { name: /Compare answers/ })).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Withdraw', exact: true })).toHaveCount(0);
});

/** The Sources tab of `org`, whose withdrawn graph was loaded from `obo-go` and `obo-chebi`. */
async function catalog(page: Page) {
  const at = { dataset: 'org', graph: `${EX}withdrawn` };
  const records = ['obo-go', 'obo-chebi'].map((id) => resource(id));
  const c = {
    readers: [] as string[],
    chebi: Promise.resolve() as Promise<unknown>,
    fails: false,
  };
  const seen = () => records.map((r) => (c.readers.includes(r.id) ? readOnly(r) : r));
  await page.route('**/api/v1/server/catalog/resources', (route) =>
    route.fulfill({ json: list(seen(), []) }),
  );
  await page.route('**/api/v1/server/catalog/resources/*/usage', async (route) => {
    const r = records.find((x) => route.request().url().includes(`/${x.id}/`))!;
    if (r.id === 'obo-chebi') {
      await c.chebi;
      if (c.fails) return route.fulfill({ status: 500, json: { error: 'broken' } });
    }
    return route.fulfill({ json: usage(r, [at]) });
  });
  return c;
}
const previewGraph = (page: Page) =>
  page
    .getByRole('button', { name: `Preview withdrawal of ${EX}withdrawn`, exact: true })
    .first()
    .click();

test('a withdrawal waits for the complete provenance of the graph', async ({ page }) => {
  await serve(page, { queries: [{ name: 'members', kind: 'SELECT' }] });
  const c = await catalog(page);
  let answer = () => {};
  c.chebi = new Promise<void>((resolve) => (answer = resolve));
  const consent = page.getByRole('checkbox', { name: /I want to withdraw/ });
  const compare = page.getByRole('button', { name: /Compare answers/ });
  const none = async () => {
    await settled(page, 'incomplete');
    await expect(explorer(page)).toContainText('the complete provenance of this dataset');
    await expect(consent).toHaveCount(0);
    await expect(compare).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'Withdraw', exact: true })).toHaveCount(0);
  };
  await page.goto('/ui/datasets/org?tab=sources');
  await previewGraph(page);
  await none();
  answer();
  await expect(consent).toBeVisible();
  await expect(compare).toBeVisible();

  c.fails = true;
  await page.reload();
  await expect(page.locator('main')).toContainText('Some provenance could not be read');
  await previewGraph(page);
  await none();
});

test('a grant lost during the last read of the head stops the withdrawal, also when it returns', async ({
  page,
}) => {
  const { applied } = await serve(page);
  await page.clock.install();
  const c = await catalog(page);
  await page.goto('/ui/datasets/org?tab=sources');
  await previewGraph(page);
  await settled(page, 'ready');
  const consent = page.getByRole('checkbox', { name: /I want to withdraw/ });
  const withdraw = page.getByRole('button', { name: 'Withdraw', exact: true });
  const read = page.waitForResponse((r) => r.url().endsWith('/api/v1/datasets/org/branches'));
  await consent.check();
  await read;

  // a loss takes the consent back, and a later grant does not return it
  c.readers = ['obo-chebi'];
  await page.clock.runFor(61_000);
  await expect(consent).toHaveCount(0);
  await expect(withdraw).toHaveCount(0);
  c.readers = [];
  await page.clock.runFor(61_000);
  await expect(consent).not.toBeChecked();
  await expect(withdraw).toBeDisabled();

  const again = page.waitForResponse((r) => r.url().endsWith('/api/v1/datasets/org/branches'));
  await consent.check();
  await again;
  let answer = () => {};
  const held = new Promise<void>((resolve) => (answer = resolve));
  let asked = false;
  await page.route('**/api/v1/datasets/org/branches', async (route) => {
    asked = true;
    await held;
    return route.fallback();
  });
  await withdraw.click();
  await expect.poll(() => asked).toBe(true);
  c.readers = ['obo-chebi'];
  await page.clock.runFor(61_000);
  await expect(withdraw).toHaveCount(0);
  // the access is back before the head is known, and the consent is not
  c.readers = [];
  await page.clock.runFor(61_000);
  await expect(withdraw).toBeDisabled();
  answer();
  await settled(page, 'unauthorized');
  await expect(page.getByRole('alert')).toContainText('the withdrawal was not written');
  expect(applied).toEqual([]);
});

test.describe('on a phone', () => {
  test.use(phone);
  test('the explorer fits the screen', async ({ page }) => {
    await serve(page);
    await open(page);
    await settled(page, 'ready');
    await expectNoSidewaysScroll(page, 'the withdrawal explorer');
  });
});
