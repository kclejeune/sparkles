import { expect, test, type Page, type Route } from '@playwright/test';
import { editor, setEditorText, seedQueryTab, runQueryButton, resultsGrid } from '../helpers/query';
import { openPalette, paletteOption, VIEWPORTS } from '../helpers/shell';

const text = 'SELECT ?x WHERE { ?x ?p ?o }';
const headers = {
  'Sparkles-Commit': '7',
  'Sparkles-Dataset-Id': 'ds',
  'Sparkles-Graph-Scope': 'default',
};
const rows = [
  [{ type: 'literal', value: 'bonjour', 'xml:lang': 'fr' }],
  [{ type: 'uri', value: 'urn:here' }],
];
const reply = (route: Route, totalRows = 2) =>
  route.fulfill({
    headers,
    json: {
      queryType: 'SELECT',
      vars: ['x'],
      rows,
      meta: { commit: 7, sentRows: 2, totalRows },
    },
  });
const opts = (page: Page) => page.getByRole('button', { name: /^Options/ });
const library = (page: Page) => page.getByRole('button', { name: 'Library', exact: true });

async function open(page: Page) {
  await seedQueryTab(page, 'org', text, { once: true, limit: 1000 });
  await page.goto('/ui/query');
  await expect(editor(page)).toBeVisible();
}

test('reload, closed drafts and keyboard dataset switching isolate unsaved text', async ({
  page,
}) => {
  await open(page);
  await setEditorText(page, 'ASK { <urn:draft> ?p ?o }');
  await page.reload();
  await expect(editor(page)).toContainText('urn:draft');
  await page.getByRole('button', { name: 'Close Query 1' }).click();
  await page.reload();
  await library(page).click();
  await page.getByRole('menuitem', { name: 'Reopen Query 1' }).click();
  await expect(editor(page)).toContainText('urn:draft');
  const button = page.locator('.scope .ds-button');
  await button.press('ArrowDown');
  const selected = page
    .getByRole('listbox', { name: 'Datasets' })
    .getByRole('option', { selected: true });
  await expect(selected).toBeFocused();
  await page.keyboard.press('ArrowDown');
  await page.keyboard.press('Enter');
  await expect(editor(page)).not.toContainText('urn:draft');
  await expect(page).not.toHaveTitle(/org/);
  await page.goto('/ui/query?ds=org');
  await expect(editor(page)).toContainText('urn:draft');
});

test('edits during format and Explain keep comparison and download on the submitted read', async ({
  page,
}) => {
  await page.addInitScript(() => localStorage.setItem('sparkles.formatOnRun', 'true'));
  let release!: () => void;
  const wait = new Promise<void>((resolve) => (release = resolve));
  await page.route('**/api/v1/tools/format', async (route) => {
    await wait;
    await route.fulfill({ status: 422 });
  });
  const requests: { body: string | null; params: URLSearchParams }[] = [];
  await page.route(/\/org\/sparql\?/, (route) => {
    const req = route.request();
    if (req.postData()?.startsWith('SELECT DISTINCT')) return route.fallback();
    requests.push({ body: req.postData(), params: new URL(req.url()).searchParams });
    return req.headers().accept === 'text/csv'
      ? route.fulfill({ headers, body: 'x\nbonjour' })
      : reply(route, requests.length === 1 ? 1200 : 2400);
  });
  await open(page);
  await opts(page).click();
  const mode = page.getByRole('combobox', { name: 'Reasoning', exact: true });
  await mode.selectOption('demand');
  const pending = page.waitForRequest('**/api/v1/tools/format');
  await runQueryButton(page).click();
  await pending;
  await setEditorText(page, 'ASK {}');
  await opts(page).click();
  await mode.selectOption('false');
  await page.locator('.limit select').selectOption({ label: '10,000 rows' });
  await opts(page).click();
  release();
  await expect(resultsGrid(page)).toBeVisible();
  expect(requests[0].body).toBe(text);
  expect(requests[0].params.get('send')).toBe('1000');
  expect(requests[0].params.get('reasoning')).toBe('demand');
  const held = new Promise<Route>(
    (resolve) => void page.route(/\/api\/v1\/datasets\/org\/sparql\/plan/, resolve),
  );
  await page.getByRole('button', { name: 'Explain', exact: true }).click();
  const explain = await held;
  await setEditorText(page, 'SELECT * {}');
  await page.getByRole('button', { name: 'Cancel Explain' }).click();
  await explain.abort();
  await expect(resultsGrid(page)).toBeVisible();
  await page.getByTestId('compare-off-btn').click();
  const badge = page.getByTestId('reasoning-comparison');
  await expect(badge).toContainText('2 shown of 1,200');
  await expect(badge).toContainText('2 shown of 2,400');
  await expect(badge).not.toContainText(/[+-]\d+ rows/);
  await page.getByRole('tab', { name: 'Raw' }).click();
  const download = page.waitForEvent('download');
  await page.getByRole('button', { name: 'CSV', exact: true }).click();
  await download;
  expect(requests).toHaveLength(3);
  for (const req of requests.slice(1)) {
    expect(req.body).toBe(text);
    expect(req.params.get('at')).toBe('commit:7');
    expect(req.params.has('execution')).toBe(false);
  }
  expect(requests[1].params.get('reasoning')).toBe('false');
  expect(requests[1].params.get('send')).toBe('1000');
  expect(requests[2].params.get('reasoning')).toBe('demand');
  expect(requests[2].params.has('send')).toBe(false);
});

