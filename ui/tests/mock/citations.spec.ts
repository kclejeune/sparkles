// The provenance chain of a cited sentence (Ask, the Query page's global answers and the
// community reports), the Stale badges, and the ranking breakdown of retrieved hits.

import { expect, test, type Page, type Route } from '@playwright/test';
import { hold } from '../helpers/held';
import { expectNoSidewaysScroll, phone } from '../phone';

test.describe.configure({ timeout: 90_000 });

const RES = 'http://example.org/resource/';
const chain = (page: Page) => page.getByRole('dialog', { name: 'Where this comes from' });
const trace = (page: Page) => page.getByTestId('citation-chain');

/** The commit list with a data change at `seq` and, after it, GraphRAG's own commits. */
async function headAt(page: Page, seq: number, own = 0) {
  const commits = Array.from({ length: own + 1 }, (_, i) => ({
    seq: seq + own - i,
    parent: seq + own - i - 1,
    ref: `commit:${seq + own - i}`,
    timestamp: '2026-12-01T00:00:00.000Z',
    kind: i < own ? 'graphrag' : 'update',
    generation: 'g',
    bulk: false,
  }));
  await page.route('**/api/v1/datasets/org/commits?*', (r) =>
    r.fulfill({
      json: {
        dataset: 'org',
        datasetId: 'd',
        head: seq + own,
        firstRetained: 0,
        complete: true,
        commits,
        next: null,
      },
    }),
  );
}

/** Serve the payments report as the mock first seeds it, whatever other tests reviewed. */
async function seededReport(page: Page, over: Record<string, unknown> = {}) {
  const cite = `<<( <${RES}kai> <http://example.org/ontology#memberOf> <${RES}payments> )>>`;
  const iri = 'urn:x-sparkles:graphrag:org:1:pay';
  const report = {
    iri: 'urn:uuid:r1',
    title: 'The payments team',
    summary: 'Ana and Kai ship the checkout redesign.',
    status: 'reviewed',
    rating: 7,
    failure: null,
    revisionOf: null,
    droppedCitations: 0,
    droppedUnsupported: 0,
    sourceCommit: 1,
    findings: [{ text: 'Kai is on the team.', about: [], cites: [cite], unmatchedNames: [] }],
    ...over,
  };
  const row = { iri, level: 0, parent: null, memberCount: 1 };
  await page.route('**/api/v1/datasets/org/ai/graphrag/communities', (r) =>
    r.fulfill({
      json: {
        available: true,
        communities: [
          { ...row, report },
          { ...row, iri: `${iri}2`, report: { ...report, iri: 'urn:uuid:r2', title: 'Platform' } },
        ],
      },
    }),
  );
  await page.route('**/api/v1/datasets/org/ai/graphrag/community?*', (r) => {
    const second = new URL(r.request().url()).searchParams.get('iri') === `${iri}2`;
    return r.fulfill({
      json: {
        ...row,
        factCount: 1,
        members: [],
        children: [],
        report: second ? { ...report, iri: 'urn:uuid:r2', title: 'Platform' } : report,
      },
    });
  });
}

async function ask(page: Page, question: string) {
  await page.addInitScript(() => {
    localStorage.setItem('sparkles.dataset', 'org');
    localStorage.setItem('sparkles.askPrefs.local', JSON.stringify({ mode: 'run' }));
  });
  await page.goto('/ui/ask?ds=org');
  const thread = page.getByRole('region', { name: 'Thread' });
  const field = thread.getByRole('textbox', { name: 'Question' });
  await expect(field).toBeVisible({ timeout: 20_000 });
  await field.fill(question);
  await field.press('Enter');
  const turn = thread.getByRole('article', { name: question });
  await expect(turn.getByRole('group', { name: 'Feedback' })).toBeVisible({ timeout: 15_000 });
  return turn;
}
const TEAM = 'Who is in the payments team?';

