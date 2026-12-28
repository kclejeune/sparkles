// The link from a plan's operators to the query (spec U04) against the mock server: an operator of the plan
// marks its patterns in the editor and lights them on the pattern, a place in the editor
// and an element of the pattern select the operator, the strip under the tree shows the
// estimates beside the measurements, and the states stale, partial and estimate only.

import { expect, test, type Page } from '@playwright/test';
import { expectNoSidewaysScroll } from '../phone';
import {
  editor,
  patternCanvas,
  patternPane,
  ranPatternPane,
  resultsRegion as results,
  runQuery,
} from '../helpers/query';

const Q = `PREFIX foaf: <http://xmlns.com/foaf/0.1/>
SELECT * WHERE {
  ?a foaf:knows ?b .
  ?b foaf:name ?n .
}
LIMIT 20`;

const profile = (page: Page) => page.getByRole('region', { name: 'Operator profile' });
const row = (page: Page, text: string) => results(page).locator('.tr').filter({ hasText: text });
const operator = (page: Page, text: string, name: string) =>
  row(page, text).getByRole('button', { name });
/** The marked text of the editor, with the pieces of one mark joined. */
const marked = (page: Page) =>
  editor(page)
    .locator('.cm-line')
    .evaluateAll((lines) =>
      lines
        .map((l) =>
          [...l.querySelectorAll('.cm-plan-mark')]
            .filter((m) => !m.parentElement?.closest('.cm-plan-mark'))
            .map((m) => m.textContent)
            .join(''),
        )
        .filter(Boolean),
    );
/** The predicates lit on a canvas. */
const lit = async (page: Page) => {
  const raw = await patternCanvas(page).getAttribute('data-lit');
  return raw
    ? (JSON.parse(raw) as string[])
        .filter((id) => id.startsWith('e:'))
        .map((id) => (id.includes('knows') ? 'knows' : 'name'))
        .sort()
    : [];
};

async function openPlan(page: Page, text = Q) {
  await page.goto('/ui/query');
  await expect(editor(page)).toContainText('SELECT', { timeout: 30_000 });
  await runQuery(page, text, { select: 'phone', clear: true });
  await results(page).getByRole('tab', { name: /Plan/ }).click();
}

const KNOWS = '?a foaf:knows ?b';
const NAME = '?b foaf:name ?n';

test('an operator marks its patterns in the editor and lights them in the Pattern pane', async ({
  page,
}) => {
  await openPlan(page);
  await page.getByRole('button', { name: 'Pattern', exact: true }).first().click();
  await expect(patternPane(page)).toHaveAttribute('data-state', 'ok');
  // hovering previews it, without the numbers on the pattern
  await row(page, 'foaf:knows').hover();
  await expect.poll(() => marked(page)).toEqual([KNOWS]);
  await expect.poll(() => lit(page)).toEqual(['knows']);
  await expect(patternCanvas(page)).not.toHaveAttribute('data-overlay', /./);
  await page.mouse.move(0, 0);
  await expect.poll(() => marked(page)).toEqual([]);
  await expect.poll(() => lit(page)).toEqual([]);
  // selecting the join keeps both patterns marked
  await operator(page, 'HashJoin', 'HashJoin').click();
  await editor(page).hover();
  await expect.poll(() => marked(page)).toEqual([KNOWS, NAME]);
  await expect.poll(() => lit(page)).toEqual(['knows', 'name']);
});

test('the caret and the pattern select the operator in the tree', async ({ page }) => {
  await openPlan(page);
  await page.getByRole('button', { name: 'Pattern', exact: true }).first().click();
  const current = results(page).locator('.tr[aria-current="true"]');
  await editor(page).getByText('foaf:name').click();
  await expect(current).toContainText('foaf:name');
  await expect.poll(() => marked(page)).toEqual([NAME]);
  // the keyboard moves it too, and a place outside every pattern clears it
  await page.keyboard.press('ArrowUp');
  await expect(current).toContainText('foaf:knows');
  await page.keyboard.press('ControlOrMeta+Home');
  await expect(current).toHaveCount(0);
  await expect.poll(() => marked(page)).toEqual([]);
  // an edge under the pointer lights its operator, and a click selects it
  const c = patternCanvas(page);
  const screen = async () => JSON.parse((await c.getAttribute('data-screen')) ?? '{}');
  await expect
    .poll(async () => Object.keys(await screen()).some((k) => k.startsWith('e:')))
    .toBe(true);
  const id = Object.keys(await screen()).find((k) => k.startsWith('e:') && k.includes('knows'))!;
  const [x, y] = (await screen())[id];
  await c.hover({ position: { x, y } });
  await expect(row(page, 'foaf:knows')).toHaveClass(/\blit\b/);
  await expect.poll(() => marked(page)).toEqual([KNOWS]);
  await c.click({ position: { x, y } });
  await expect(current).toContainText('foaf:knows');
});

