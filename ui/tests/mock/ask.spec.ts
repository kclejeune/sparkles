// The Ask thread on the Query page against the mock (C18 Phase 2): preview first and run
// then show, the step indicator, a summary whose citations select rows, feedback and Try
// harder, an edit that clears the summary and Summarize again, clarification choices,
// graph variables, follow-ups, failure states, the server-side Asked list and the
// palette's Ask row. Each question asked in the drawer docked beside the editor opens in
// a tab, as the Ask bar's did. The thread itself is covered by ask-thread.spec.ts.
//
// mock/assistant.mjs scripts the pipeline by words in the question. Only `org` has an
// assistant.

import { expect, test, type Page } from '@playwright/test';
import { phone } from '../phone';

async function openQuery(page: Page, mode?: 'preview' | 'run') {
  await page.addInitScript((m) => {
    localStorage.setItem('sparkles.dataset', 'org');
    localStorage.removeItem('sparkles.queryTabs');
    sessionStorage.clear();
    if (m) localStorage.setItem('sparkles.askPrefs.local', JSON.stringify({ mode: m }));
  }, mode ?? null);
  await page.goto('/ui/query?ds=org');
  await expect(page.getByRole('button', { name: 'Ask', exact: true })).toBeVisible({
    timeout: 20_000,
  });
}

/** The Ask drawer docked beside the editor, or its sheet on a phone. */
const drawer = (page: Page) =>
  page.getByRole('complementary', { name: 'Ask' }).or(page.getByRole('dialog', { name: 'Ask' }));

async function ask(page: Page, question: string) {
  if (!(await drawer(page).isVisible())) {
    await page.getByRole('button', { name: 'Ask', exact: true }).click();
  }
  const d = drawer(page);
  await d.getByRole('textbox', { name: 'Question' }).fill(question);
  await d
    .getByRole('form', { name: 'Ask a question' })
    .getByRole('button', { name: 'Ask' })
    .click();
}

/** The tab's failure, apart from the thread's. */
const tabAlert = (page: Page) => page.locator('main').getByRole('alert');

test('preview first shows the checked query without running it (A22)', async ({ page }) => {
  const runs: string[] = [];
  page.on('request', (r) => {
    if (/\/org\/sparql$/.test(new URL(r.url()).pathname)) runs.push(r.url());
  });
  await openQuery(page);
  await page.getByRole('button', { name: 'Ask', exact: true }).click();
  await expect(drawer(page).getByRole('radio', { name: 'Preview' })).toBeChecked();
  await ask(page, 'Who is in the payments team?');
  await expect(page.getByRole('tab', { name: 'Who is in the payments team?' })).toHaveAttribute(
    'aria-selected',
    'true',
  );
  const header = page.getByRole('region', { name: 'Question' });
  await expect(header).toContainText('Finds the members of the payments team.');
  await expect(page.locator('.cm-content')).toContainText('ex:memberOf res:payments');
  await expect(page.getByText('Run a query to see results here.')).toBeVisible();
  expect(runs).toEqual([]);
  // Run runs the editor's query through the normal path
  await page.getByRole('button', { name: /^Run/ }).click();
  await expect(page.getByRole('grid')).toContainText('Kai Ito');
  expect(runs.length).toBe(1);
});

test('run then show answers with rows, a cited summary and feedback (A23, A25)', async ({
  page,
}) => {
  await openQuery(page, 'run');
  await page.getByRole('button', { name: 'Ask', exact: true }).click();
  await expect(drawer(page).getByRole('radio', { name: 'Run' })).toBeChecked();
  await ask(page, 'Who is in the payments team?');
  const answer = page.getByRole('region', { name: 'Answer' });
  await expect(answer).toContainText('is in the answer');
  await expect(answer).toContainText(/generated · cites 2 of 2 rows/);
  const grid = page.getByRole('grid');
  await expect(grid).toContainText('Kai Ito');
  // a citation selects its row
  await answer.getByRole('button', { name: '[1]' }).click();
  await expect(grid.locator('[aria-selected="true"]')).toHaveCount(1);
  // the model that answered, and feedback
  const bar = page.getByRole('group', { name: 'Answer feedback' });
  await expect(bar).toContainText('mock · small');
  await expect(bar.getByRole('button', { name: 'Try harder' })).toBeVisible();
  await bar.getByRole('button', { name: 'Correct', exact: true }).click();
  await expect(bar).toContainText('Feedback sent: accepted');
  // the summary can be collapsed, and stays collapsed
  await answer.getByRole('button', { name: 'Collapse the summary' }).click();
  await expect(answer).toContainText('The summary is collapsed.');
  await answer.getByRole('button', { name: 'Show the summary' }).click();

  // an edit clears the summary, and Summarize again asks for a new one
  await page.locator('.cm-content').click();
  await page.keyboard.press('Control+End');
  await page.keyboard.insertText('\n# narrowed');
  await expect(answer).toHaveCount(0);
  await expect(page.getByRole('region', { name: 'Question' }).getByText('edited')).toBeVisible();
  await bar.getByRole('button', { name: 'Summarize again' }).click();
  await expect(page.getByRole('region', { name: 'Answer' })).toContainText('is in the answer');
});