test('a cited sentence opens its chain by keyboard, and the focus comes back', async ({ page }) => {
  const turn = await ask(page, TEAM);
  const sentence = turn.getByRole('button', { name: 'Ana Lima is in the answer' });
  await sentence.focus();
  await page.keyboard.press('Enter');
  const dialog = chain(page);
  await expect(dialog.getByRole('listitem')).toHaveCount(5);
  await expect(dialog.getByRole('blockquote').first()).toHaveText('Ana Lima is in the answer.');
  await expect(trace(page)).toHaveAttribute('data-phase', 'ready');
  // the fact the row states comes first, and the arrow keys walk the others
  const claims = dialog.getByRole('radio');
  await expect(claims.first()).toBeChecked();
  await expect(dialog.locator('.claim').first()).toContainText('in the row');
  await claims.first().focus();
  await page.keyboard.press('ArrowDown');
  await expect(claims.nth(1)).toBeChecked();
  // every claim has its source, and one of them a passage
  await expect(dialog).toContainText('Graph');
  let quoted = false;
  for (let i = 0; i < (await claims.count()) && !quoted; i++) {
    await claims.nth(i).check();
    quoted = (await dialog.getByRole('blockquote').count()) > 1;
  }
  expect(quoted).toBe(true);
  await expect(dialog).toContainText('The answer read commit 1.');
  await expect(dialog.locator('[data-signal="text"]')).toHaveAttribute('data-state', 'unused');

  await page.keyboard.press('Escape');
  await expect(dialog).toHaveCount(0);
  await expect(sentence).toBeFocused();

  // one click opens the entity at the commit the answer read
  await page.keyboard.press(' ');
  await dialog
    .locator('.jumps')
    .getByRole('link', { name: 'Ana Lima' })
    .or(dialog.locator(`.jumps a[title="${RES}ana"]`))
    .first()
    .click();
  await expect(page).toHaveURL(/\/ui\/explore\?.*at=commit%3A1/);
  expect(new URL(page.url()).searchParams.get('iri')).toBe(`${RES}ana`);
  await expect(dialog).toHaveCount(0);
});

test('a sentence opened before the last dialog reports its close stays open', async ({ page }) => {
  const turn = await ask(page, TEAM);
  const sentence = turn.getByRole('button', { name: 'Ana Lima is in the answer' });
  await sentence.click();
  await expect(trace(page)).toHaveAttribute('data-phase', 'ready');
  // the browser closes a dialog at once and tells the page in a later task
  await sentence.evaluate((el) => {
    document.querySelector<HTMLDialogElement>('dialog[open]')!.close();
    el.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
  });
  await page.evaluate(() => new Promise((r) => setTimeout(r, 200)));
  await expect(chain(page)).toBeVisible();
  await expect(trace(page)).toHaveAttribute('data-phase', 'ready');
  await page.keyboard.press('Escape');
  await expect(chain(page)).toHaveCount(0);
  await expect(sentence).toBeFocused();
});

test('an answer is stale once the graph moved past its commit', async ({ page }) => {
  await headAt(page, 5);
  const turn = await ask(page, TEAM);
  await expect(turn.getByTestId('stale-badge')).toBeVisible();
  await turn.getByRole('button', { name: 'Ana Lima is in the answer' }).click();
  await expect(trace(page)).toHaveAttribute('data-phase', 'stale');
  const stale = page.getByTestId('citation-stale');
  await expect(stale).toContainText('at commit 5');
  await expect(stale.getByRole('link', { name: 'See what changed' })).toHaveAttribute(
    'href',
    /diff=commit%3A5&diffFrom=commit%3A1/,
  );
});

test('GraphRAG’s own commits make neither an answer nor a report stale', async ({ page }) => {
  await headAt(page, 1, 3);
  await seededReport(page);
  await page.goto('/ui/datasets/org?tab=communities');
  const panel = page.getByTestId('communities');
  const read = page.waitForResponse('**/api/v1/datasets/org/commits?*');
  await panel.getByRole('button', { name: /The payments team/ }).click();
  await read;
  await panel.getByRole('button', { name: 'Trace the sources of finding 1' }).click();
  await expect(chain(page)).toContainText('The graph has not changed since.');
  await expect(trace(page)).toHaveAttribute('data-phase', 'ready');
  await expect(panel.locator('.detail').getByTestId('stale-badge')).toHaveCount(0);
});