test('keyboard navigation copies exact RDF and opens an IRI at the read commit', async ({
  page,
  context,
}) => {
  await context.grantPermissions(['clipboard-read', 'clipboard-write']);
  await page.route(/\/org\/sparql\?/, (route) => reply(route));
  await open(page);
  await runQueryButton(page).click();
  const grid = resultsGrid(page);
  await grid.focus();
  await grid.press('Control+c');
  await expect.poll(() => page.evaluate(() => navigator.clipboard.readText())).toBe('"bonjour"@fr');
  await grid.press('ArrowDown');
  await grid.press('Enter');
  await expect(page).toHaveURL(/explore\?ds=org&iri=urn%3Ahere&at=commit%3A7/);
});

test('the query error follows submitted text after a draft edit', async ({ page }) => {
  const held = new Promise<Route>((resolve) => void page.route(/\/org\/sparql\?/, resolve));
  await open(page);
  await runQueryButton(page).click();
  const req = await held;
  await setEditorText(page, 'ASK {}');
  await req.fulfill({ status: 400, json: { error: 'Syntax error', line: 1, column: 3 } });
  await expect(page.locator('.error-box pre')).toContainText(text);
  await expect(page.locator('.cm-error-line')).toHaveCount(0);
  await expect(editor(page)).toContainText('ASK {}');
});

test('keyboard operator drill-down returns focus to the matching plan node', async ({ page }) => {
  await open(page);
  await runQueryButton(page).click();
  await page.getByRole('tab', { name: 'Plan', exact: true }).click();
  await page.getByRole('tab', { name: 'Flame' }).click();
  const box = page.locator('.icicle .box').first();
  await expect(box).toBeVisible();
  expect(await box.evaluate((el) => el.style.width)).toBe('100%');
  await box.press('Enter');
  await expect(page.locator('[data-node] .name').first()).toBeFocused();
});

test('a failed sign-in check stays actionable without redirecting', async ({ page }) => {
  await page.route('**/api/v1/auth/me', (route) =>
    route.fulfill({ status: 503, json: { error: 'check unavailable' } }),
  );
  await page.goto('/ui/login');
  await expect(page.getByRole('alert')).toContainText('Could not check sign-in');
  await page.unroute('**/api/v1/auth/me');
  await page.getByRole('button', { name: 'Retry sign-in check' }).click();
  await expect(page).not.toHaveURL(/\/login/);
});

test('phone settings dismiss one layer per Escape and palette commands work offline', async ({
  page,
  context,
}) => {
  await page.setViewportSize(VIEWPORTS.PHONE);
  await open(page);
  await page.getByRole('button', { name: 'Menu', exact: true }).click();
  const menu = page.getByRole('dialog', { name: 'Menu', exact: true });
  await menu.getByRole('button', { name: 'Display', exact: true }).click();
  await page.getByRole('menuitem', { name: /Languages & rendering/ }).click();
  await expect(page.getByRole('dialog', { name: 'Rendering preferences' })).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(menu).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(menu).toBeHidden();
  await context.setOffline(true);
  await openPalette(page, 'theme dark');
  await paletteOption(page, 'Theme: dark').click();
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark');
});

test('opening Ask on a phone preserves selection and only observes inserted subtrees', async ({
  page,
}) => {
  await page.setViewportSize(VIEWPORTS.PHONE);
  await open(page);
  const ask = page.getByTitle('Ask a question beside the editor (Shift+A)');
  await expect(ask).toBeVisible();
  await editor(page).focus();
  await page.keyboard.press('Control+a');
  await page.evaluate(() => {
    const query = document.body.querySelectorAll.bind(document.body);
    document.body.querySelectorAll = ((s: string) => {
      if (s === '.tabs' || s === 'table.data') document.body.dataset.rescanned = 'yes';
      return query(s);
    }) as typeof document.body.querySelectorAll;
  });
  await ask.click();
  await expect(page.getByRole('dialog', { name: 'Ask' })).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(editor(page)).toBeFocused();
  await page.keyboard.insertText('ASK {}');
  await expect(editor(page)).toHaveText('ASK {}');
  await expect(page.locator('body')).not.toHaveAttribute('data-rescanned', 'yes');
});

