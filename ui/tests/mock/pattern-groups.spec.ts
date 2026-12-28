// The groups of the Pattern pane (spec U08 Phase 3): an edge moved into MINUS, NOT EXISTS
// and GRAPH and back, an alternative and a branch of a UNION, the handle that holds a
// group's edits, inline VALUES, the keyboard on a handle, touch targets at 390 px, and
// **Build a query** from a class of the Explore overview.

import { expect, test, type Page } from '@playwright/test';
import { expectNoSidewaysScroll, selectAll } from '../phone';

const editor = (page: Page) => page.locator('.cm-content');
const pane = (page: Page) => page.getByRole('region', { name: 'Pattern', exact: true });
const canvas = (page: Page) => pane(page).locator('.pcanvas');
const live = (page: Page) => pane(page).getByTestId('pattern-live');
const focused = (page: Page) => pane(page).getByTestId('pattern-focus');
const panel = (page: Page) => pane(page).getByRole('dialog', { name: 'Pattern element' });
const textOf = async (page: Page) =>
  (await editor(page).locator('.cm-line').allTextContents()).join('\n');
const groups = async (page: Page) =>
  JSON.parse((await canvas(page).getAttribute('data-graph')) ?? '{}').groups as string[];

const START = `PREFIX ex: <http://example.org/ontology#>
SELECT * WHERE {
  ?p ex:name ?n .
  ?p ex:worksFor ?c .
}`;

async function openPane(page: Page, text: string) {
  await page.goto('/ui/query');
  await expect(editor(page)).toContainText('SELECT', { timeout: 30_000 });
  await editor(page).click();
  await selectAll(page);
  await page.keyboard.press('Delete');
  await page.keyboard.insertText(text);
  await page.getByRole('button', { name: 'Pattern', exact: true }).click();
  await expect(pane(page)).toHaveAttribute('data-state', 'ok');
}

/** Focus the element whose description starts with `prefix`, with Tab. */
async function tabTo(page: Page, prefix: string) {
  await expect(async () => {
    await page.evaluate(() => (document.activeElement as HTMLElement | null)?.blur());
    await canvas(page).focus();
    for (let i = 0; i < 30; i++) {
      if (((await focused(page).textContent()) ?? '').startsWith(prefix)) return;
      await page.keyboard.press('Tab');
    }
    throw new Error(`no element of the canvas starts with ${prefix}`);
  }).toPass({ timeout: 10_000 });
}

/** Open the panel of the element whose description starts with `prefix`. */
async function open(page: Page, prefix: string) {
  await tabTo(page, prefix);
  await page.keyboard.press('Enter');
  await expect(panel(page)).toContainText(prefix);
}

test.describe.configure({ timeout: 60_000 });

test.beforeEach(async ({ page }) => {
  await page.addInitScript(() => {
    if (sessionStorage.getItem('pattern-test')) return;
    localStorage.removeItem('sparkles.patternPane');
    localStorage.removeItem('sparkles.patternLayouts');
    sessionStorage.setItem('pattern-test', '1');
  });
});

test('an edge moves into MINUS, NOT EXISTS and GRAPH, and back out', async ({ page }) => {
  await openPane(page, START);
  for (const [button, text, kind, label] of [
    ['Minus', 'MINUS { ?p ex:worksFor ?c . }', 'minus', 'MINUS'],
    ['Not exists', 'FILTER NOT EXISTS { ?p ex:worksFor ?c . }', 'not-exists', 'NOT EXISTS'],
  ]) {
    await open(page, 'edge ex:worksFor');
    await panel(page).getByRole('button', { name: button, exact: true }).click();
    await expect.poll(() => textOf(page)).toContain(text);
    await expect.poll(() => groups(page)).toEqual([kind]);
    await open(page, 'edge ex:worksFor');
    await expect(panel(page)).toContainText(`in ${label}`);
    // nothing of a MINUS is optional
    await expect(panel(page).getByRole('button', { name: 'Optional' })).toHaveCount(0);
    await panel(page)
      .getByRole('button', { name: `Take out of ${label}` })
      .click();
    await expect.poll(() => textOf(page)).toBe(START);
    // the pane has read the text again
    await expect.poll(() => groups(page)).toEqual([]);
  }
  await open(page, 'edge ex:worksFor');
  await panel(page).getByRole('button', { name: 'Graph…' }).click();
  await expect(panel(page).getByLabel('Graph', { exact: true })).toBeFocused();
  await page.keyboard.type('?g');
  await page.keyboard.press('Enter');
  await expect.poll(() => textOf(page)).toContain('GRAPH ?g { ?p ex:worksFor ?c . }');
  await expect(live(page)).toContainText('Moved the edge into GRAPH ?g');
  await expect.poll(() => groups(page)).toEqual(['graph']);
  // the handle renames the graph
  await open(page, 'group GRAPH ?g');
  await panel(page).getByLabel('Graph', { exact: true }).fill('ex:staff');
  await page.keyboard.press('Enter');
  await expect.poll(() => textOf(page)).toContain('GRAPH ex:staff { ?p ex:worksFor ?c . }');
});

