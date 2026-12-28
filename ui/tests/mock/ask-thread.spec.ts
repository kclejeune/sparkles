// The Ask thread against the mock (C18 §6.2): the page at /ui/ask and the drawer docked
// on any page, opened with Shift+A and from the palette with the page's context as a
// chip; a turn's folds (Query, Rows, Sources, Steps), its citations and actions, feedback,
// a follow-up in the thread, Stop, the history's threads and reopening one, including a
// record kept before stored answers, keyboard-only use and the phone sheet.
//
// mock/assistant.mjs scripts the pipeline by words in the question, and starts the `org`
// history with one record of format 1.

import { expect, test, type Page } from '@playwright/test';
import { pageAction } from '../page-actions';
import { phone } from '../phone';

test.describe.configure({ timeout: 90_000 });

const UNI = 'http://example.org/uni#';

async function fresh(page: Page, ds = 'org', mode: 'preview' | 'run' = 'run') {
  await page.addInitScript(
    ([d, m]) => {
      localStorage.setItem('sparkles.dataset', d);
      localStorage.setItem('sparkles.askPrefs.local', JSON.stringify({ mode: m }));
      localStorage.removeItem('sparkles.queryTabs');
      sessionStorage.clear();
    },
    [ds, mode] as const,
  );
}

async function openAsk(page: Page) {
  await fresh(page);
  await page.goto('/ui/ask?ds=org');
  await expect(page.getByRole('textbox', { name: 'Question' })).toBeVisible({ timeout: 20_000 });
}

const thread = (page: Page) => page.getByRole('region', { name: 'Thread' });
const drawer = (page: Page) =>
  page.getByRole('complementary', { name: 'Ask' }).or(page.getByRole('dialog', { name: 'Ask' }));

async function askIn(scope: ReturnType<typeof thread>, question: string) {
  await scope.getByRole('textbox', { name: 'Question' }).fill(question);
  await scope.getByRole('textbox', { name: 'Question' }).press('Enter');
}

const turn = (scope: ReturnType<typeof thread>, question: string) =>
  scope.getByRole('article', { name: question });

test('a turn shows its answer, its folds and its citations, and its actions work', async ({
  page,
}) => {
  await openAsk(page);
  const t = thread(page);
  await askIn(t, 'Who is in the payments team?');
  const a = turn(t, 'Who is in the payments team?');
  await expect(a).toContainText('is in the answer', { timeout: 15_000 });
  // Query
  await a.getByRole('button', { name: /^Query/ }).click();
  await expect(a.locator('pre')).toContainText('ex:memberOf res:payments');
  // Rows, as a table
  await a.getByRole('button', { name: /^Rows/ }).click();
  await expect(a.getByRole('grid')).toContainText('Kai Ito');
  // a citation opens Sources and marks its row
  await a.getByRole('button', { name: 'Citation [1]' }).click();
  await expect(a.getByText('Cited rows', { exact: true })).toBeVisible();
  await expect(a.getByRole('grid').locator('[aria-selected="true"]')).toHaveCount(1);
  // memory facts about the cited entities, with their quotes
  await expect(a.getByText('Memory and documents', { exact: true })).toBeVisible();
  await expect(a.locator('blockquote').first()).toBeVisible();
  // Steps
  await a.getByRole('button', { name: /^Steps/ }).click();
  await expect(a).toContainText('mock · small, ok');
  await expect(a.getByRole('button', { name: 'Try harder' })).toBeVisible();
  // feedback goes through the feedback route
  const fb = page.waitForRequest((r) =>
    /\/api\/v1\/datasets\/org\/ai\/asks\/[^/]+\/feedback$/.test(r.url()),
  );
  await a.getByRole('group', { name: 'Feedback' }).getByRole('button', { name: 'Right' }).click();
  expect((await fb).postDataJSON()).toEqual({ outcome: 'accepted' });
  await expect(a.getByRole('button', { name: 'Right' })).toHaveAttribute('aria-pressed', 'true');

  // Open in Explore focuses a cited entity
  await a.getByRole('button', { name: 'Open in Explore' }).click();
  await expect(page).toHaveURL(/\/ui\/explore\?ds=org&iri=http/);
  await page.goBack();
  // Open in Query opens a tab with the question, its header and its rows
  await turn(thread(page), 'Who is in the payments team?')
    .getByRole('button', { name: 'Open in Query' })
    .click();
  await expect(page).toHaveURL(/\/ui\/query/);
  await expect(page.getByRole('tab', { name: 'Who is in the payments team?' })).toHaveAttribute(
    'aria-selected',
    'true',
  );
  await expect(page.getByRole('region', { name: 'Question' })).toContainText(
    'Who is in the payments team?',
  );
  // Save as query opens the Save as example dialog
  await page.goBack();
  await turn(thread(page), 'Who is in the payments team?')
    .getByRole('button', { name: 'Save as query' })
    .click();
  await expect(page.getByRole('dialog', { name: 'Save as example' })).toBeVisible({
    timeout: 15_000,
  });
});