test('a partial selection requires confirmation and the edit can be undone', async ({ page }) => {
  await page.route(/\/org\/sparql\?/, (route) => reply(route));
  await open(page);
  await runQueryButton(page).click();
  await expect(resultsGrid(page)).toBeVisible();
  await page.evaluate(async (src) => {
    const { selection } = await import(/* @vite-ignore */ src);
    selection.set(['<urn:here>', '_:blank'], 'the graph');
  }, '/ui/src/lib/selection.svelte.ts');
  const use = page.getByRole('button', { name: 'Use in query' });
  for (const accept of [false, true]) {
    const pending = page.waitForEvent('dialog');
    const click = use.click();
    const prompt = await pending;
    expect(prompt.message()).toContain('1 selected');
    if (accept) await prompt.accept();
    else await prompt.dismiss();
    await click;
    if (!accept) await expect(editor(page)).not.toContainText('VALUES');
  }
  await expect(editor(page)).toContainText('VALUES ?x');
  await page.getByRole('button', { name: 'Undo selection edit' }).click();
  await expect(editor(page)).not.toContainText('VALUES');
  await expect(editor(page)).toContainText(text);
});

test('cancelling a comparison leaves the original ASK and its empty-result actions intact', async ({
  page,
}) => {
  let release!: (route: Route) => void;
  const pending = new Promise<Route>((resolve) => (release = resolve));
  let hold = true;
  await page.route(/\/org\/sparql\?/, (route) => {
    if (!route.request().postData()?.startsWith('ASK')) return route.fallback();
    const baseline = new URL(route.request().url()).searchParams.get('reasoning') === 'false';
    if (baseline && hold) return release(route);
    return route.fulfill({
      headers,
      json: { queryType: 'ASK', boolean: baseline, meta: { commit: 7, totalRows: 1, sentRows: 1 } },
    });
  });
  await open(page);
  await setEditorText(page, 'ASK {}');
  await runQueryButton(page).click();
  await expect(page.getByRole('tab', { name: /Table.*ASK false/ })).toBeVisible();
  const compare = page.getByTestId('compare-off-btn');
  await compare.click();
  const held = await pending;
  await page.getByRole('button', { name: /Cancel comparison/ }).click();
  await held.abort();
  await expect(page.getByRole('button', { name: 'Edit query', exact: true })).toBeVisible();
  hold = false;
  await compare.click();
  const badge = page.getByTestId('reasoning-comparison');
  await expect(badge).toContainText('ASK false');
  await expect(badge).toContainText('Off ASK true');
  await expect(badge).not.toContainText('rows');
});

test('mixed numeric sorting keeps ties stable and a clicked cell starts keyboard navigation', async ({
  page,
  context,
}) => {
  await context.grantPermissions(['clipboard-read', 'clipboard-write']);
  const datatype = 'http://www.w3.org/2001/XMLSchema#integer';
  await page.route(/\/org\/sparql\?/, (route) =>
    route.fulfill({
      headers,
      json: {
        queryType: 'SELECT',
        vars: ['x'],
        rows: ['-2', '-3', '-10', '-02'].map((value) => [
          { type: 'literal', value, datatype: value === '-3' ? undefined : datatype },
        ]),
        meta: { commit: 7, sentRows: 4, totalRows: 4 },
      },
    }),
  );
  await open(page);
  await runQueryButton(page).click();
  const grid = resultsGrid(page);
  const sort = grid.getByTitle('Sort by ?x');
  await sort.press('Enter');
  const cells = grid.getByRole('gridcell');
  await expect(cells).toContainText(['-10', '-2', '-02', '-3']);
  await sort.press('Enter');
  await expect(cells).toContainText(['-3', '-2', '-02', '-10']);
  await cells.nth(1).click();
  await expect(grid).toBeFocused();
  await page.keyboard.press('ArrowDown');
  await page.keyboard.press('Control+c');
  await expect
    .poll(() => page.evaluate(() => navigator.clipboard.readText()))
    .toBe(`"-02"^^<${datatype}>`);
});

test('a stopped zero-row preview does not diagnose a missing match or lose the draft', async ({
  page,
}) => {
  let stopped = true;
  await page.route(/\/org\/sparql\?/, (route) =>
    route.fulfill({
      headers,
      json: {
        queryType: 'SELECT',
        vars: ['x'],
        rows: [],
        meta: {
          commit: 7,
          sentRows: 0,
          totalRows: stopped ? null : 0,
          status: stopped ? 'stopped' : 'complete',
        },
      },
    }),
  );
  await open(page);
  await runQueryButton(page).click();
  await expect(page.getByText('No complete row fit in the preview.')).toBeVisible();
  await expect(page.getByText('No matches.')).toHaveCount(0);
  await expect(page.getByText('No results.')).toHaveCount(0);
  await expect(editor(page)).toHaveText(text);
  stopped = false;
  await runQueryButton(page).click();
  await expect(page.getByText('No matches.')).toBeVisible();
  await page.getByRole('button', { name: 'Edit query', exact: true }).click();
  await expect(editor(page)).toBeFocused();
});
