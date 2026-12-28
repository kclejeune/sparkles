// Keep the editor writable and intercept every execution, including the named endpoint
// the mock does not implement. A successful saved read alone cannot rule out a second POST.
import { expect, test, type Locator, type Page, type Route } from '@playwright/test';
import {
  atField,
  editor,
  editorText,
  seedQueryTab,
  selectDataset,
  setEditorText,
} from '../helpers/query';
import { openPalette, paletteOption, paletteSearch } from '../helpers/shell';

const update = 'INSERT DATA { <urn:draft> <urn:p> <urn:o> }';
const runUpdate = (page: Page) => page.getByRole('button', { name: /^Run update/ });
const params = (page: Page) => page.getByLabel('Saved query parameters');

async function workbench(page: Page, saved?: 'SELECT' | 'UPDATE') {
  const runs: string[] = [];
  await page.route(/\/org(@[a-z0-9-]+)?\/(update|sparql|queries\/named)(\?|$)/, (route) => {
    const req = route.request();
    const path = new URL(req.url()).pathname;
    runs.push(`${path} ${req.postData()}`);
    return route.fulfill({
      json: path.endsWith('/update')
        ? { inserted: runs.length, deleted: 0, operations: 1 }
        : { queryType: 'SELECT', vars: ['s'], rows: [], meta: { sentRows: 0, totalRows: 0 } },
    });
  });
  if (saved) {
    await selectDataset(page, 'org');
    await page.route('**/api/v1/datasets/org/stored-queries/named', (route) =>
      route.fulfill({
        json: {
          name: 'named',
          kind: saved,
          query:
            saved === 'SELECT'
              ? 'SELECT ?s WHERE { ?s ?p ?wanted }'
              : 'DELETE WHERE { ?s ?p ?wanted }',
          parameters: { wanted: { type: 'string' } },
          version: { version: 1 },
        },
      }),
    );
    await page.goto('/ui/query?saved=named');
    await expect(params(page)).toBeVisible({ timeout: 20_000 });
  } else {
    await seedQueryTab(page, 'org', update);
    await page.goto('/ui/query');
    await expect(runUpdate(page)).toBeVisible({ timeout: 20_000 });
  }
  return runs;
}

async function ignoredKeys(field: Locator, mod = false) {
  await field.focus();
  await field.evaluate((el, mod) => {
    const mac = /Mac|iPhone|iPad/.test(navigator.platform);
    const send = (extra: KeyboardEventInit) =>
      el.dispatchEvent(
        new KeyboardEvent('keydown', {
          key: 'Enter',
          ctrlKey: mod && !mac,
          metaKey: mod && mac,
          bubbles: true,
          cancelable: true,
          ...extra,
        }),
      );
    send({ repeat: true });
    send({ isComposing: true });
    el.addEventListener('keydown', (e) => e.preventDefault(), { capture: true, once: true });
    send({});
  }, mod);
}

test('Save, Ask and the At field cannot execute a background update', async ({ page }) => {
  const runs = await workbench(page);
  // The palette offers Save even when the Saved menu disables it for UPDATE.
  await editor(page).focus();
  await openPalette(page, '>save query');
  await paletteOption(page, 'Save query').click();
  const name = page.getByRole('dialog').getByRole('textbox', { name: 'Name' });
  await name.press('ControlOrMeta+Enter');
  await name.press('Escape');
  await expect(page.getByRole('dialog')).toHaveCount(0);
  expect(runs).toEqual([]);
  await page.getByRole('button', { name: /^Options/ }).click();
  await atField(page).press('ControlOrMeta+Enter');
  await page.getByRole('button', { name: /^Options/ }).click();
  await page.keyboard.press('Shift+A');
  const ask = page.locator('#ask-thread-input');
  await ask.press('ControlOrMeta+Enter');
  await expect(ask).toBeFocused();
  expect(runs).toEqual([]);
});

test('only an intentional palette selection runs the highlighted command', async ({ page }) => {
  const runs = await workbench(page);
  await openPalette(page, '>run query');
  const option = paletteOption(page, 'Run query');
  await expect(option).toHaveAttribute('aria-selected', 'true');
  await ignoredKeys(paletteSearch(page));
  await page.keyboard.press('ControlOrMeta+Enter');
  await expect(option).toBeVisible();
  expect(runs).toEqual([]);
  await page.keyboard.press('Enter');
  await expect(page.getByText(/1 quad inserted/)).toBeVisible();
  expect(runs).toEqual([`/org/update ${update}`]);
});

