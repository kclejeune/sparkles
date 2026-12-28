// The embedding map (docs/specs/U11-linked-views.md, Phase 3) against the mock's
// projection route (mock/projection.mjs). `foaf`'s index `embedding` is a real PCA of its
// 8-dimensional vectors, computed in the request, and `world`'s index `shipments` is 6,000
// invented shipments computed as a task. The tests run A7 (a lasso becomes a VALUES block),
// Open as graph, the task and its legend, staleness, the states without an index and
// without access, and the page at 390 px.

import { devices, expect as baseExpect, test, type Page } from '@playwright/test';
import { expectNoSidewaysScroll } from '../phone';
import { openEmbeddingMap as openMap } from '../helpers/explore';
import { editorLineText as editorText } from '../helpers/query';

test.describe.configure({ timeout: 90_000 });
test.use({ actionTimeout: 15_000 });

const expect = baseExpect.configure({ timeout: 15_000 });

type Pt = { entity: string; x: number; y: number };

/** viewport = a × point + b, as the map reports it once drawn. */
async function transform(page: Page) {
  const map = page.locator('.emap');
  await expect(map).toHaveAttribute('data-transform', /,/);
  const [ax, bx, ay, by] = (await map.getAttribute('data-transform'))!.split(',').map(Number);
  const box = (await map.boundingBox())!;
  return (p: { x: number; y: number }) => ({
    x: box.x + ax * p.x + bx,
    y: box.y + ay * p.y + by,
  });
}

async function projectionPoints(page: Page, ds: string, index: string): Promise<Pt[]> {
  const r = await page.request.get(`/api/v1/datasets/${ds}/indexes/vector/${index}/projection`);
  expect(r.ok()).toBe(true);
  return (await r.json()).points;
}

test('A7. A lasso selects the points it holds, and Use in query writes them as a VALUES block', async ({
  page,
}) => {
  await openMap(page, 'foaf', 'embedding');
  await expect(page.getByTestId('facts')).toContainText('57 entities from 58 vectors of 8');
  await expect(page.getByTestId('facts')).toContainText('of the variance');
  const points = await projectionPoints(page, 'foaf', 'embedding');
  expect(points).toHaveLength(57);
  // let the camera settle before reading the transform
  await page.waitForTimeout(400);
  const toView = await transform(page);
  const view = points.map((p) => ({ ...p, v: toView(p) }));
  const box = (await page.locator('.emap').boundingBox())!;
  // a lasso around the left half of the map
  const mid = box.x + box.width / 2;
  const want = view.filter((p) => p.v.x < mid).map((p) => `<${p.entity}>`);
  expect(want.length).toBeGreaterThan(3);
  expect(want.length).toBeLessThan(points.length);
  await page.getByRole('radio', { name: 'Lasso' }).click();
  const path = [
    { x: box.x + 2, y: box.y + 2 },
    { x: mid, y: box.y + 2 },
    { x: mid, y: box.y + box.height / 2 },
    { x: mid, y: box.y + box.height - 2 },
    { x: box.x + 2, y: box.y + box.height - 2 },
  ];
  await page.mouse.move(path[0].x, path[0].y);
  await page.mouse.down();
  for (const p of path.slice(1)) await page.mouse.move(p.x, p.y, { steps: 4 });
  await page.mouse.up();
  const bar = page.getByRole('region', { name: 'Selection' });
  await expect(bar).toContainText(`${want.length} selected by the embedding map`);
  await expect(page.locator('.emap')).toHaveAttribute('data-selected', String(want.length));
  // the selection bar moved the map down
  box.y = (await page.locator('.emap').boundingBox())!.y;
  // Shift adds with a box around the whole map
  await page.getByRole('radio', { name: 'Box' }).click();
  await page.keyboard.down('Shift');
  await page.mouse.move(box.x + 2, box.y + 2);
  await page.mouse.down();
  await page.mouse.move(box.x + box.width - 2, box.y + box.height - 2, { steps: 4 });
  await page.mouse.up();
  await page.keyboard.up('Shift');
  await expect(bar).toContainText('57 selected by the embedding map');
  // Alt takes the left half out again
  await page.keyboard.down('Alt');
  await page.mouse.move(box.x + 2, box.y + 2);
  await page.mouse.down();
  await page.mouse.move(mid, box.y + box.height - 2, { steps: 4 });
  await page.mouse.up();
  await page.keyboard.up('Alt');
  const right = view.filter((p) => p.v.x >= mid).map((p) => `<${p.entity}>`);
  await expect(bar).toContainText(`${right.length} selected by the embedding map`);
  await bar.getByRole('button', { name: 'Use in query' }).click();
  await expect(page).toHaveURL(/\/ui\/query/);
  await expect(page.locator('.cm-content')).toContainText('VALUES ?entity {');
  const text = await editorText(page);
  for (const iri of right) expect(text).toContain(iri);
  for (const iri of want) expect(text).not.toContain(iri);
});