test('the strip shows estimates beside measurements and says what is missing', async ({ page }) => {
  await openPlan(page);
  await expect(profile(page)).toHaveAttribute('data-state', 'measured');
  // the strip keeps its height, or the last rows would move away from the pointer
  const height = async () => (await profile(page).boundingBox())!.height;
  const before = await height();
  await operator(page, 'foaf:knows', 'IndexScan').click();
  expect(await height()).toBe(before);
  const line = (name: string) => profile(page).getByRole('row').filter({ hasText: name });
  await expect(line('Estimated')).toContainText('400');
  await expect(line('Measured')).toContainText('12,000 ⚠ ×30');
  await expect(line('Measured')).toContainText('ms');
  await expect(line('Measured')).toContainText('not reported');
  await expect(profile(page).getByTestId('plan-live')).toContainText(
    'estimated 400 rows, measured 12,000 rows',
  );
  // an Explain has estimates alone
  await page.getByRole('button', { name: 'Explain', exact: true }).click();
  await expect(profile(page)).toHaveAttribute('data-state', 'estimate');
  await operator(page, 'foaf:knows', 'IndexScan').click();
  await expect(line('Measured')).toContainText('did not run');
  await expect.poll(() => marked(page)).toEqual([KNOWS]);
});

test('an edit makes the profile stale and drops the marks, and taking it back restores them', async ({
  page,
}) => {
  await openPlan(page);
  await operator(page, 'foaf:knows', 'IndexScan').click();
  await expect.poll(() => marked(page)).toEqual([KNOWS]);
  await editor(page).focus();
  await page.keyboard.type(' ');
  await expect(profile(page)).toHaveAttribute('data-stale', 'true');
  await expect(profile(page)).toContainText('Stale');
  await expect.poll(() => marked(page)).toEqual([]);
  // the numbers stay, since they are still the plan's
  await expect(profile(page)).toContainText('12,000');
  // not undo, which joins edits made within half a second, the test's whole query too
  await page.keyboard.press('Backspace');
  await expect(profile(page)).toHaveAttribute('data-stale', 'false');
  await operator(page, 'foaf:name', 'IndexScan').click();
  await expect.poll(() => marked(page)).toEqual([NAME]);
});

test('a stopped query has a partial profile whose operators still mark the text', async ({
  page,
}) => {
  await openPlanOfTimeout(page);
  await expect(profile(page)).toHaveAttribute('data-state', 'partial');
  await operator(page, 'foaf:knows', 'IndexScan').click();
  await expect(profile(page)).toContainText('(partial)');
  await expect.poll(() => marked(page)).toEqual([KNOWS]);
});

async function openPlanOfTimeout(page: Page) {
  await page.goto('/ui/query');
  await expect(editor(page)).toContainText('SELECT', { timeout: 30_000 });
  await runQuery(page, `${Q}\n# mock:timeout`, { select: 'phone', clear: true });
  await page.getByRole('button', { name: 'Explain why' }).click();
}