test('a report shows Stale, and a finding leads to its fact, commit and entity', async ({
  page,
}) => {
  await headAt(page, 6);
  await seededReport(page);
  await page.goto('/ui/datasets/org?tab=communities');
  const detail = page.getByTestId('communities').locator('.detail');
  await page
    .getByTestId('communities')
    .getByRole('button', { name: /The payments team/ })
    .click();
  await expect(detail.getByTestId('stale-badge')).toHaveText('Stale');
  await expect(detail).toContainText('read commit 1, and the graph has changed since');
  const recall = page.waitForRequest('**/api/v1/datasets/org/memory/recall');
  const opener = detail.getByRole('button', { name: 'Trace the sources of finding 1' });
  await opener.click();
  expect((await recall).postDataJSON()).toMatchObject({ seeds: [`${RES}kai`], at: 'commit:1' });
  const dialog = chain(page);
  await expect(dialog).toContainText('Report finding');
  await expect(dialog).toContainText('The report was built from commit 1.');
  await expect(dialog.getByRole('link', { name: 'Explore main at commit 1' })).toBeVisible();
  await dialog.getByRole('button', { name: 'Close' }).click();
  await expect(opener).toBeFocused();
});

test('a global answer leads through its point and report, and names a replaced one', async ({
  page,
}) => {
  await headAt(page, 1);
  await seededReport(page);
  const turn = await ask(page, 'What are the main areas of work?');
  await expect(turn.getByTestId('stale-badge')).toHaveCount(0);
  // an uncited sentence has nothing to open
  await expect(turn.getByRole('button', { name: 'Both ship shared releases' })).toHaveCount(0);
  await turn.getByRole('button', { name: /^Most of the work/ }).click();
  const dialog = chain(page);
  await expect(dialog).toContainText('Point 1');
  await expect(dialog).toContainText('Ana and Kai ship the checkout redesign.');
  await expect(dialog.getByRole('link', { name: 'The payments team' })).toHaveAttribute(
    'href',
    /tab=communities&community=/,
  );
  await expect(dialog).toContainText('by importance rating');
  await expect(dialog).toContainText('90 of 100');
  await page.keyboard.press('Escape');

  await page.route('**/api/v1/datasets/org/ai/graphrag/communities', (r) =>
    r.fulfill({ json: { available: true, communities: [] } }),
  );
  await turn.getByRole('button', { name: /^Most of the work/ }).click();
  await expect(trace(page)).toHaveAttribute('data-phase', 'stale');
  await expect(dialog).toContainText('A later build or review replaced it.');
});

for (const [status, phase, text] of [
  [403, 'unauthorized', 'Not permitted to read the evidence.'],
  [501, 'unsupported', 'This server cannot recall the evidence of a fact.'],
  [500, 'unavailable', 'Could not read the evidence.'],
] as const)
  test(`evidence answered with ${status} is ${phase}, not empty`, async ({ page }) => {
    const turn = await ask(page, TEAM);
    const refuse = (r: Route) => r.fulfill({ status, json: { error: 'refused by the test' } });
    await page.route('**/api/v1/datasets/org/memory/recall', refuse);
    await turn.getByRole('button', { name: 'Ana Lima is in the answer' }).click();
    await expect(trace(page)).toHaveAttribute('data-phase', phase);
    const dialog = chain(page);
    await expect(dialog).toContainText(text);
    await expect(dialog).not.toContainText('No passage or document is recorded');
    await expect(page.getByTestId('citation-no-source')).toContainText('could not be read');
    // the sentence and its row stay, and a failed read can be tried again
    await expect(dialog).toContainText('Row 1');
    if (phase === 'unsupported') return;
    await page.unroute('**/api/v1/datasets/org/memory/recall', refuse);
    await dialog.getByRole('button', { name: 'Retry' }).click();
    await expect(trace(page)).toHaveAttribute('data-phase', 'ready');
  });

test('the evidence of a closed sentence never lands in the next one', async ({ page }) => {
  const turn = await ask(page, TEAM);
  let asked = 0;
  const held = await hold(page, '**/api/v1/datasets/org/memory/recall', async (r) => {
    if (asked++) return r.fallback();
    await r.fulfill({ status: 500, json: { error: 'late failure' } });
  });
  await turn.getByRole('button', { name: 'Ana Lima is in the answer' }).click();
  await held.asked;
  await expect(trace(page)).toHaveAttribute('data-phase', 'loading');
  await page.keyboard.press('Escape');
  await turn.getByRole('button', { name: /^There are 2 rows/ }).click();
  await held.release();
  await expect(trace(page)).toHaveAttribute('data-phase', 'ready');
  await expect(chain(page)).toContainText('Row 2');
  await expect(page.getByText('late failure')).toHaveCount(0);
});

test('a reopened answer without its rows says why it cannot be traced', async ({ page }) => {
  await ask(page, TEAM);
  await page.reload();
  const turn = page.getByRole('article', { name: TEAM });
  await turn.getByRole('button', { name: 'Ana Lima is in the answer' }).click();
  await expect(page.getByTestId('citation-note')).toContainText('Rows are not kept');
});