test('a follow-up continues the thread, which the history lists and reopens', async ({ page }) => {
  await openAsk(page);
  const t = thread(page);
  await askIn(t, 'Who is in the payments team?');
  // a turn has its feedback once it ends
  await expect(
    turn(t, 'Who is in the payments team?').getByRole('group', { name: 'Feedback' }),
  ).toBeVisible({ timeout: 15_000 });
  const sent = page.waitForRequest((r) => r.url().endsWith('/api/v1/datasets/org/ai/asks'));
  await askIn(t, 'and their start dates?');
  const body = (await sent).postDataJSON();
  expect(body.thread).toMatch(/^[0-9a-f]{16}$/);
  expect(body.context).toEqual([
    { question: 'Who is in the payments team?', query: expect.stringContaining('res:payments') },
  ]);
  await expect(turn(t, 'and their start dates?')).toContainText('is in the answer', {
    timeout: 15_000,
  });
  // the history lists the thread with its two questions
  const list = page.getByRole('complementary', { name: 'Threads' });
  await expect(
    list.getByRole('button', { name: /Who is in the payments team\?.*2 questions/ }),
  ).toBeVisible();
  // New thread starts over, and the history reopens the thread from its stored answers
  await t.getByRole('button', { name: 'New thread' }).click();
  await expect(t.getByRole('article')).toHaveCount(0);
  await list.getByRole('button', { name: /Who is in the payments team\?.*2 questions/ }).click();
  await expect(t.getByRole('article')).toHaveCount(2);
  const stored = turn(t, 'Who is in the payments team?');
  await expect(stored).toContainText('is in the answer');
  // rows are not stored: Show rows runs the stored query again without a model
  const asks: string[] = [];
  page.on('request', (r) => r.url().endsWith('/api/v1/datasets/org/ai/asks') && asks.push(r.url()));
  await stored.getByRole('button', { name: /^Rows/ }).click();
  await stored.getByRole('button', { name: 'Show rows' }).click();
  await expect(stored.getByRole('grid')).toContainText('Kai Ito');
  expect(asks).toEqual([]);
});

test('a record kept before stored answers reopens as a thread of its own', async ({ page }) => {
  await openAsk(page);
  const list = page.getByRole('complementary', { name: 'Threads' });
  await list.getByRole('button', { name: /Which teams are there\?.*1 question, right/ }).click();
  const t = thread(page);
  const old = turn(t, 'Which teams are there?');
  await expect(old).toContainText('This answer was kept before answers were stored.');
  await expect(old.getByRole('button', { name: 'Right' })).toHaveAttribute('aria-pressed', 'true');
  await old.getByRole('button', { name: /^Query/ }).click();
  await expect(old.locator('pre')).toContainText('ex:Team');
  await old.getByRole('button', { name: /^Rows/ }).click();
  await old.getByRole('button', { name: 'Show rows' }).click();
  await expect(old.getByRole('grid')).toBeVisible();
});