test('an alternative makes a UNION, whose handle adds a branch', async ({ page }) => {
  await openPane(page, START);
  await open(page, 'edge ex:worksFor');
  await panel(page).getByRole('button', { name: 'Or…' }).click();
  await expect(panel(page).getByRole('combobox', { name: 'Or predicate' })).toBeFocused();
  await page.keyboard.type('ex:owns');
  await page.keyboard.press('Enter');
  await expect
    .poll(() => textOf(page))
    .toContain('{ ?p ex:worksFor ?c . } UNION { ?p ex:owns ?c . }');
  await expect.poll(() => groups(page)).toEqual(['union-branch', 'union-branch']);
  await open(page, 'group UNION · 2 of 2');
  await panel(page).getByRole('button', { name: 'Another branch' }).click();
  const form = pane(page).getByRole('form', { name: 'Add an edge' });
  await expect(form).toContainText('In a new branch');
  await form.getByLabel('From', { exact: true }).fill('?p');
  await form.getByLabel('Predicate', { exact: true }).fill('ex:advises');
  await form.getByLabel('To', { exact: true }).fill('?c');
  await form.getByRole('button', { name: 'Add', exact: true }).click();
  await expect.poll(() => textOf(page)).toContain('UNION { ?p ex:advises ?c . }');
  await expect.poll(async () => (await groups(page)).length).toBe(3);
  // Shift+E on a handle adds an edge in its group, and Delete removes the group
  await tabTo(page, 'group UNION · 3 of 3');
  await page.keyboard.press('Shift+E');
  await expect(form).toContainText('In UNION · 3 of 3');
  await page.keyboard.press('Escape');
  await tabTo(page, 'group UNION · 3 of 3');
  await page.keyboard.press('Delete');
  await expect.poll(() => textOf(page)).not.toContain('ex:advises');
  await expect.poll(() => groups(page)).toEqual(['union-branch', 'union-branch']);
});

test('a variable gets VALUES, whose node adds and removes terms', async ({ page }) => {
  await openPane(page, START);
  const drawn = (line: string) =>
    expect
      .poll(async () => JSON.parse((await canvas(page).getAttribute('data-graph')) ?? '{}').nodes)
      .toContainEqual(['VALUES ?n', line]);
  await open(page, 'variable ?n');
  await panel(page).getByRole('button', { name: 'Values', exact: true }).click();
  await expect(panel(page).getByLabel('First value')).toBeFocused();
  await page.keyboard.type('"Ada"');
  await page.keyboard.press('Enter');
  await expect.poll(() => textOf(page)).toContain('VALUES ?n { "Ada" }');
  await drawn('"Ada"');
  await open(page, 'values ?n');
  await panel(page).getByLabel('Value', { exact: true }).fill('"Grace Hopper"');
  await page.keyboard.press('Enter');
  await expect.poll(() => textOf(page)).toContain('VALUES ?n { "Ada" "Grace Hopper" }');
  await drawn('"Ada", "Grace Hopper"');
  await open(page, 'values ?n');
  await panel(page).getByRole('button', { name: 'Remove the value "Ada"' }).click();
  await expect.poll(() => textOf(page)).toContain('VALUES ?n { "Grace Hopper" }');
  await drawn('"Grace Hopper"');
  await tabTo(page, 'values ?n');
  await page.keyboard.press('Delete');
  await expect.poll(() => textOf(page)).toBe(START);
});