test('the editor and Run button execute once per intentional shortcut', async ({ page }) => {
  const runs = await workbench(page);
  await ignoredKeys(editor(page), true);
  await ignoredKeys(runUpdate(page), true);
  await expect(page.getByText('Run a query to see results here.')).toBeVisible();
  expect(runs).toEqual([]);
  await editor(page).press('ControlOrMeta+Enter');
  await expect(page.getByText(/1 quad inserted/)).toBeVisible();
  await runUpdate(page).press('ControlOrMeta+Enter');
  await expect(page.getByText(/2 quads inserted/)).toBeVisible();
  expect(runs).toEqual(Array(2).fill(`/org/update ${update}`));
});

test('keyboard runs respect write access and the selected revision', async ({ page }) => {
  await page
    .context()
    .addCookies([{ name: 'mock-principal', value: 'reader', domain: '127.0.0.1', path: '/' }]);
  const runs = await workbench(page);
  await expect(runUpdate(page)).toBeDisabled();
  await editor(page).press('ControlOrMeta+Enter');
  await openPalette(page, '>run query');
  await expect(paletteSearch(page)).toHaveValue('>run query');
  await expect(page.getByText(/Nothing in org matches/)).toBeVisible();
  expect(runs).toEqual([]);
  await page.context().clearCookies();
  await page.reload();
  await expect(runUpdate(page)).toBeEnabled();
  await page.getByRole('button', { name: /^Options/ }).click();
  await atField(page).fill('commit:1');
  await editor(page).press('ControlOrMeta+Enter');
  await expect(page.getByText('Updates always apply to the head')).toBeVisible();
  expect(runs).toEqual([]);
});

test('parameter Enter and Mod+Enter run only the saved read with its values', async ({ page }) => {
  const runs = await workbench(page, 'SELECT');
  await setEditorText(page, update);
  const field = params(page).getByRole('textbox');
  await field.press('ControlOrMeta+Enter');
  await expect(page.getByText('Fill in the required parameters')).toBeVisible();
  await field.fill('first');
  await ignoredKeys(field);
  await field.press('Enter');
  await expect(page.getByRole('tab', { name: /^Table/ })).toBeVisible();
  expect(runs).toEqual(['/api/v1/datasets/org/stored-queries/named/run wanted=first']);
  await field.fill('second');
  await field.press('ControlOrMeta+Enter');
  await expect
    .poll(() => runs)
    .toEqual([
      '/api/v1/datasets/org/stored-queries/named/run wanted=first',
      '/api/v1/datasets/org/stored-queries/named/run wanted=second',
    ]);
  const saved = params(page).getByRole('button', { name: 'Run saved query' });
  await expect(saved).toBeEnabled();
  await field.fill('third');
  await openPalette(page, '>run query');
  await paletteOption(page, 'Run query').click();
  await expect.poll(() => runs.length).toBe(3);
  await expect(saved).toBeEnabled();
  await editor(page).press('ControlOrMeta+Enter');
  await expect(page.getByText(/4 quads inserted/)).toBeVisible();
  expect(runs).toEqual([
    '/api/v1/datasets/org/stored-queries/named/run wanted=first',
    '/api/v1/datasets/org/stored-queries/named/run wanted=second',
    '/api/v1/datasets/org/stored-queries/named/run wanted=third',
    `/org/update ${update}`,
  ]);
});

test('a saved UPDATE never runs an unchanged or edited draft as a saved action', async ({
  page,
}) => {
  const runs = await workbench(page, 'UPDATE');
  const field = params(page).getByRole('textbox');
  await field.press('Enter');
  await expect(params(page)).toContainText('Saved updates');
  await expect(params(page).getByRole('button', { name: 'Run saved query' })).toBeDisabled();
  await expect(page.getByText('Fill in the required parameters')).toHaveCount(0);
  await field.fill('value');
  await field.press('ControlOrMeta+Enter');
  await setEditorText(page, update);
  await field.press('Enter');
  await setEditorText(page, 'SELECT * WHERE { ?s ?p ?o }');
  await field.press('ControlOrMeta+Enter');
  await openPalette(page, '>run query');
  await expect(page.getByText(/Nothing in org matches/)).toBeVisible();
  await page.keyboard.press('Escape');
  await page.getByRole('button', { name: 'History', exact: true }).click();
  const reload = page.getByTitle('Reload commits');
  await reload.click();
  await expect(reload).toBeEnabled();
  await expect(page.getByText('Run a query to see results here.')).toBeVisible();
  expect(runs).toEqual([]);
});