test('the arrows walk the tree, one Tab stop, and Escape clears the selection', async ({
  page,
}) => {
  await openPlan(page);
  const names = results(page).locator('.tr .name');
  await expect(names.first()).toBeVisible();
  await expect(results(page).locator('.tr .name[tabindex="0"]')).toHaveCount(1);
  await names.first().focus();
  await page.keyboard.press('End');
  await expect(names.last()).toBeFocused();
  // the focus previews what the pointer does
  await expect.poll(() => marked(page)).toEqual([NAME]);
  await page.keyboard.press('ArrowUp');
  await expect.poll(() => marked(page)).toEqual([KNOWS]);
  await page.keyboard.press('Enter');
  await expect(results(page).locator('.tr[aria-current="true"]')).toContainText('foaf:knows');
  // Left goes to the join, then closes it
  const join = operator(page, 'HashJoin', 'HashJoin');
  await page.keyboard.press('ArrowLeft');
  await expect(join).toBeFocused();
  const open = await names.count();
  await expect(join).toHaveAttribute('aria-expanded', 'true');
  await page.keyboard.press('ArrowLeft');
  await expect(join).toBeFocused();
  await expect(join).toHaveAttribute('aria-expanded', 'false');
  await expect(names).toHaveCount(open - 2);
  await page.keyboard.press('ArrowRight');
  await expect(names).toHaveCount(open);
  await expect(join).toHaveAttribute('aria-expanded', 'true');
  await page.keyboard.press('Escape');
  await expect(results(page).locator('.tr[aria-current="true"]')).toHaveCount(0);
  await expect(join).toBeFocused();
});

test('selecting an operator scrolls its pattern into view in the editor', async ({ page }) => {
  // the pattern is far below the fold of the editor
  await openPlan(page, `${'# a comment\n'.repeat(60)}${Q}`);
  await editor(page).press('ControlOrMeta+Home');
  await expect.poll(() => marked(page)).toEqual([]);
  await operator(page, 'foaf:name', 'IndexScan').click();
  await expect(editor(page).locator('.cm-plan-mark').first()).toBeInViewport();
  await expect.poll(() => marked(page)).toEqual([NAME]);
});

test('without a plan on screen the caret selects nothing and no text is marked', async ({
  page,
}) => {
  await openPlan(page);
  await operator(page, 'foaf:knows', 'IndexScan').click();
  await expect.poll(() => marked(page)).toEqual([KNOWS]);
  await results(page).getByRole('tab', { name: /Table/ }).click();
  await expect.poll(() => marked(page)).toEqual([]);
  await editor(page).getByText('foaf:name').click();
  await expect.poll(() => marked(page)).toEqual([]);
});

test('Plan on pattern marks the text only while a pattern draws the plan', async ({ page }) => {
  await openPlan(page);
  await results(page).getByRole('checkbox', { name: 'Plan on pattern' }).check();
  await operator(page, 'foaf:knows', 'IndexScan').click();
  await expect.poll(() => marked(page)).toEqual([KNOWS]);
  await results(page).getByRole('tab', { name: /Table/ }).click();
  await expect.poll(() => marked(page)).toEqual([]);
  // the caret selects nothing in a plan that is not on screen
  await editor(page).getByText('foaf:name').click();
  await expect.poll(() => marked(page)).toEqual([]);
  // the Pattern pane draws the plan, so the selection from before shows again
  await page.getByRole('button', { name: 'Pattern', exact: true }).first().click();
  await expect(patternCanvas(page)).toHaveAttribute('data-overlay', /./);
  await expect.poll(() => marked(page)).toEqual([KNOWS]);
  await patternPane(page).getByRole('button', { name: 'Close the Pattern pane' }).click();
  await expect.poll(() => marked(page)).toEqual([]);
});

test('a query with CRLF line ends and an emoji marks the right text both ways', async ({
  page,
}) => {
  const crlf = `# 😀 people\n# who know\n${Q}`.replaceAll('\n', '\r\n');
  await page.addInitScript((query) => {
    localStorage.setItem('sparkles.dataset', 'foaf');
    // the second tab swaps its text into the editor, which reports no edit for it
    const tabs = [
      { id: 't1', title: 'One', query: 'ASK {}' },
      { id: 't2', title: 'Two', query },
    ];
    localStorage.setItem('sparkles.queryTabs', JSON.stringify({ tabs, active: 't1' }));
  }, crlf);
  const sent = page.waitForRequest((r) => (r.postData() ?? '').includes('knows'));
  await page.goto('/ui/query');
  await expect(editor(page)).toContainText('ASK', { timeout: 30_000 });
  await page.getByRole('tab', { name: 'Two' }).click();
  await expect(editor(page)).toContainText('foaf:knows');
  await runQuery(page);
  // the run really has the line ends this test is about
  expect((await sent).postData()).toMatch(/\r\n|%0D%0A/i);
  await results(page).getByRole('tab', { name: /Plan/ }).click();
  await expect(profile(page)).toHaveAttribute('data-stale', 'false');
  await operator(page, 'foaf:name', 'IndexScan').click();
  await expect.poll(() => marked(page)).toEqual([NAME]);
  await editor(page).getByText('foaf:knows').click();
  await expect(results(page).locator('.tr[aria-current="true"]')).toContainText('foaf:knows');
  await expect.poll(() => marked(page)).toEqual([KNOWS]);
});