test('Try harder moves to the large model and then hides (A40)', async ({ page }) => {
  await openQuery(page, 'run');
  await ask(page, 'Who works on payments?');
  const bar = page.getByRole('group', { name: 'Answer feedback' });
  await expect(bar).toContainText('mock · small');
  await bar.getByRole('button', { name: 'Try harder' }).click();
  await expect(bar).toContainText('mock · large');
  await expect(bar.getByRole('button', { name: 'Try harder' })).toHaveCount(0);
});

test('a failed check escalates the repair, and the steps show it (A36)', async ({ page }) => {
  await openQuery(page, 'run');
  await ask(page, 'Who is on payments, needing a repair?');
  const bar = page.getByRole('group', { name: 'Answer feedback' });
  await expect(bar).toContainText('mock · large');
  await expect(bar).toContainText('1 escalation');
  await expect(page.locator('.cm-content')).toContainText('ex:memberOf res:payments');
  await expect(page.locator('.cm-content')).not.toContainText('ex:Teem');
});

test('an ambiguous mention asks which one is meant (A14)', async ({ page }) => {
  await openQuery(page, 'run');
  await ask(page, 'What does Ana work on?');
  const form = page.getByRole('form', { name: 'Clarify the question' });
  await expect(form).toContainText('Which "Ana" do you mean?');
  await form.getByRole('radio', { name: /Ana Lima/ }).check();
  await form.getByRole('button', { name: 'Continue' }).click();
  await expect(form).toHaveCount(0);
  await expect(page.getByRole('grid')).toContainText('Kai Ito');
});

test('graph variables open the graph with the pickers set (A39 UI)', async ({ page }) => {
  await openQuery(page, 'run');
  await ask(page, 'How are people and teams connected?');
  await expect(page.getByRole('tab', { name: 'Graph' })).toHaveAttribute('aria-selected', 'true');
  await expect(page.getByRole('combobox').filter({ hasText: '?person' }).first()).toHaveValue(
    'person',
  );
});

test('a follow-up carries the earlier turn, and New thread drops it', async ({ page }) => {
  await openQuery(page, 'run');
  await ask(page, 'Who is in the payments team?');
  await expect(page.getByRole('group', { name: 'Answer feedback' })).toBeVisible();
  const d = drawer(page);
  await expect(d.getByRole('textbox', { name: 'Question' })).toHaveAttribute(
    'placeholder',
    'Ask a follow-up',
  );
  const sent = page.waitForRequest((r) => r.url().endsWith('/api/v1/datasets/org/ai/asks'));
  await ask(page, 'and their start dates?');
  const body = (await sent).postDataJSON();
  expect(body.context).toEqual([
    { question: 'Who is in the payments team?', query: expect.stringContaining('res:payments') },
  ]);
  expect(typeof body.thread).toBe('string');
  await expect(d.getByRole('heading', { name: 'and their start dates?' })).toBeVisible();
  await d.getByRole('button', { name: 'New thread' }).click();
  await expect(d.getByRole('heading', { level: 3 })).toHaveCount(0);
});

test('failure states say what went wrong', async ({ page }) => {
  await openQuery(page, 'run');
  await ask(page, 'Ask the provider something');
  await expect(tabAlert(page)).toContainText('Retry later or open Query to run SPARQL.');
  await expect(drawer(page).getByRole('alert')).toContainText(
    'The model provider is not responding.',
  );
  await ask(page, 'Spend the budget');
  await expect(tabAlert(page)).toContainText(
    "This dataset's question budget for today is used up.",
  );
});