// Hold one response until the test has changed the workbench, then let the browser
// consume it before checking that the old action did not dispatch or replace a result.
async function holdRequest(page: Page, url: RegExp) {
  let capture!: (route: Route) => void;
  const pending = new Promise<Route>((resolve) => (capture = resolve));
  await page.route(url, capture, { times: 1 });
  return {
    pending,
    async release(fail = false) {
      const route = await pending;
      const finished = page.waitForEvent('requestfinished', (r) => r === route.request());
      if (fail) await route.fulfill({ status: 422, json: { error: 'Formatting refused' } });
      else await route.fallback();
      await finished;
      await page.evaluate(
        () =>
          new Promise<void>((done) =>
            requestAnimationFrame(() => requestAnimationFrame(() => done())),
          ),
      );
    },
  };
}

const read = 'SELECT ?s WHERE { ?s ?p ?o }';
const runButton = (page: Page) => page.getByRole('button', { name: /^Run\b/ });

for (const action of ['button', 'shortcut', 'shortcut after interrupting a read'] as const) {
  test(`delayed Explain yields to an explicit Run by ${action}`, async ({ page }) => {
    const runs = await workbench(page);
    await setEditorText(page, read);
    const table = page.getByRole('tab', { name: /^Table/ });
    let interrupted: Route | undefined;
    if (action === 'shortcut after interrupting a read') {
      await page.getByRole('button', { name: 'History', exact: true }).click();
      await runButton(page).click();
      await expect(table).toBeVisible();
      await expect(runButton(page)).toBeEnabled();
      const second = await holdRequest(page, /\/org\/sparql(\?|$)/);
      await runButton(page).click();
      interrupted = await second.pending;
      await expect(table).toBeVisible();
    }
    const explain = await holdRequest(page, /\/api\/v1\/datasets\/org\/sparql\/plan(\?|$)/);
    await page.getByRole('button', { name: 'Explain', exact: true }).click();
    const heldExplain = await explain.pending;
    const cancelled = page.waitForEvent('requestfailed', (r) => r === heldExplain.request());
    if (interrupted) {
      await interrupted.abort();
      await expect(page.getByRole('button', { name: 'Cancel', exact: true })).toBeHidden();
      await expect(runButton(page)).toBeEnabled();
    }
    const edited = read + ' LIMIT 1';
    await setEditorText(page, edited);
    const query = await holdRequest(page, /\/org\/sparql(\?|$)/);
    if (action === 'button') {
      await expect(runButton(page)).toBeEnabled();
      await runButton(page).click();
    } else await editor(page).press('ControlOrMeta+Enter');
    await expect(page.getByRole('button', { name: 'Cancel', exact: true })).toBeVisible();
    await query.pending;
    await editor(page).press('ControlOrMeta+Enter');
    await query.release();
    await expect(table).toHaveAttribute('aria-selected', 'true');
    await heldExplain.fallback();
    await cancelled;
    await expect(table).toHaveAttribute('aria-selected', 'true');
    expect(runs).toEqual([
      ...(interrupted ? [`/org/sparql ${read}`] : []),
      `/org/sparql ${edited}`,
    ]);
  });
}

async function formattingWorkbench(page: Page) {
  await page.addInitScript(() => localStorage.setItem('sparkles.formatOnRun', 'true'));
  const runs = await workbench(page);
  const format = await holdRequest(page, /\/api\/v1\/tools\/format$/);
  return { runs, format };
}