test('Stop ends a running turn', async ({ page }) => {
  // the mock holds the stream before the summary for `hold: "summary"`
  await page.route('**/api/v1/datasets/org/ai/asks', async (route) => {
    const body = route.request().postDataJSON();
    await route.continue({ postData: JSON.stringify({ ...body, hold: 'summary' }) });
  });
  await openAsk(page);
  const t = thread(page);
  await askIn(t, 'Who is in the payments team?');
  const a = turn(t, 'Who is in the payments team?');
  await expect(a.getByRole('status')).toContainText('Summarizing', { timeout: 15_000 });
  await expect(a.getByRole('list', { name: 'Steps so far' })).toContainText('Rows');
  await t.getByRole('button', { name: 'Stop' }).click();
  await expect(a).toContainText('Stopped.');
  await expect(t.getByRole('button', { name: 'Ask', exact: true })).toBeVisible();
});

test('a clarification is answered in the turn', async ({ page }) => {
  await openAsk(page);
  const t = thread(page);
  await askIn(t, 'What does Ana work on?');
  const a = turn(t, 'What does Ana work on?');
  const choices = a.getByRole('group', { name: 'Which one is meant' });
  await expect(choices).toContainText('Which "Ana" do you mean?', { timeout: 15_000 });
  const sent = page.waitForRequest((r) => r.url().endsWith('/api/v1/datasets/org/ai/asks'));
  await choices.getByRole('button', { name: /Ana Lima/ }).click();
  expect((await sent).postDataJSON().clarification).toEqual({
    id: 'mention',
    value: 'http://example.org/resource/ana',
  });
  await expect(a.getByRole('group', { name: 'Which one is meant' })).toHaveCount(0, {
    timeout: 15_000,
  });
});