test('In a sampled view a lasso selects the whole region, and a late answer cannot undo a newer selection', async ({
  page,
}) => {
  // the map draws 20 of foaf's 57 entities, and region answers come late
  await page.route('**/api/v1/datasets/foaf/indexes/vector/embedding/projection*', async (r) => {
    const u = new URL(r.request().url());
    if (r.request().method() !== 'GET') return r.continue();
    if (u.searchParams.has('bbox')) {
      await new Promise((ok) => setTimeout(ok, 1500));
      return r.continue();
    }
    u.searchParams.set('limit', '20');
    return r.continue({ url: u.toString() });
  });
  await openMap(page, 'foaf', 'embedding');
  await expect(page.locator('.emap')).toHaveAttribute('data-points', '20');
  await expect(page.getByTestId('facts')).toContainText('showing 20 of 57');
  const drag = async () => {
    const b = (await page.locator('.emap').boundingBox())!;
    await page.mouse.move(b.x + 2, b.y + 2);
    await page.mouse.down();
    await page.mouse.move(b.x + b.width - 2, b.y + b.height - 2, { steps: 4 });
    await page.mouse.up();
  };
  await page.getByRole('radio', { name: 'Box' }).click();
  await drag();
  const bar = page.getByRole('region', { name: 'Selection' });
  // the drawn points at once, then every entity of the region
  await expect(bar).toContainText('20 selected by the embedding map');
  await expect(page.getByText(/Checking full region/)).toContainText('20 of 57 drawn');
  await expect(bar.getByText('Use in query')).toHaveCount(0);
  await expect(bar).toContainText('57 selected by the embedding map');
  await expect(page.getByText(/Query will include 57 IRIs/)).toContainText('0 omitted');
  // a selection cleared while the region's answer is on its way stays cleared
  await drag();
  await expect(bar).toContainText('20 selected by the embedding map');
  await bar.getByRole('button', { name: 'Clear' }).click();
  await expect(bar).toHaveCount(0);
  await page.waitForTimeout(2000);
  await expect(bar).toHaveCount(0);
});

test('Open as graph draws the selected entities in Explore', async ({ page }) => {
  await openMap(page, 'foaf', 'embedding');
  const box = (await page.locator('.emap').boundingBox())!;
  await page.getByRole('radio', { name: 'Box' }).click();
  await page.mouse.move(box.x + 2, box.y + 2);
  await page.mouse.down();
  await page.mouse.move(box.x + box.width - 2, box.y + box.height - 2, { steps: 4 });
  await page.mouse.up();
  const bar = page.getByRole('region', { name: 'Selection' });
  await expect(bar).toContainText('57 selected');
  await bar.getByRole('button', { name: 'Open as graph' }).click();
  await expect(page).toHaveURL(/\/ui\/explore/);
  await expect(page.getByText(/\d+ nodes, \d+ edges/)).toBeVisible();
  await expect(page.getByText('Drew 57 entities')).toBeVisible();
});