async function openQuery(page: Page) {
  await page.addInitScript(() =>
    localStorage.setItem('sparkles.askPrefs.local', JSON.stringify({ mode: 'run' })),
  );
  await page.goto('/ui/query?ds=org');
  await expect(page.getByRole('button', { name: 'Ask', exact: true })).toBeVisible({
    timeout: 20_000,
  });
}
/** Ask on the Query page, which writes the answer above the rows of its tab. */
async function askOnQuery(page: Page, question: string) {
  await page.getByRole('button', { name: 'Ask', exact: true }).click();
  const drawer = page.getByRole('complementary', { name: 'Ask' });
  await drawer.getByRole('textbox', { name: 'Question' }).fill(question);
  await drawer
    .getByRole('form', { name: 'Ask a question' })
    .getByRole('button', { name: 'Ask' })
    .click();
  return page.getByRole('region', { name: 'Answer', exact: true });
}
const SENTENCE = { name: 'Ana Lima is in the answer' };

test('an answer on the Query page belongs to its own result, not to a later run', async ({
  page,
}) => {
  await headAt(page, 5);
  await openQuery(page);
  const options = page.getByRole('button', { name: /^Options/ });
  await options.click();
  const reasoning = page.getByRole('combobox', { name: 'Reasoning', exact: true });
  await reasoning.selectOption('false');
  await options.click();
  const answer = await askOnQuery(page, TEAM);
  await expect(answer.getByTestId('stale-badge')).toBeVisible();
  // a setting changed after the answer does not change what the answer read
  await options.click();
  await reasoning.selectOption('');
  await options.click();
  const recall = page.waitForRequest('**/api/v1/datasets/org/memory/recall');
  await answer.getByRole('button', SENTENCE).click();
  expect((await recall).postDataJSON()).toMatchObject({ at: 'commit:1', reasoning: false });
  await expect(trace(page)).toHaveAttribute('data-phase', 'stale');
  await page.keyboard.press('Escape');

  // the same text run again gives rows that the answer was not written from
  await page.getByRole('button', { name: /^Run/ }).click();
  await expect(answer).toHaveCount(0);
  await expect(page.getByRole('grid')).toContainText('Kai Ito');
  await expect(page.getByRole('grid').locator('.cited')).toHaveCount(0);
  await page.getByRole('button', { name: 'Summarize again' }).click();
  await expect(answer.getByRole('button', SENTENCE)).toBeVisible();
});

test('a point that names no finding gives its report’s facts as context only', async ({ page }) => {
  await headAt(page, 1);
  await seededReport(page);
  await page.route('**/api/v1/datasets/org/ai/asks', async (r) => {
    const response = await r.fetch();
    const body = (await response.text()).replaceAll(
      '"findings":["urn:uuid:r1#f1"]',
      '"findings":[]',
    );
    await r.fulfill({ response, body });
  });
  const turn = await ask(page, 'What are the main areas of work?');
  await turn.getByRole('button', { name: /^Most of the work/ }).click();
  const dialog = chain(page);
  await expect(dialog).toContainText('The answer names no finding for this sentence');
  await expect(dialog.locator('.claim').first()).toContainText('context');
  await expect(dialog).toContainText('Finding in the report');
});

test('the failed read of a context report leaves the cited fact its own state', async ({
  page,
}) => {
  await headAt(page, 1);
  await seededReport(page);
  // the point lists a report it names no finding of before the one it cites
  await page.route('**/api/v1/datasets/org/ai/asks', async (r) => {
    const response = await r.fetch();
    const body = (await response.text()).replaceAll(
      '"reports":["urn:uuid:r1"]',
      '"reports":["urn:uuid:r2","urn:uuid:r1"]',
    );
    await r.fulfill({ response, body });
  });
  await page.route('**/api/v1/datasets/org/memory/recall', (r) =>
    r.request().postData()?.includes('resource/lee')
      ? r.fulfill({ status: 403, json: { error: 'no' } })
      : r.fulfill({
          json: {
            dataset: 'org',
            commit: 1,
            entities: [],
            citations: [],
            conflicts: [],
            truncated: true,
            prefixes: {},
          },
        }),
  );
  const turn = await ask(page, 'What are the main areas of work?');
  await turn.getByRole('button', { name: /^Most of the work/ }).click();
  const dialog = chain(page);
  await expect(trace(page)).toHaveAttribute('data-phase', 'unauthorized');
  const claims = dialog.getByRole('radio');
  await expect(claims).toHaveCount(2);
  // the cited fact is still the first and the chosen one, and both steps say it was left out
  await expect(claims.first()).toBeChecked();
  await expect(dialog.locator('.claim').first()).not.toContainText('context');
  await expect(dialog.getByText('It may still have a source.')).toHaveCount(2);
  await expect(dialog).not.toContainText('Not permitted');
  await claims.nth(1).check();
  await expect(dialog).toContainText('Not permitted to read the evidence.');
  await expect(page.getByTestId('citation-no-source')).toContainText('could not be read');
});