test.describe('the drawer on a Browse page', () => {
  test.beforeEach(async ({ request }) => {
    const r = await request.put('/api/v1/datasets/uni/settings/assistant', {
      data: { enabled: true, send: 'rows' },
    });
    expect(r.ok()).toBe(true);
  });
  test.afterEach(async ({ request }) => {
    await request.put('/api/v1/datasets/uni/settings/assistant', { data: {} });
  });

  test("a term page's Ask about this opens the drawer about the term", async ({ page }) => {
    await fresh(page, 'uni');
    await page.goto(`/ui/browse?ds=uni&iri=${encodeURIComponent(UNI + 'Professor')}`);
    await expect(page.locator('h1.term-title')).toBeVisible({ timeout: 30_000 });
    await pageAction(page, 'Ask about this');
    const d = drawer(page);
    await expect(d).toBeVisible();
    await expect(d).toContainText('About Professor');
    await expect(d.getByRole('textbox', { name: 'Question' })).toBeFocused();
  });

  test('opens with Shift+A and the class as context, and asks about it', async ({ page }) => {
    await fresh(page, 'uni');
    await page.goto(`/ui/browse?ds=uni&iri=${encodeURIComponent(UNI + 'Professor')}`);
    await expect(page.locator('h1.term-title')).toBeVisible({ timeout: 30_000 });
    await page.locator('h1.term-title').click();
    await page.keyboard.press('Shift+A');
    const d = drawer(page);
    await expect(d).toBeVisible();
    await expect(d.getByRole('textbox', { name: 'Question' })).toBeFocused();
    await expect(d).toContainText('About Professor');
    const sugg = d.getByRole('group', { name: 'Suggested questions' });
    await expect(sugg.getByRole('button', { name: 'What are its subclasses?' })).toBeVisible();
    const sent = page.waitForRequest((r) => r.url().endsWith('/api/v1/datasets/uni/ai/asks'));
    await sugg.getByRole('button', { name: 'What are its subclasses?' }).click();
    const body = (await sent).postDataJSON();
    expect(body.about).toEqual({ iri: UNI + 'Professor', label: 'Professor', kind: 'class' });
    expect(body.question).toBe('What are its subclasses?');
    await expect(
      d
        .getByRole('article', { name: 'What are its subclasses?' })
        .getByRole('group', { name: 'Feedback' }),
    ).toBeVisible({ timeout: 15_000 });
    // the chip can be removed, and the next question carries no resource
    await d.getByRole('button', { name: 'Remove the context About Professor' }).click();
    const next = page.waitForRequest((r) => r.url().endsWith('/api/v1/datasets/uni/ai/asks'));
    await d.getByRole('textbox', { name: 'Question' }).fill('How many people are there?');
    await d.getByRole('textbox', { name: 'Question' }).press('Enter');
    expect((await next).postDataJSON().about).toBeUndefined();
    // Open as page keeps the thread
    await d.getByRole('button', { name: 'Open as page' }).click();
    await expect(page).toHaveURL(/\/ui\/ask\?ds=uni/);
    await expect(thread(page).getByRole('article')).toHaveCount(2);
  });

  test('is usable with the keyboard alone', async ({ page }) => {
    await fresh(page, 'uni');
    await page.goto(`/ui/browse?ds=uni&iri=${encodeURIComponent(UNI + 'Professor')}`);
    await expect(page.locator('h1.term-title')).toBeVisible({ timeout: 30_000 });
    await page.locator('h1.term-title').click();
    await page.keyboard.press('Shift+A');
    await page.keyboard.type('Who teaches?');
    await page.keyboard.press('Enter');
    const d = drawer(page);
    const a = d.getByRole('article', { name: 'Who teaches?' });
    await expect(a.getByRole('button', { name: /^Steps/ })).toBeVisible({ timeout: 15_000 });
    // the folds are buttons in the tab order
    await a.getByRole('button', { name: /^Query/ }).focus();
    await page.keyboard.press('Enter');
    await expect(a.getByRole('button', { name: /^Query/ })).toHaveAttribute(
      'aria-expanded',
      'true',
    );
    // Escape closes the drawer
    await d.getByRole('textbox', { name: 'Question' }).focus();
    await page.keyboard.press('Escape');
    await expect(drawer(page)).toHaveCount(0);
  });
});

test.describe('on a phone', () => {
  test.use({ ...phone, viewport: { width: 390, height: 844 } });

  test('the drawer is a bottom sheet that fits the screen', async ({ page }) => {
    await fresh(page);
    await page.goto('/ui/explore?ds=org');
    await page
      .getByRole('button', { name: /search/i })
      .first()
      .click();
    await page.keyboard.type('who leads payments');
    await page.getByRole('option', { name: /Ask a question/ }).click();
    const sheet = page.getByRole('dialog', { name: 'Ask' });
    await expect(sheet).toBeVisible();
    await expect(sheet.getByRole('heading', { name: 'who leads payments' })).toBeVisible();
    await expect(sheet.getByRole('group', { name: 'Feedback' })).toBeVisible({ timeout: 15_000 });
    const box = await sheet.boundingBox();
    expect(box!.x).toBeGreaterThanOrEqual(0);
    expect(box!.x + box!.width).toBeLessThanOrEqual(391);
    expect(box!.y).toBeGreaterThan(50);
    const wide = await sheet.evaluate((el) => {
      const r = el.getBoundingClientRect();
      return [...el.querySelectorAll('*')]
        .filter((c) => c.getBoundingClientRect().right > r.right + 1)
        .map((c) => c.className || c.tagName);
    });
    expect(wide).toEqual([]);
    await page.keyboard.press('Escape');
    await expect(sheet).toHaveCount(0);
  });
});