test('A large projection runs as a task with progress, then colours by class with a legend and lists the points in view', async ({
  page,
}) => {
  await page.goto('/ui/similar/map?ds=world&index=shipments');
  await expect(page.getByTestId('progress')).toBeVisible();
  await expect(page.getByTestId('progress')).toContainText('Projecting shipments');
  const map = page.locator('.emap[data-ready="true"]');
  await expect(map).toBeVisible();
  await expect(map).toHaveAttribute('data-points', '6000');
  await expect(page.getByTestId('progress')).toHaveCount(0);
  await expect(page.getByTestId('facts')).toContainText('6,000 entities');
  const legend = page.getByRole('complementary', { name: 'Legend' });
  await expect(legend).toContainText('Colour by class');
  await expect(legend.locator('li')).toHaveCount(8);
  await expect(legend).toContainText('ElectronicsCargo');
  await page.getByRole('button', { name: 'List' }).click();
  const list = page.getByRole('region', { name: 'Points in view' });
  await expect(list.locator('tbody tr')).toHaveCount(200);
  // a checkbox in the list selects too
  await list.locator('tbody tr').first().getByRole('checkbox').check();
  await expect(page.getByRole('region', { name: 'Selection' })).toContainText(
    '1 selected by the embedding map',
  );
  await page.getByRole('heading', { name: 'Embedding map' }).click();
  await page.keyboard.press('Escape');
  await expect(page.getByRole('region', { name: 'Selection' })).toHaveCount(0);
});

test('Cancel stops a projection task', async ({ page }) => {
  await page.goto('/ui/similar/map?ds=world&index=shipments&method=neighbours');
  const progress = page.getByTestId('progress');
  await expect(progress).toBeVisible();
  await progress.getByRole('button', { name: 'Cancel' }).click();
  await expect(progress).toHaveCount(0);
  await expect(page.locator('.emap')).toHaveCount(0);
});

test('A change to the data marks the projection stale, and Recompute builds it again', async ({
  page,
}) => {
  await openMap(page, 'foaf', 'embedding');
  const triple =
    '<http://example.org/resource/zz-stale> <http://www.w3.org/2000/01/rdf-schema#label> "stale"';
  const write = (u: string) =>
    page.request.post('/foaf/update', {
      headers: { 'Content-Type': 'application/sparql-update' },
      data: u,
    });
  expect((await write(`INSERT DATA { ${triple} }`)).ok()).toBe(true);
  try {
    await page.reload();
    await expect(page.getByTestId('stale')).toBeVisible();
    await page.getByRole('button', { name: 'Recompute' }).click();
    await expect(page.getByTestId('stale')).toHaveCount(0);
  } finally {
    expect((await write(`DELETE DATA { ${triple} }`)).ok()).toBe(true);
  }
});

test('A dataset without a vector index links to the dataset page', async ({ page }) => {
  await page.goto('/ui/similar/map?ds=scratch');
  const empty = page.locator('[data-state="no-index"]');
  await expect(empty).toContainText('This dataset has no vector index to map');
  await expect(
    empty.getByRole('link', { name: 'Create one on the dataset page.' }),
  ).toHaveAttribute('href', /\/ui\/datasets\/scratch/);
});

/** The listing that a caller whose access covers part of `foaf` gets. */
async function limitedListing(page: Page, names: string[]) {
  await page.route('**/api/v1/datasets/foaf/indexes/vector-projections', (r) =>
    r.fulfill({
      json: {
        limited: true,
        indexes: names.map((name) => ({
          name,
          predicate: 'http://example.org/ontology/embedding',
          dimension: 8,
          metric: 'cosine',
          methods: ['pca'],
        })),
      },
    }),
  );
  // the status counts every vector, so the server refuses it to this caller
  await page.route('**/api/v1/datasets/foaf/indexes/vector', (r) =>
    r.fulfill({
      status: 403,
      json: { error: '/api/v1/datasets/foaf/indexes/vector covers every graph of /foaf' },
    }),
  );
}