for (const action of ['History', 'Run'] as const) {
  test(`delayed formatting for ${action} cannot submit an edited UPDATE`, async ({ page }) => {
    const { runs, format } = await formattingWorkbench(page);
    await setEditorText(page, read);
    if (action === 'History') {
      await page.getByRole('button', { name: 'History', exact: true }).click();
      await page.getByTitle('Reload commits').click();
    } else await runButton(page).click();
    await format.pending;
    await setEditorText(page, update);
    await format.release(action === 'Run');
    await expect(runUpdate(page)).toBeEnabled();
    expect(runs).toEqual([]);
    await runUpdate(page).click();
    await expect(page.getByText(/1 quad inserted/)).toBeVisible();
    expect(runs).toEqual([`/org/update ${update}\n`]);
  });
}

test('delayed formatting cannot rewrite a different tab with identical text or send the original update', async ({
  page,
}) => {
  const { runs, format } = await formattingWorkbench(page);
  await runUpdate(page).click();
  await format.pending;
  await page.getByRole('button', { name: 'New query tab' }).click();
  await setEditorText(page, update);
  await format.release();
  expect(await editorText(page)).toBe(update);
  expect(runs).toEqual([]);
});

test('delayed formatting drops an update after the target branch changes', async ({ page }) => {
  const { runs, format } = await formattingWorkbench(page);
  await runUpdate(page).click();
  await format.pending;
  await page.getByRole('button', { name: /^Options/ }).click();
  await page.getByRole('combobox', { name: 'Branch', exact: true }).selectOption('scratch-s2');
  await format.release();
  expect(runs).toEqual([]);
});

test('delayed formatting cannot turn a historical update into a head write', async ({ page }) => {
  const { runs, format } = await formattingWorkbench(page);
  const options = page.getByRole('button', { name: /^Options/ });
  await options.click();
  await atField(page).fill('commit:1');
  await editor(page).press('ControlOrMeta+Enter');
  await format.pending;
  await atField(page).fill('');
  await format.release();
  expect(runs).toEqual([]);
});

test('delayed formatting keeps a single update pending across duplicate shortcuts', async ({
  page,
}) => {
  const { runs, format } = await formattingWorkbench(page);
  await editor(page).press('ControlOrMeta+Enter');
  await format.pending;
  await editor(page).press('ControlOrMeta+Enter');
  await expect(runUpdate(page)).toBeDisabled();
  expect(runs).toEqual([]);
  await format.release();
  await expect(page.getByText(/1 quad inserted/)).toBeVisible();
  expect(runs).toEqual([`/org/update ${update}\n`]);
});

test('delayed prefix loading drops an update if the draft changes after formatting', async ({
  page,
}) => {
  // Several components may request prefixes at startup. Hold them all so Run
  // has to request its own map after formatting.
  const prefixes = /\/api\/v1\/datasets\/org\/settings\/prefixes$/;
  const startup: Route[] = [];
  await page.route(prefixes, (route) => {
    startup.push(route);
  });
  const { runs, format } = await formattingWorkbench(page);
  await runUpdate(page).click();
  await format.pending;
  await page.unroute(prefixes);
  const lookup = await holdRequest(page, prefixes);
  await format.release();
  await lookup.pending;
  await setEditorText(page, 'DELETE WHERE { ?s ?p ?o }');
  await lookup.release();
  await Promise.all(startup.map((route) => route.continue()));
  expect(runs).toEqual([]);
});

test('a delayed formatter refusal still runs the explicitly requested unchanged draft once', async ({
  page,
}) => {
  const { runs, format } = await formattingWorkbench(page);
  await runUpdate(page).click();
  await format.release(true);
  await expect(page.getByText(/1 quad inserted/)).toBeVisible();
  expect(runs).toEqual([`/org/update ${update}`]);
});

test('a saved query error identifies the submitted version and text without its bindings', async ({
  page,
}) => {
  await workbench(page, 'SELECT');
  await page.route('**/api/v1/datasets/org/stored-queries/named/run?**', (route) =>
    route.fulfill({ status: 400, json: { error: 'Invalid expression', line: 1, column: 8 } }),
  );
  await setEditorText(page, update);
  await params(page).getByRole('textbox').fill('private-value');
  await params(page).getByRole('button', { name: 'Run saved query' }).click();
  const error = page.locator('.error-box');
  await expect(error).toContainText('named (version 1)');
  await expect(error.locator('pre')).toHaveText('SELECT ?s WHERE { ?s ?p ?wanted }');
  await expect(error).not.toContainText('private-value');
  await expect(error.getByText('Show in editor')).toHaveCount(0);
  await expect(editor(page)).toHaveText(update);
});