test('a form for a group closes when typing changes the groups', async ({ page }) => {
  await openPane(page, START.replace('?p ex:worksFor ?c .', 'MINUS { ?p ex:worksFor ?c }'));
  await open(page, 'group MINUS');
  await panel(page).getByRole('button', { name: 'Edge in this group' }).click();
  const form = pane(page).getByRole('form', { name: 'Add an edge' });
  await expect(form).toContainText('In MINUS');
  await editor(page).getByText('?p ex:name ?n .').click();
  await page.keyboard.press('Home');
  await page.keyboard.insertText('MINUS { ?p ex:left ?d } ');
  await expect(form).toHaveCount(0);
  await expect(live(page)).toContainText('Select the group again');
});

test('a form for a branch closes when the branches change places', async ({ page }) => {
  const query = (a: string, b: string) =>
    `PREFIX ex: <http://example.org/ontology#>\nSELECT * WHERE {\n  ${a} UNION ${b}\n}`;
  const [a, b] = ['{ ?p ex:name ?n }', '{ ?q ex:worksFor ?n }'];
  await openPane(page, query(a, b));
  await open(page, 'group UNION · 1 of 2');
  await panel(page).getByRole('button', { name: 'Edge in this group' }).click();
  const form = pane(page).getByRole('form', { name: 'Add an edge' });
  await expect(form).toBeVisible();
  await editor(page).click();
  await selectAll(page);
  await page.keyboard.insertText(query(b, a));
  await expect(form).toHaveCount(0);
  await expect(live(page)).toContainText('Select the group again');
});

test('Build a query opens the pane on the instances of a class of the overview', async ({
  page,
}) => {
  await page.goto('/ui/explore?ds=org');
  const ov = page.getByTestId('overview');
  await expect(ov).toBeVisible({ timeout: 30_000 });
  if ((await ov.getAttribute('data-mode')) !== 'classes')
    await ov.getByRole('combobox', { name: 'Group by' }).selectOption('mode:classes');
  await ov.getByRole('button', { name: 'List' }).click();
  await ov.locator('tbody tr').first().getByRole('button').first().click();
  const detail = ov.getByRole('region', { name: 'Selected node' });
  await expect(detail).toContainText('Class');
  await detail.getByRole('button', { name: 'Build a query' }).click();
  await expect(page).toHaveURL(/\/query\?/);
  await expect(pane(page)).toHaveAttribute('data-state', 'ok', { timeout: 30_000 });
  await expect(editor(page)).toContainText(/SELECT \* WHERE \{\s*\?\w+ a \S+ \./);
  await expect(canvas(page)).toBeFocused();
});

test.describe('on a phone', () => {
  test.use({ viewport: { width: 390, height: 844 }, hasTouch: true, isMobile: true });

  test('the group controls are 44 px targets, and nothing scrolls sideways', async ({ page }) => {
    await page.goto('/ui/query');
    await expect(editor(page)).toContainText('SELECT', { timeout: 30_000 });
    await editor(page).click();
    await selectAll(page);
    await page.keyboard.press('Delete');
    await page.keyboard.insertText(
      START.replace('?p ex:worksFor ?c .', '{ ?p ex:worksFor ?c } UNION { ?p ex:owns ?c }'),
    );
    await page.getByRole('button', { name: 'Pattern', exact: true }).tap();
    await expect(pane(page)).toHaveAttribute('data-state', 'ok');
    const at = async (id: string) => {
      const c = canvas(page);
      await expect
        .poll(async () => JSON.parse((await c.getAttribute('data-screen')) ?? '{}')[id])
        .toBeDefined();
      const [x, y] = JSON.parse((await c.getAttribute('data-screen')) ?? '{}')[id];
      await c.tap({ position: { x, y } });
    };
    await at('g:union-branch:0');
    await expect(panel(page)).toContainText('group UNION · 1 of 2');
    for (const b of await panel(page).locator('.actions button').all())
      expect((await b.boundingBox())!.height).toBeGreaterThanOrEqual(44);
    await expectNoSidewaysScroll(page, 'the panel of a group');
    await panel(page).getByRole('button', { name: 'Another branch' }).tap();
    await expect(pane(page).getByRole('form', { name: 'Add an edge' })).toContainText(
      'In a new branch',
    );
    await expectNoSidewaysScroll(page, 'the edge form of a branch');
  });
});