test('a kept report makes an answer stale although a later build ran', async ({ page }) => {
  // the last build read commit 3, but the cited report was kept from commit 1
  await headAt(page, 2, 2);
  await seededReport(page);
  await page.route('**/api/v1/datasets/org/ai/graphrag', (r) =>
    r.fulfill({ json: { available: true, enabled: true, lastBuild: { sourceCommit: 3 } } }),
  );
  const turn = await ask(page, 'What are the main areas of work?');
  await expect(turn.getByTestId('stale-badge')).toBeVisible();
});

test('a commit on a named branch makes its answer stale while main stays put', async ({ page }) => {
  await page.clock.install();
  let head = 4;
  const commit = () => ({ seq: head, kind: 'update', ref: `commit:${head}`, parent: head - 1 });
  await page.route(/\/api\/v1\/datasets\/org\/commits\?.*branch=dev/, (r) =>
    r.fulfill({ json: { head, complete: true, commits: [commit()], next: null } }),
  );
  await page.route('**/api/v1/datasets/org/branches', (r) =>
    r.fulfill({ json: { branches: [{ name: 'dev', id: 'b1', head }] } }),
  );
  const record = {
    id: 'a',
    thread: 'first',
    question: 'Question a',
    at: '2026-01-01T00:00:00Z',
    outcome: 'none',
    result: 'answered',
    branch: 'dev',
    commit: 4,
    query: 'ASK {}',
    answer: { summary: { text: 'Ana is there [1].', citations: [1] } },
  };
  await page.route('**/api/v1/datasets/org/ai/asks?*', (r) =>
    r.fulfill({ json: { asks: [record] } }),
  );
  await page.goto('/ui/ask?ds=org');
  const read = page.waitForResponse(/\/api\/v1\/datasets\/org\/commits\?.*branch=dev/);
  await page.getByRole('button', { name: /Question a/ }).click();
  const turn = page.getByRole('article', { name: 'Question a' });
  await expect(turn).toContainText('dev · commit:4');
  await read;
  await expect(turn.getByTestId('stale-badge')).toHaveCount(0);
  head = 5;
  await page.clock.runFor(31_000);
  await expect(turn.getByTestId('stale-badge')).toBeVisible();
});

test('a fact the bounded read left out is not said to lack a source', async ({ page }) => {
  await headAt(page, 1);
  await seededReport(page);
  await page.route('**/api/v1/datasets/org/memory/recall', (r) =>
    r.fulfill({
      json: {
        dataset: 'org',
        commit: 1,
        entities: [],
        citations: [],
        conflicts: [],
        truncated: true,
        prefixes: {},
      },
    }),
  );
  await page.goto('/ui/datasets/org?tab=communities');
  const panel = page.getByTestId('communities');
  await panel.getByRole('button', { name: /The payments team/ }).click();
  await panel.getByRole('button', { name: 'Trace the sources of finding 1' }).click();
  const dialog = chain(page);
  await expect(page.getByTestId('citation-no-source')).toContainText('It may still have a source');
  await expect(dialog).not.toContainText('No passage or document is recorded');
});

test('Ask sources link a fact’s full IRI, not its short name', async ({ page }) => {
  const turn = await ask(page, TEAM);
  await turn.getByRole('button', { name: /^Sources/ }).click();
  const link = turn.locator('.facts a[href*="/explore"]').first();
  await expect(link).toHaveAttribute('href', new RegExp(`iri=${encodeURIComponent(RES)}`));
});