test('the Asked list comes from the server history (A34)', async ({ page }) => {
  await openQuery(page, 'run');
  await ask(page, 'Who belongs to payments, for the history?');
  await expect(page.getByRole('group', { name: 'Answer feedback' })).toBeVisible();
  await page.getByRole('button', { name: 'Library' }).click();
  const asked = page.getByRole('group', { name: 'Asked' });
  await expect(asked.getByRole('menuitem', { name: /for the history\?/ })).toBeVisible();
  await asked.getByRole('button', { name: 'Forget this question' }).first().click();
  await expect(asked.getByRole('menuitem', { name: /for the history\?/ })).toHaveCount(0);
});

test('the palette offers to ask the search text, and the drawer asks it on the page', async ({
  page,
}) => {
  await page.addInitScript(() => {
    localStorage.setItem('sparkles.dataset', 'org');
    sessionStorage.clear();
  });
  await page.goto('/ui/explore?ds=org');
  const search = page.getByPlaceholder(/^Find a resource/);
  await search.fill('who leads payments');
  await page.getByRole('option', { name: /Ask a question/ }).click();
  await expect(page).toHaveURL(/\/ui\/explore/);
  await expect(
    drawer(page).getByRole('heading', { name: 'who leads payments', level: 3 }),
  ).toBeVisible();
});

test('a dataset without an assistant offers no Ask (A19 UI)', async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem('sparkles.dataset', 'foaf'));
  await page.goto('/ui/query?ds=foaf');
  await expect(page.getByRole('region', { name: 'Results' })).toBeVisible({ timeout: 20_000 });
  await expect(page.getByRole('button', { name: 'Ask', exact: true })).toHaveCount(0);
  await page.keyboard.press('Shift+A');
  await expect(drawer(page)).toHaveCount(0);
});

test('a global question is answered from community reports, and switches to the data (C22 A6)', async ({
  page,
}) => {
  const bodies: Record<string, unknown>[] = [];
  page.on('request', (r) => {
    if (
      r.method() === 'POST' &&
      /\/api\/v1\/datasets\/org\/ai\/asks$/.test(new URL(r.url()).pathname)
    )
      bodies.push(r.postDataJSON());
  });
  await openQuery(page, 'run');
  await ask(page, 'What are the main areas of work?');
  const answer = page.getByTestId('global-answer');
  await expect(answer).toContainText('checkout redesign of the payments team');
  await expect(answer).toContainText('generated from community summaries');
  await expect(answer).toContainText('1 sentence cite no point');
  await answer.getByRole('button', { name: '[2]' }).click();
  await expect(answer.locator('#gpoint-2')).toHaveClass(/lit/);
  await answer.getByText('The payments team', { exact: true }).click();
  await expect(answer).toContainText('ontology#memberOf');
  await answer.getByRole('button', { name: 'Answer from the data' }).click();
  await expect(page.getByTestId('global-answer')).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Answer from summaries' })).toBeVisible();
  expect(bodies.at(-1)?.mode).toBe('local');
  await page.getByRole('button', { name: 'Answer from summaries' }).click();
  await expect(page.getByTestId('global-answer')).toBeVisible();
  expect(bodies.at(-1)?.mode).toBe('global');
  // running the query left in the editor never shows the global summary as row citations
  await page.getByRole('button', { name: /^Run/ }).click();
  await expect(page.getByRole('region', { name: 'Results' }).locator('.rbar')).toBeVisible();
  await expect(page.getByRole('region', { name: 'Answer', exact: true })).toHaveCount(0);
});

test.describe('a global answer on a phone', () => {
  test.use({ ...phone, viewport: { width: 390, height: 844 } });

  test('fits the screen', async ({ page }) => {
    await openQuery(page, 'run');
    await ask(page, 'What are the main areas of work?');
    // the sheet covers the page until it is closed
    await expect(drawer(page).getByRole('group', { name: 'Feedback' })).toBeVisible();
    await page.keyboard.press('Escape');
    await expect(drawer(page)).toHaveCount(0);
    const answer = page.getByTestId('global-answer');
    await expect(answer).toContainText('platform team');
    await answer.getByText('The payments team', { exact: true }).click();
    // the query page's toolbar can be wider than a phone, so the answer
    // itself is measured: nothing in it reaches past its own box
    const wide = await answer.evaluate((el) => {
      const box = el.getBoundingClientRect();
      return [...el.querySelectorAll('*')]
        .filter((c) => c.getBoundingClientRect().right > box.right + 1)
        .map((c) => c.className || c.tagName);
    });
    expect(wide).toEqual([]);
    const box = await answer.boundingBox();
    expect(box && box.x + box.width).toBeLessThanOrEqual(391);
  });
});