test('A caller limited to some graphs picks an index and gets a map of what it reads', async ({
  page,
}) => {
  await limitedListing(page, ['embedding']);
  // the link asks for the layout that this caller may not have
  await page.goto('/ui/similar/map?ds=foaf&method=neighbours');
  await expect(page.getByTestId('partial')).toContainText('only the vectors you can read');
  await expect(page.getByLabel('Index', { exact: true })).toHaveValue('embedding');
  await expect(page.getByLabel('Layout').locator('option')).toHaveText(['PCA']);
  await expect(page.getByTestId('facts')).toContainText('57 entities');
  // Explore links to the map as well
  await page.goto(
    `/ui/explore?ds=foaf&iri=${encodeURIComponent('http://example.org/resource/Frances_Allen')}`,
  );
  await expect(page.getByRole('link', { name: 'Embedding map' })).toHaveAttribute(
    'href',
    /\/ui\/similar\/map\?ds=foaf&index=embedding/,
  );
});

test('A caller limited to some graphs that hold no vector is told so', async ({ page }) => {
  await limitedListing(page, []);
  await page.goto('/ui/similar/map?ds=foaf');
  await expect(page.locator('[data-state="no-index"]')).toContainText(
    'no vector index with vectors you can read',
  );
});

test('The layouts on offer are those of the index', async ({ page }) => {
  const index = (name: string, methods: string[]) => ({
    name,
    predicate: `http://example.org/ontology/${name}`,
    dimension: 8,
    metric: 'cosine',
    methods,
  });
  await page.route('**/api/v1/datasets/foaf/indexes/vector-projections', (r) =>
    r.fulfill({
      json: {
        limited: false,
        indexes: [index('embedding', ['pca', 'neighbours']), index('flat', ['pca'])],
      },
    }),
  );
  // `flat` has no graph, so only a PCA of it can be asked for
  const asked: (string | null)[] = [];
  await page.route('**/api/v1/datasets/foaf/indexes/vector/flat/projection*', async (r) => {
    asked.push(new URL(r.request().url()).searchParams.get('method'));
    await r.fulfill({ status: 500, json: { error: 'not drawn in this test' } });
  });
  await page.goto('/ui/similar/map?ds=foaf&index=embedding');
  const layout = page.getByLabel('Layout');
  await expect(layout.locator('option')).toHaveText(['PCA', 'Neighbours']);
  await layout.selectOption('neighbours');
  await expect(page).toHaveURL(/method=neighbours/);
  await page.getByLabel('Index', { exact: true }).selectOption('flat');
  await expect(layout.locator('option')).toHaveText(['PCA']);
  await expect(layout).toHaveValue('pca');
  await expect(page).toHaveURL(/index=flat/);
  await expect(page).not.toHaveURL(/method=/);
  await expect.poll(() => asked.length).toBeGreaterThan(0);
  expect(new Set(asked)).toEqual(new Set(['pca']));
  // the choice is back with an index that has it
  await page.getByLabel('Index', { exact: true }).selectOption('embedding');
  await expect(layout.locator('option')).toHaveText(['PCA', 'Neighbours']);
});

test('A link to a layout that the index lacks asks for the PCA alone', async ({ page }) => {
  // the page knows the layouts of `flat` only once the late listing is there
  let answer = () => {};
  const held = new Promise<void>((ok) => (answer = ok));
  await page.route('**/api/v1/datasets/foaf/indexes/vector-projections', async (r) => {
    await held;
    await r.fulfill({
      json: {
        limited: false,
        indexes: [
          {
            name: 'flat',
            predicate: 'http://example.org/ontology/flat',
            dimension: 8,
            metric: 'cosine',
            methods: ['pca'],
          },
        ],
      },
    });
  });
  const asked: string[] = [];
  await page.route('**/api/v1/datasets/foaf/indexes/vector/flat/projection*', async (r) => {
    const q = r.request();
    asked.push(`${q.method()} ${new URL(q.url()).searchParams.get('method')}`);
    await (q.method() === 'GET'
      ? r.fulfill({ status: 404, json: { error: 'no projection yet' } })
      : r.fulfill({ status: 500, json: { error: 'not computed in this test' } }));
  });
  const listing = page.waitForRequest('**/api/v1/datasets/foaf/indexes/vector-projections');
  await page.goto('/ui/similar/map?ds=foaf&index=flat&method=neighbours');
  await listing;
  // long enough for a request that did not wait
  await page.waitForTimeout(500);
  expect(asked).toEqual([]);
  answer();
  await expect(page.getByLabel('Layout')).toHaveValue('pca');
  await expect(page.getByText('not computed in this test')).toBeVisible();
  expect(asked).toEqual(['GET pca', 'POST pca']);
  await expect(page).not.toHaveURL(/method=/);
});