test('a saved query shows its own profile, not the Explain before it', async ({ page }) => {
  const plan = {
    operator: 'IndexScan',
    description: 'saved scan',
    columns: ['?s'],
    sortedOn: [],
    estimatedRows: 7,
    estimatedCost: 7,
    actualRows: 77,
    timeMs: 3,
    cached: false,
    children: [],
  };
  const timing = { parseMs: 0, planMs: 0, execMs: 3, serializeMs: 0, totalMs: 3 };
  const s = { type: 'uri', value: 'http://example.org/a' };
  await page.addInitScript(() => localStorage.setItem('sparkles.dataset', 'org'));
  await page.route('**/api/v1/datasets/org/stored-queries/named', (route) =>
    route.fulfill({
      json: {
        name: 'named',
        kind: 'SELECT',
        query: 'SELECT ?s WHERE { ?s ?p ?o }',
        parameters: {},
        version: { version: 1 },
      },
    }),
  );
  await page.route(/\/api\/v1\/datasets\/org\/stored-queries\/named\/run(\?|$)/, (route) =>
    route.fulfill({
      json: {
        queryType: 'SELECT',
        vars: ['s'],
        rows: [[s]],
        meta: { totalRows: 1, sentRows: 1, timing, plan },
      },
    }),
  );
  await page.goto('/ui/query?saved=named');
  await expect(page.getByLabel('Saved query parameters')).toBeVisible({ timeout: 30_000 });
  const runSaved = page.getByLabel('Saved query parameters').getByRole('button', { name: /Run/ });
  await runSaved.click();
  await results(page).getByRole('tab', { name: /Plan/ }).click();
  await expect(profile(page)).toHaveAttribute('data-state', 'measured');
  await expect(profile(page)).toContainText('ran from the server');
  await operator(page, 'saved scan', 'IndexScan').click();
  await expect(profile(page)).toContainText('77');
  // an Explain keeps the saved run's result: each view shows its own plan
  await page.getByRole('button', { name: 'Explain', exact: true }).click();
  await expect(profile(page)).toHaveAttribute('data-state', 'estimate');
  await results(page).getByRole('tab', { name: 'Plan', exact: true }).click();
  await expect(profile(page)).toHaveAttribute('data-state', 'measured');
  await operator(page, 'saved scan', 'IndexScan').click();
  await expect(profile(page)).toContainText('77');
  await expect.poll(() => marked(page)).toEqual([]);
});

test('the result’s Pattern tab keeps its highlight while the editor is stale', async ({ page }) => {
  await openPlan(page);
  await results(page).getByRole('checkbox', { name: 'Plan on pattern' }).check();
  await results(page)
    .getByRole('tab', { name: /Pattern/ })
    .click();
  await expect(ranPatternPane(page)).toHaveAttribute('data-state', 'ok');
  await editor(page).focus();
  await page.keyboard.type(' ');
  await expect(profile(page)).toHaveAttribute('data-stale', 'true');
  await operator(page, 'foaf:knows', 'IndexScan').click();
  await expect(ranPatternPane(page).locator('.pcanvas')).toHaveAttribute('data-lit', /knows/);
  await expect.poll(() => marked(page)).toEqual([]);
});

test.describe('at 390 px', () => {
  test.use({ viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true });
  test('the strip fits, and a tap on an operator marks the editor', async ({ page }) => {
    await openPlan(page);
    await operator(page, 'foaf:knows', 'IndexScan').tap();
    await expect(profile(page)).toContainText('12,000');
    await expect.poll(() => marked(page)).toEqual([KNOWS]);
    await expectNoSidewaysScroll(page, 'the Plan tab with the profile');
  });
});