test('thread selection wins a reversed response and confirmed deletion retries only failed records', async ({
  page,
}) => {
  const hold = Promise.withResolvers<void>();
  const records = ['a', 'b', 'c'].map((id, i) => ({
    id,
    thread: i ? 'second' : 'first',
    question: 'Question ' + id,
    at: '2026-01-01T00:00:0' + i + 'Z',
    outcome: 'none',
    result: 'answered',
    branch: 'dev',
    answer: { entities: ['http://example.org/resource/ana'] },
    commit: 4,
    query: 'ASK {}',
  }));
  const deleting = Promise.withResolvers<void>();
  const deleted: string[] = [];
  await page.route('**/api/v1/datasets/org/ai/asks?*', async (route) => {
    const params = new URL(route.request().url()).searchParams;
    const id = params.get('id');
    if (route.request().method() === 'DELETE') {
      deleted.push(id!);
      if (id === 'b') await deleting.promise;
      if (id === 'c' && deleted.length === 2)
        return route.fulfill({ status: 500, json: { message: 'retry' } });
      records.splice(
        records.findIndex((r) => r.id === id),
        1,
      );
      return route.fulfill({ json: {} });
    }
    const t = params.get('thread');
    if (t === 'first') await hold.promise;
    return route.fulfill({
      json: { asks: t ? records.filter((r) => r.thread === t) : records.slice().reverse() },
    });
  });
  await page.route('**/api/v1/datasets/org/memory/recall?*branch=dev*', (route) =>
    route.fulfill({
      json: {
        dataset: 'org',
        commit: 4,
        entities: [],
        citations: [],
        conflicts: [],
        truncated: false,
        prefixes: {},
      },
    }),
  );
  await openAsk(page);
  const list = page.getByRole('complementary', { name: 'Threads' });
  const recalls: string[] = [];
  page.on('request', (req) => {
    const u = new URL(req.url());
    if (u.pathname.endsWith('/recall')) recalls.push(u.pathname + u.search);
  });
  const first = page.waitForRequest(/datasets\/org\/ai\/asks\?.*thread=first/);
  await list.getByRole('button', { name: /Question a/ }).click();
  await first;
  await list.getByRole('button', { name: /Question b/ }).click();
  await expect(thread(page).getByRole('article')).toHaveCount(2);
  hold.resolve();
  await expect(thread(page)).toContainText('dev · commit:4');
  const selected = turn(thread(page), 'Question b');
  await selected.getByRole('button', { name: /^Sources/ }).click();
  await expect(selected).toContainText('Memory holds no facts with a source');
  // the evidence comes from the branch the answer read, never from main
  expect(new Set(recalls)).toEqual(new Set(['/api/v1/datasets/org/memory/recall?branch=dev']));
  const remove = thread(page).getByRole('button', { name: 'Delete', exact: true });
  page.once('dialog', (d) => d.dismiss());
  await remove.click();
  expect(deleted).toEqual([]);
  page.once('dialog', (d) => d.accept());
  await remove.click();
  const composer = thread(page).getByRole('form', { name: 'Ask a question' });
  const input = composer.getByRole('textbox', { name: 'Question' });
  await input.fill('Keep this draft');
  await expect(composer.getByRole('button', { name: 'Ask', exact: true })).toBeDisabled();
  await input.press('Enter');
  await expect(input).toHaveValue('Keep this draft');
  deleting.resolve();
  await expect(thread(page)).toContainText('1 deletion');
  await expect(thread(page)).not.toContainText('Question b');
  await thread(page).getByText('Retry remaining deletions').click();
  await expect(thread(page).getByRole('article')).toHaveCount(0);
  expect(deleted).toEqual(['b', 'c', 'c']);
  await expect(input).toHaveValue('Keep this draft');
  await expect(composer.getByRole('button', { name: 'Ask', exact: true })).toBeEnabled();
});
test('an interrupted stream labels a partial answer and excludes it from follow-up context', async ({
  page,
}) => {
  const requests: Record<string, unknown>[] = [];
  await page.route('**/api/v1/datasets/org/ai/asks', (route) => {
    requests.push(route.request().postDataJSON());
    return route.fulfill({
      contentType: 'text/event-stream',
      body: 'event: result\ndata: {"query":"ASK {}","explanation":"Partial draft"}\n\n',
    });
  });
  await openAsk(page);
  await askIn(thread(page), 'interrupted');
  await expect(turn(thread(page), 'interrupted')).toContainText('Incomplete answer');
  await askIn(thread(page), 'another');
  await expect(turn(thread(page), 'another')).toContainText('Incomplete answer');
  expect(requests[1].context).toBeUndefined();
});