test('An index without a graph is listed with the PCA alone', async ({ page }) => {
  const at = '/api/v1/datasets/foaf/indexes/vector/embedding';
  const before = await (
    await page.request.get('/api/v1/datasets/foaf/indexes/vector-projections')
  ).json();
  expect(before.indexes[0].methods).toEqual(['pca', 'neighbours']);
  const { predicate, dimension, metric } = before.indexes[0];
  const put = (hnsw: unknown) =>
    page.request.put(at, { data: { predicate, dimension, metric, hnsw } });
  expect((await put(false)).ok()).toBe(true);
  const after = await (
    await page.request.get('/api/v1/datasets/foaf/indexes/vector-projections')
  ).json();
  expect(after.indexes[0].methods).toEqual(['pca']);
  expect((await put({ m: 16 })).ok()).toBe(true);
});

test("Explore links to the map of the open branch, with that branch's index", async ({ page }) => {
  // the server takes the branch as a parameter, and not in the dataset's name
  const listing = '/api/v1/datasets/foaf/indexes/vector-projections';
  expect((await page.request.get(`${listing}?branch=dev`)).ok()).toBe(true);
  expect((await page.request.get(`${listing}%40dev`)).status()).toBe(404);
  // the branch's readable indexes are not those of main
  const asked: string[] = [];
  await page.route(/\/api\/v1\/datasets\/[^/]+\/indexes\/vector-projections/, (r) => {
    const u = new URL(r.request().url());
    asked.push(u.pathname + u.search);
    const branch = u.searchParams.get('branch') === 'dev';
    return r.fulfill({
      json: {
        limited: false,
        indexes: [
          {
            name: branch ? 'only-dev' : 'only-main',
            predicate: 'http://example.org/ontology/embedding',
            dimension: 8,
            metric: 'cosine',
            methods: ['pca'],
          },
        ],
      },
    });
  });
  const iri = encodeURIComponent('http://example.org/resource/Frances_Allen');
  const link = page.getByRole('link', { name: 'Embedding map' });
  await page.goto(`/ui/explore?ds=foaf&branch=dev&iri=${iri}`);
  await expect(link).toHaveAttribute(
    'href',
    /\/ui\/similar\/map\?ds=foaf&branch=dev&index=only-dev$/,
  );
  expect(new Set(asked)).toEqual(new Set([`${listing}?branch=dev`]));
  asked.length = 0;
  await page.goto(`/ui/explore?ds=foaf&iri=${iri}`);
  await expect(link).toHaveAttribute('href', /\/ui\/similar\/map\?ds=foaf&index=only-main$/);
  expect(new Set(asked)).toEqual(new Set([listing]));
});

test('Shift+M colours the points by Leiden communities, and the address keeps it', async ({
  page,
}) => {
  await openMap(page, 'foaf', 'embedding');
  await expect(page.getByTestId('facts')).toContainText('57 entities');
  await page.keyboard.press('Shift+M');
  await expect(page.getByLabel('Colour by', { exact: true })).toHaveValue('leiden');
  await expect(page.getByLabel('Legend')).toContainText('community');
  await expect(page).toHaveURL(/by=leiden/);
  await page.reload();
  await expect(page.getByLabel('Legend')).toContainText('community');
  await page.keyboard.press('Shift+M');
  await expect(page.getByLabel('Colour by', { exact: true })).toHaveValue('class');
});

