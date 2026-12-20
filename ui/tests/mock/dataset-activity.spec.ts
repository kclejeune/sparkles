import { expect, test } from '@playwright/test';
import { openPalette, paletteOption, visitPage } from '../helpers/shell';
import { openExplore, openEmbeddingMap } from '../helpers/explore';
import { selectDataset, setEditorText } from '../helpers/query';
test.setTimeout(45000);
test.use({ actionTimeout: 12000 });
test('running queries use the execution registration, including duplicate IDs', async ({
  page,
}) => {
  const ids = ['a', 'b'];
  await page.route('**/$/running**', (route) => {
    const url = new URL(route.request().url());
    if (route.request().method() === 'DELETE') {
      expect(url.pathname).toBe('/$/running/same');
      expect(url.searchParams.get('registration')).toBe('b');
      ids.pop();
      return route.fulfill({ status: 202, json: {} });
    }
    expect(url.searchParams.get('dataset')).toBe('uni');
    return route.fulfill({
      json: ids.map((registration) => ({
        registration,
        id: 'same',
        branch: 'main',
        elapsedMs: 42,
        principal: registration,
        state: 'running',
      })),
    });
  });
  await visitPage(page, '/ui/datasets/uni');
  await page.getByRole('button', { name: 'Running queries' }).click();
  const cancel = page.getByRole('button', { name: 'Cancel query', exact: true });
  await expect(cancel).toHaveCount(2);
  page.once('dialog', (d) => d.accept());
  await cancel.last().click();
  await expect(cancel).toHaveCount(1);
});
test('views inspect definitions and consume WebSocket snapshot and diff frames', async ({
  page,
}) => {
  const view = {
    name: 'people',
    state: 'current',
    definition: { query: 'SELECT ?x WHERE { ?x a <urn:Person> }' },
  };
  await page.route('**/$/views/uni**', (r) =>
    r.fulfill({ json: r.request().url().endsWith('/people') ? view : { views: [view] } }),
  );
  await page.routeWebSocket('**/uni/live/ws', (ws) =>
    ws.onMessage((message) => {
      expect(JSON.parse(String(message)).query).toBe(view.definition.query);
      const row = { values: [{ type: 'uri', value: 'urn:alice' }] };
      ws.send(
        JSON.stringify({
          id: 'preview',
          event: 'snapshot',
          data: { commit: 1, vars: ['x'], rows: [row], more: false },
        }),
      );
      ws.send(
        JSON.stringify({
          id: 'preview',
          event: 'diff',
          data: {
            from: 1,
            commit: 2,
            removed: [row],
            added: [{ values: [{ type: 'uri', value: 'urn:bob' }] }],
          },
        }),
      );
    }),
  );
  await visitPage(page, '/ui/datasets/uni');
  await page.getByRole('button', { name: 'Views', exact: true }).click();
  await page.getByRole('button', { name: 'people', exact: true }).click();
  await expect(page.getByLabel('Live query on main')).toHaveValue(view.definition.query);
  await page.getByRole('button', { name: 'Start live results' }).click();
  await expect(page.getByText('Live at commit 2', { exact: false })).toBeVisible();
  await expect(page.getByText('<urn:bob>', { exact: true })).toBeVisible();
  await page.getByRole('button', { name: 'Stop live results' }).click();
  await expect(page.getByText('<urn:bob>', { exact: true })).toHaveCount(0);
});
test('job retry sends an idempotency key and delivery retries never discard', async ({ page }) => {
  const job = {
    id: 'job-1',
    state: 'failed',
    definition: 'analysis',
    kind: 'analysis',
    attempts: 1,
  };
  const delivery = {
    id: 'event-1',
    run: job.id,
    destination: 'report',
    eventType: 'updated',
    state: 'paused',
    attempts: 1,
  };
  let retried = false,
    delivered = false;
  await page.route('**/$/jobs/uni**', (r) => {
    const req = r.request(),
      path = new URL(req.url()).pathname;
    if (path.endsWith('/retry')) {
      expect(req.postDataJSON().idempotencyKey).toBeTruthy();
      retried = true;
    }
    if (path.endsWith('/event-1')) {
      expect(req.postDataJSON()).toEqual({ discard: false });
      delivered = true;
    }
    return r.fulfill({
      json: path.endsWith('/deliveries')
        ? [delivery]
        : path.endsWith('/job-1')
          ? job
          : { runs: [job] },
    });
  });
  await visitPage(page, '/ui/datasets/uni');
  await page.getByRole('button', { name: 'Jobs', exact: true }).click();
  page.on('dialog', (d) => d.accept());
  await page.getByRole('button', { name: 'Retry job' }).click();
  await expect.poll(() => retried).toBe(true);
  await page.getByRole('button', { name: 'Deliveries', exact: true }).click();
  await page.getByText(/updated → report/).click();
  await page.getByRole('button', { name: 'Retry delivery' }).click();
  await expect.poll(() => delivered).toBe(true);
});
test('Explore advertises real canvas shortcuts and opens facets from the keyboard', async ({
  page,
}) => {
  await openExplore(page, 'world', 'http://example.org/world/amira-haddad', { minNodes: 1 });
  await page.getByRole('tab', { name: 'Graph', exact: true }).focus();
  await openPalette(page, '>');
  for (const [title, key] of [
    ['Toggle graph map', 'M'],
    ['Show or hide graph filters', 'G'],
    ['Show or hide facets', 'F'],
    ['Find paths', 'P'],
    ['Show or hide graph history', 'H'],
    ['Show or hide graph lenses', 'L'],
  ]) {
    await expect(paletteOption(page, title).locator('kbd')).toHaveText(['Shift', key]);
  }
  await page.keyboard.press('Escape');
  await page.keyboard.press('Escape');
  await page.keyboard.press('Shift+F');
  await expect(page.getByRole('complementary', { name: 'Facets' })).toBeVisible();
});
test('Similar hands slash to its active search field', async ({ page }) => {
  await selectDataset(page, 'uni');
  await visitPage(page, '/ui/similar?ds=uni');
  await expect(page.locator('[data-similar-search]').first()).toBeVisible();
  await page.keyboard.press('/');
  await expect(page.locator('[data-similar-search]').first()).toBeFocused();
});