test("the check skips graph names, but not a variable or a prefixed name that ends in 'graph' or 'from'", async ({
  request,
}) => {
  const check = async (query: string) => {
    const r = await request.post('/api/v1/datasets/org/sparql/check', {
      data: { query, terms: true },
    });
    expect(r.ok()).toBe(true);
    return (await r.json()) as {
      issues: { code: string }[];
      terms: { term: string; iri: string }[];
    };
  };
  const ex = 'PREFIX ex: <http://example.org/ontology#>\n';
  const named = await check(
    `${ex}SELECT ?d WHERE { GRAPH <https://example.org/hr> { ?p ex:startDate ?d } }`,
  );
  expect(named.issues.map((i) => i.code)).not.toContain('unknown-term');
  expect(named.terms.map((t) => t.term)).toEqual(['ex:startDate']);
  const variable = await check(`${ex}SELECT ?graph WHERE { ?graph ex:misspelled ?o }`);
  expect(variable.issues.map((i) => i.code)).toContain('unknown-term');
  const prefixed = await check(`${ex}SELECT ?s WHERE { ?s ex:from ex:typo }`);
  expect(prefixed.terms.map((t) => t.term)).toEqual(['ex:from', 'ex:typo']);
  // GRAPH right after a triple's dot, and a comparison that is not an IRI
  const compact = await check(
    `${ex}SELECT * WHERE { ?s ex:startDate ?o.GRAPH <https://example.org/hr> { ?p ?q ?r } }`,
  );
  expect(compact.terms.map((t) => t.term)).toEqual(['ex:startDate']);
  const compared = await check('SELECT * WHERE { ?s ?p ?o FILTER(?o<STRLEN("#")&&?o>0) }');
  expect(compared.terms).toEqual([]);
  // a long string's lines are not read as IRIs or keywords
  const long = await check(
    'SELECT ?t WHERE { BIND("""first\n<relative>\nDELETE WHERE { }\nlast""" AS ?t) }',
  );
  expect(long.issues.map((i) => i.code)).not.toContain('not-a-query');
  expect(long.terms).toEqual([]);
  // GRAPH at the end of a prefixed name, with a letter outside ASCII or an escaped dot,
  // is part of the name
  for (const name of ['ex:café.GRAPH', 'ex:a\\.GRAPH']) {
    const dotted = await check(`${ex}SELECT * WHERE { ?s ${name} <http://example.org/typo> }`);
    expect(dotted.terms.map((t) => t.iri)).toContain('http://example.org/typo');
  }
});

test('opening a stored turn from the dock restores its branch before mounting its tab', async ({
  page,
}) => {
  await page.route('**/api/v1/datasets/org/ai/asks?*', (r) =>
    r.fulfill({
      json: {
        asks: [
          {
            id: 'a',
            thread: 'one',
            question: 'Read the project state',
            query: 'ASK { <urn:x> ?p ?o }',
            at: '2026-01-01T00:00:00Z',
            result: 'answered',
            outcome: 'none',
            branch: 'dev',
            commit: 4,
          },
        ],
      },
    }),
  );
  await openQuery(page);
  await page.getByRole('button', { name: 'Ask', exact: true }).click();
  const d = drawer(page);
  await d.getByRole('button', { name: 'History' }).click();
  await d.getByRole('menuitem', { name: /Read the project state/ }).click();
  await d.getByRole('button', { name: 'Open in Query' }).click();
  await expect(page.getByRole('tab', { name: 'Read the project state' })).toHaveAttribute(
    'aria-selected',
    'true',
  );
  await expect(page.locator('.cm-content')).toContainText('<urn:x>');
  await expect.poll(() => new URL(page.url()).searchParams.get('at')).toBe('commit:4');
  await expect.poll(() => new URL(page.url()).searchParams.get('branch')).toBe('dev');
});