test('Explore, the Similar page and the dataset page link to the map', async ({ page }) => {
  await page.goto(
    `/ui/explore?ds=foaf&iri=${encodeURIComponent('http://example.org/resource/Frances_Allen')}`,
  );
  await expect(page.getByText(/\d+ nodes, \d+ edges/)).toBeVisible();
  await expect(page.getByRole('link', { name: 'Embedding map' })).toHaveAttribute(
    'href',
    /\/ui\/similar\/map\?ds=foaf&index=embedding/,
  );
  // scratch has no vector index
  await page.goto('/ui/explore?ds=scratch');
  await expect(page.getByRole('link', { name: 'Embedding map' })).toHaveCount(0);
  await page.goto('/ui/datasets/foaf');
  await expect(
    page
      .getByRole('article', { name: 'Vector index embedding' })
      .getByRole('link', { name: 'Embedding map' }),
  ).toHaveAttribute('href', /\/ui\/similar\/map\?ds=foaf&index=embedding/);
  await page.goto('/ui/similar?ds=foaf&index=embedding');
  await page.getByRole('link', { name: 'Embedding map' }).click();
  await expect(page).toHaveURL(/\/ui\/similar\/map\?ds=foaf&index=embedding/);
  await expect(page.locator('.emap[data-ready="true"]')).toBeVisible();
});

test.describe('at 390 px', () => {
  const { defaultBrowserType: _ignored, ...iphone } = devices['iPhone 12'];
  test.use(iphone);
  test('the map fits the screen and a Lasso toggle replaces the pointer modes', async ({
    page,
  }) => {
    await openMap(page, 'foaf', 'embedding');
    await expect(page.getByRole('radiogroup', { name: 'Pointer' })).toBeHidden();
    const toggle = page.locator('.lasso-toggle');
    await expect(toggle).toBeVisible();
    await toggle.tap();
    await expect(toggle).toHaveAttribute('aria-pressed', 'true');
    await expect(page.locator('.emap')).toHaveAttribute('data-mode', 'lasso');
    await expectNoSidewaysScroll(page, 'the embedding map');
  });
});

test('WebGL failure opens the list and a keyboard search reaches the last shipment', async ({
  page,
}) => {
  await page.addInitScript(() => {
    const get = HTMLCanvasElement.prototype.getContext;
    HTMLCanvasElement.prototype.getContext = new Proxy(get, {
      apply(target, self, args) {
        return String(args[0]).includes('webgl') ? null : Reflect.apply(target, self, args);
      },
    });
  });
  await page.goto('/ui/similar/map?ds=world&index=shipments');
  const list = page.getByRole('region', { name: 'Points in view' });
  await expect(list).toBeVisible();
  await list.getByRole('button', { name: 'Next page' }).press('Enter');
  await expect(list).toContainText('201–400');
  const search = list.getByRole('searchbox');
  await search.fill('shipment/06000');
  await expect(list.locator('tbody tr')).toHaveCount(1);
  await search.press('Tab');
  await page.keyboard.press('Space');
  await expect(page.getByRole('region', { name: 'Selection' })).toContainText('1 selected');
  await page.emulateMedia({ reducedMotion: 'reduce', colorScheme: 'dark' });
  await expect(list.getByRole('checkbox')).toBeFocused();
  await expect(list.getByRole('checkbox')).toBeChecked();
});

test('live theme and motion changes keep the camera, list focus and selection', async ({
  page,
}) => {
  await openMap(page, 'foaf', 'embedding');
  const map = page.locator('.emap');
  await expect(map).toHaveAttribute('data-transform', /,/);
  await page.getByRole('button', { name: 'List', exact: true }).click();
  const checkbox = page
    .getByRole('region', { name: 'Points in view' })
    .getByRole('checkbox')
    .first();
  await checkbox.press('Space');
  await expect(map).toHaveAttribute('data-selected', '1');
  const camera = await map.getAttribute('data-transform');
  await page.emulateMedia({ reducedMotion: 'reduce', colorScheme: 'dark' });
  await page.evaluate(() => {
    document.documentElement.dataset.theme = 'dark';
  });
  await page.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
  await expect(map).toHaveAttribute('data-transform', camera!);
  await expect(checkbox).toBeFocused();
  await expect(checkbox).toBeChecked();
});