test('inference settings submit a schema graph and bounded import choices', async ({ page }) => {
  let enabled = false;
  await page.route('**/$/rdfs/uni', (route) => {
    if (route.request().method() === 'PUT') {
      expect(route.request().postDataJSON()).toEqual({ graph: 'default' });
      enabled = true;
    }
    return route.fulfill({
      json: enabled
        ? {
            enabled,
            source: 'graph',
            graph: 'default',
            schema: { skipped: 2 },
            warnings: ['Two terms omitted'],
          }
        : { enabled },
    });
  });
  await visitPage(page, '/ui/datasets/uni');
  await page.getByText(/RDFS on read · off/).click();
  await page.getByRole('combobox', { name: 'Schema source', exact: true }).selectOption('graph');
  await page.getByRole('button', { name: 'Save RDFS setting' }).click();
  await expect(page.getByText('Two terms omitted')).toBeVisible();
  await page.getByText('Input graphs and imports', { exact: true }).click();
  await page.getByLabel('Configure inputs for this run').check();
  await page.getByRole('combobox', { name: 'Imports', exact: true }).selectOption('none');
  const mapping = page.getByLabel('Location mappings', { exact: true });
  const run = page.getByRole('button', { name: 'Materialize inferences' });
  await mapping.fill('{');
  await expect(run).toBeDisabled();
  await mapping.fill('[]');
  const sent = page.waitForRequest(
    (r) => r.method() === 'POST' && r.url().endsWith('/$/reason/uni'),
  );
  await run.click();
  expect((await sent).postDataJSON()).toMatchObject({
    imports: 'none',
    locationMapping: [],
    dataGraphs: ['default'],
    ontologyGraphs: [],
  });
});

test('the Live action follows the current editor and closes its subscription', async ({ page }) => {
  await selectDataset(page, 'uni');
  const text = 'ASK { ?s ?p ?o }';
  let closed = false;
  await page.routeWebSocket('**/uni/live/ws', (ws) => {
    ws.onClose(() => {
      closed = true;
    });
    ws.onMessage((message) => {
      expect(JSON.parse(String(message)).query.trim()).toBe(text);
      ws.send(
        JSON.stringify({ id: 'preview', event: 'snapshot', data: { commit: 8, value: true } }),
      );
    });
  });
  await visitPage(page, '/ui/query');
  await setEditorText(page, text);
  await page.getByRole('button', { name: 'Live', exact: true }).click();
  const dialog = page.getByRole('dialog', { name: 'Live results on main' });
  await expect(dialog).toContainText('Live at commit 8 · true');
  await page.keyboard.press('Escape');
  await expect.poll(() => closed).toBe(true);
});

test('the embedding palette shows the active selection keys and slash opens points search', async ({
  page,
}) => {
  await openEmbeddingMap(page, 'foaf', 'embedding');
  await expect(page.getByTestId('facts')).toContainText('57 entities');
  const pan = page.getByRole('radio', { name: 'Pan' });
  await pan.focus();
  await openPalette(page, '>');
  for (const [name, key] of [
    ['Toggle lasso selection', 'L'],
    ['Toggle box selection', 'B'],
  ]) {
    await expect(paletteOption(page, name).locator('kbd')).toHaveText(key);
  }
  await page.keyboard.press('Escape');
  await page.keyboard.press('Escape');
  await pan.focus();
  await page.keyboard.press('l');
  await expect(page.getByRole('radio', { name: 'Lasso' })).toHaveAttribute('aria-checked', 'true');
  await page.keyboard.press('b');
  await expect(page.getByRole('radio', { name: 'Box' })).toHaveAttribute('aria-checked', 'true');
  await page.keyboard.press('/');
  await expect(page.getByRole('searchbox', { name: 'Search points' })).toBeFocused();
});

test('Explore changes the map and facets to the selected branch', async ({ page, request }) => {
  const errors: Error[] = [];
  page.on('pageerror', (e) => errors.push(e));
  const created = await request.post('/$/branches/world', { data: { name: 'explore-test' } });
  expect(created.status()).toBe(201);
  await openExplore(page, 'world', 'http://example.org/world/amira-haddad', { minNodes: 1 });
  const selector = page
    .getByRole('combobox', { name: 'Branch', exact: true })
    .filter({ has: page.getByRole('option', { name: 'explore-test' }) })
    .first();
  await selector.selectOption('explore-test');
  await expect(page).toHaveURL(/branch=explore-test/);
  await page.getByRole('tab', { name: 'Graph', exact: true }).focus();
  await expect(page.getByText(/\d+ nodes, \d+ edges/)).toBeVisible();
  const facets = page.waitForRequest((r) => r.url().includes('/graph/world/facets'));
  await page.keyboard.press('Shift+F');
  expect(new URL((await facets).url()).searchParams.get('branch')).toBe('explore-test');
  await page.keyboard.press('Shift+M');
  await expect(page.locator('.arcmap')).toBeVisible();
  expect(errors).toEqual([]);
});