test('a text hit from the named graphs says they were searched', async ({ page }) => {
  await page.route('**/foaf/sparql*', async (route) => {
    if (!(route.request().postData() ?? '').includes('GRAPH')) return route.continue();
    await route.fulfill({
      json: {
        queryType: 'SELECT',
        vars: ['s', 'score', 'literal', 'graph', 'predicate'],
        rows: [
          [
            { type: 'uri', value: 'urn:hit' },
            { type: 'literal', value: '1.5' },
            { type: 'literal', value: 'alice' },
            { type: 'uri', value: 'urn:source' },
            null,
          ],
        ],
        meta: { datasetId: 'i', commit: 4, graphScope: 'g', sentRows: 1, totalRows: 1 },
      },
    });
  });
  await page.goto('/ui/explore?ds=foaf&tab=search');
  await page.getByRole('checkbox', { name: 'named graphs' }).check();
  await page.getByRole('textbox', { name: 'Full-text query' }).fill('alice');
  const why = page.locator('.attribution').first();
  await why.locator('summary').click({ timeout: 20_000 });
  await expect(why.locator('[data-signal="scope"]')).toContainText('and the named graphs');
});

test('a hybrid hit shows its text, vector and fused ranks and its graph filter', async ({
  page,
}) => {
  await page.route('**/foaf/sparql*', async (route) => {
    if (!(route.request().postData() ?? '').includes('hybridSearch')) return route.continue();
    const lit = (value: string) => ({ type: 'literal', value });
    await route.fulfill({
      json: {
        queryType: 'SELECT',
        vars: ['s', 'score', 'textRank', 'vectorRank'],
        rows: [
          [{ type: 'uri', value: 'urn:both' }, lit('0.0320'), lit('2'), lit('3')],
          [{ type: 'uri', value: 'urn:text' }, lit('0.0149'), lit('7'), null],
        ],
        meta: { datasetId: 'i', commit: 4, graphScope: 'g', sentRows: 2, totalRows: 2 },
      },
    });
  });
  await page.goto('/ui/similar?ds=foaf&index=embedding&mode=hybrid&q=fox&graph=urn:g');
  const form = page.getByRole('region', { name: 'Query' });
  await form.getByRole('radio', { name: 'Vector', exact: true }).click();
  await form.getByLabel(/^Vector/).fill('[0,1,0,1,0,1,0,1]');
  await form.getByRole('button', { name: 'Search', exact: true }).click();
  const rows = page.getByRole('region', { name: 'Similar results' }).locator('tbody tr');
  await expect(rows.first()).toContainText('Text #2');
  await expect(rows.first()).toContainText('Vector #3');
  await expect(rows.first()).toContainText('Fused #1');
  await expect(rows.first()).toContainText('Graph filter');
  await expect(rows.nth(1)).toContainText('Vector not ranked');
  // the breakdown opens from the keyboard
  await rows.nth(1).locator('summary').focus();
  await page.keyboard.press('Enter');
  const signal = (key: string) => rows.nth(1).locator(`[data-signal="${key}"]`);
  await expect(signal('text')).toContainText('1 / (60 + 7) = 0.0149');
  await expect(signal('vector')).toHaveAttribute('data-state', 'absent');
  await expect(signal('scope')).toContainText('urn:g');
  await expect(signal('scope')).toContainText('commit:4');
  await expect(signal('fused')).toContainText('#2');
  // the entity column is narrow, and the explanation still gets a readable width
  expect((await signal('text').locator('dd').boundingBox())!.width).toBeGreaterThan(100);
});

test('a text hit and a recalled entity name the signals they did not use', async ({ page }) => {
  await page.goto('/ui/similar?ds=org&mode=recall&q=payments');
  const form = page.getByRole('region', { name: 'Query' });
  const results = page.getByRole('region', { name: 'Similar results' });
  await form.getByRole('button', { name: 'Search', exact: true }).click();
  await expect(results.locator('summary').first()).toContainText('Fused #1');
  await results.locator('summary').first().click();
  await expect(results.locator('[data-signal="text"]').first()).toContainText('#1');
  await expect(results.locator('[data-signal="vector"]').first()).toContainText('not used');
});

test.describe('on a phone', () => {
  test.use({ ...phone, viewport: { width: 390, height: 844 } });
  test('the chain fits the screen', async ({ page }) => {
    const turn = await ask(page, TEAM);
    await turn.getByRole('button', { name: 'Ana Lima is in the answer' }).click();
    await expect(trace(page)).toHaveAttribute('data-phase', 'ready');
    await expectNoSidewaysScroll(page, 'the citation chain');
  });
});