for (const action of ['preview', 'answer', 'save'] as const) {
  test(`pinned Ask handoff for ${action} never executes SPARQL`, async ({ page }) => {
    const reads: string[] = [];
    await page.route('**/api/v1/datasets/org/ai/asks', (route) => {
      const query = 'SELECT ?name WHERE { VALUES ?name { "rerun" } }';
      const results =
        action === 'answer'
          ? {
              queryType: 'SELECT',
              vars: ['name'],
              rows: [[{ type: 'literal', value: 'original row' }]],
              meta: { commit: 1, sentRows: 1, totalRows: 1 },
            }
          : undefined;
      return route.fulfill({
        contentType: 'text/event-stream',
        body:
          'event: result\ndata: ' +
          JSON.stringify({ query, commit: 1, results }) +
          '\n\nevent: usage\ndata: {"outcome":"checked"}\n\n',
      });
    });
    await openAsk(page);
    if (action !== 'answer')
      await thread(page).getByRole('radio', { name: 'Preview first' }).click();
    await askIn(thread(page), 'Pinned question');
    const card = turn(thread(page), 'Pinned question');
    await expect(card).toContainText('commit:1');
    page.on('request', (req) => {
      if (new URL(req.url()).pathname === '/org/sparql') reads.push(req.postData() ?? req.url());
    });
    await card
      .getByRole('button', { name: action === 'save' ? 'Save as query' : 'Open in Query' })
      .click();
    await expect(page).toHaveURL(/\/ui\/query/);
    if (action === 'save')
      await expect(page.getByRole('dialog', { name: 'Save as example' })).toBeVisible();
    else {
      await expect(page.locator('.cm-content')).toContainText('VALUES ?name');
      await expect.poll(() => new URL(page.url()).searchParams.get('at')).toBe('commit:1');
      if (action === 'answer') await expect(page.getByRole('grid')).toContainText('original row');
    }
    await page.waitForLoadState('networkidle');
    expect(reads).toEqual([]);
  });
}

test('a terminal Ask error retains the server explanation without a usage event', async ({
  page,
}) => {
  await page.route('**/api/v1/datasets/org/ai/asks', (r) =>
    r.fulfill({
      contentType: 'text/event-stream',
      body: 'event: error\ndata: {"code":"provider-unavailable","message":"unavailable"}\n\n',
    }),
  );
  await openAsk(page);
  await askIn(thread(page), 'No provider');
  await expect(turn(thread(page), 'No provider').getByRole('alert')).toContainText(
    'model provider is not responding',
  );
});

test('a question carries the shared reasoning mode and the turn names it', async ({ page }) => {
  await openAsk(page);
  await page.getByRole('combobox', { name: 'Reasoning for Ask' }).selectOption('auto');
  await page.getByRole('combobox', { name: 'Rules for Ask' }).selectOption('owl-rl');
  const sent = page.waitForRequest(
    (r) => new URL(r.url()).pathname === '/api/v1/datasets/org/ai/asks' && r.method() === 'POST',
  );
  await askIn(thread(page), 'How many people are there?');
  expect((await sent).postDataJSON()).toMatchObject({
    reasoning: 'auto',
    reasoningProfile: 'owl-rl',
  });
  await expect(turn(thread(page), 'How many people are there?')).toContainText('Auto · OWL 2 RL');
});
