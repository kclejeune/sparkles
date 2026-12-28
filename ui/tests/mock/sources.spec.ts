// The Sources pages at each tier of catalog access. The mock has no catalog, so a stateful
// stand-in answers its routes with the shapes of the C30 contract and records every request.

import { expect, test, type Page } from '@playwright/test';
import {
  digest,
  list,
  readOnly,
  resource,
  schedule,
  sourceTask,
  usage,
} from '../../src/lib/sources-fixture';
import type { Resource, SourceTask } from '../../src/lib/sources-api';
import { expectNoSidewaysScroll, phone } from '../phone';

test.describe.configure({ timeout: 60_000 });

const ID = '12345678-0000-4000-a000-000000000001';
const GRAPH = 'https://example.org/go';
const DS = ['org', 'lab'];

type Binding = { dataset: string; graph: string; version?: string; mirror?: boolean };

/** The body of a request, which is a form for a new dataset. */
const parsed = (text: string) => {
  try {
    return JSON.parse(text);
  } catch {
    return text;
  }
};

/** A server with one catalog, whose tier for the caller a test changes at any time. */
async function serve(page: Page, tier: 'hidden' | 'read-only' | 'read-write') {
  const s = {
    tier,
    records: [resource('obo-go'), resource('obo-chebi')] as Resource[],
    bindings: { 'obo-go': [{ dataset: 'org', graph: GRAPH }] } as Record<string, Binding[]>,
    /** Sources that a writer of the others may only read. */
    readers: [] as string[],
    /** Sources that the caller does not see, which the records of others then leave out. */
    hidden: [] as string[],
    /** Holds the answer to an import lock until it resolves. */
    lock: Promise.resolve() as Promise<unknown>,
    lockFails: false,
    tasks: [] as SourceTask[],
    admin: false,
    /** Holds the answer to a load plan until it resolves. */
    plan: Promise.resolve() as Promise<unknown>,
    /** Holds the answer to the creation of a dataset. */
    creation: Promise.resolve() as Promise<unknown>,
    created: [] as string[],
    proposal: true,
    /** Every request about the catalog, as `METHOD path`. */
    asked: [] as string[],
    bodies: [] as { path: string; body: unknown; ifMatch?: string }[],
  };
  const seen = () =>
    s.records
      .filter((r) => !s.hidden.includes(r.id))
      .map((r) => (s.tier === 'read-only' || s.readers.includes(r.id) ? readOnly(r) : r))
      .map((r) =>
        s.hidden.length
          ? {
              ...r,
              versions: r.versions.map((v) => ({
                ...v,
                imports: v.imports?.filter((p) => !s.hidden.includes(p.resource)),
              })),
            }
          : r,
      );
  const gone = { status: 404, json: { error: 'no such resource', code: 'no-such-resource' } };
  const start = (over: Parameters<typeof sourceTask>[0]) => {
    const task = sourceTask({
      id: String(100 + s.tasks.length),
      startedAt: new Date().toISOString(),
      ...over,
    });
    s.tasks.unshift(task);
    return { status: 202, json: task };
  };

  await page.route(
    (url) =>
      /^\/api\/v1\/(server\/catalog\/(resources|sources)|server\/tasks|datasets)(\/|$)/.test(
        url.pathname,
      ),
    async (route) => {
      const request = route.request();
      const url = new URL(request.url());
      const path = decodeURIComponent(url.pathname);
      const method = request.method();
      const body = request.postData() ? parsed(request.postData()!) : undefined;
      const at =
        /^\/api\/v1\/server\/catalog\/resources\/([^/]+)(?:\/versions\/([^/]+))?(?:\/([a-z]+))?$/.exec(
          path,
        );

      if (path === '/api/v1/datasets' && method === 'GET')
        return route.fulfill({
          json: { datasets: DS.map((name) => ({ name, type: 'persistent', quads: 3, head: 7 })) },
        });
      if (path === '/api/v1/datasets') {
        s.created.push(request.postData() ?? url.search);
        await s.creation;
        return route.fulfill({ json: {} });
      }
      if (/^\/api\/v1\/datasets\/[^/]+\/branches$/.test(path))
        return route.fulfill({
          json: { datasetId: ID, branches: [{ name: 'main', id: ID, head: 7, from: null }] },
        });
      if (/^\/api\/v1\/datasets\/([^/]+)\/stats$/.test(path)) {
        const real = await route.fetch({ url: new URL('/api/v1/datasets/org/stats', url).href });
        const graphs = path === '/api/v1/datasets/org/stats' ? [{ name: GRAPH, quads: 3 }] : [];
        return route.fulfill({ json: { ...(await real.json()), commit: 7, graphs } });
      }
      if (path === '/api/v1/server/tasks') return route.fulfill({ json: s.tasks });
      if (path.startsWith('/api/v1/server/tasks/')) {
        const cancel = path.endsWith('/cancel');
        const id = cancel ? path.split('/').at(-2) : path.split('/').at(-1);
        const task = s.tasks.find((t) => t.id === id);
        if (method === 'POST' && cancel && task) Object.assign(task, { state: 'cancelled' });
        return route.fulfill({ status: 202, json: task });
      }
      const isCatalog =
        path.startsWith('/api/v1/server/catalog/resources') ||
        path.startsWith('/api/v1/server/catalog/sources') ||
        /^\/api\/v1\/datasets\/[^/]+\/catalog(\/|$)/.test(path);
      if (!isCatalog) return route.fallback();

      s.asked.push(`${method} ${path}`);
      if (method !== 'GET') s.bodies.push({ path, body, ifMatch: request.headers()['if-match'] });
      if (s.tier === 'hidden') return route.fulfill(gone);
      if (path === '/api/v1/server/catalog/resources' && method === 'GET')
        return route.fulfill({
          json: list(seen(), s.tier === 'read-only' ? [] : [s.admin ? '*' : 'obo-*']),
        });
      if (method !== 'GET' && s.tier === 'read-only')
        return route.fulfill({ status: 403, json: { error: 'forbidden', code: 'forbidden' } });
      if (path === '/api/v1/server/catalog/resources') {
        const made = resource(body.id, {
          title: body.title,
          versions: (body.versions ?? []).map((v: object) => ({
            ...v,
            added: { at: new Date().toISOString(), by: 'user:ana' },
          })),
        });
        s.records.push(made);
        return route.fulfill({ status: 201, json: made });
      }
      const manifest = /\/manifests\/\d+$/.exec(path);
      if (manifest)
        return route.fulfill({
          json: {
            by: seen().length > 1 ? 'user:loader' : null,
            reloadedFrom: null,
            plan: {
              files: ['obo-go', 'obo-chebi'].map((id) => ({
                graph: `urn:${id}`,
                source: { resource: id, version: '1' },
                ...(seen().some((r) => r.id === id)
                  ? { url: `https://example.org/secret-${id}.nt` }
                  : { sha256: digest('1') }),
              })),
            },
          },
        });
      if (path === '/api/v1/server/catalog/sources/plan') {
        await s.plan;
        const files = body.inputs.map(
          (i: { source: { resource: string; version: string }; graph: string }) => ({
            ...i,
            url: `https://example.org/${i.source.resource}.nt`,
            sha256: digest('1'),
            byteSize: 4096,
            rdfFormat: 'ntriples',
          }),
        );
        return route.fulfill({
          json: { kind: 'load-plan', format: 1, files, prefixes: {}, recommendedIndexes: {} },
        });
      }
      const load = /^\/api\/v1\/datasets\/([^/]+)\/catalog\/load$/.exec(path);
      if (load) {
        const { resource: id, version } = body.inputs[0].source;
        return route.fulfill(start({ dataset: load[1], progress: { resource: id, version } }));
      }
      const bundle =
        /^\/api\/v1\/datasets\/([^/]+)\/catalog\/resources\/([^/]+)\/versions\/([^/]+)\/bundle$/.exec(
          path,
        );
      if (bundle)
        return route.fulfill(
          start({
            dataset: bundle[1],
            progress: { resource: bundle[2], version: bundle[3] },
          }),
        );
      const record = at && seen().find((r) => r.id === at[1]);
      if (!record) return route.fulfill(gone);
      const [, id, version, action] = at;
      if (action === 'lock') {
        await s.lock;
        if (s.lockFails) return route.fulfill({ status: 500, json: { error: 'broken' } });
        if (s.tier === 'read-only')
          return route.fulfill({ status: 403, json: { error: 'forbidden', code: 'forbidden' } });
        const whole = s.records.find((r) => r.id === id)!;
        const imports = whole.versions.find((v) => v.version === version)!.imports ?? [];
        if (imports.some((p) => s.hidden.includes(p.resource)))
          return route.fulfill({
            status: 409,
            json: { error: 'depends on a hidden resource', code: 'hidden-dependency' },
          });
        const locked = (pin: object) => ({ pin, sha256: digest('1') });
        return route.fulfill({
          json: {
            format: 1,
            kind: 'import-lock',
            root: locked({ resource: id, version }),
            imports: imports.map(locked),
          },
        });
      }
      if (action === 'usage') return route.fulfill({ json: usage(record, s.bindings[id] ?? []) });
      if (action === 'schedule') {
        const proposed = {
          at: '2026-12-01T08:00:00Z',
          hops: {},
          version: { version: '3', distributions: [{ url: 'https://example.org/3.nt' }] },
        };
        return route.fulfill({
          json: schedule(id, s.proposal && id === 'obo-go' ? { proposal: proposed } : {}),
        });
      }
      if (action === 'license')
        return route.fulfill({
          json: {
            resource: id,
            class: 'attribution',
            obligations: [],
            policy: 'warn',
            verdict: 'allow',
            redistributable: true,
            warnings: [],
          },
        });
      if (action === 'versions') {
        record.versions.push({ ...body, added: record.created });
        s.proposal = false;
        return route.fulfill({ status: 201, json: record });
      }
      if (action === 'retire') {
        record.versions.find((v) => v.version === version)!.retired = record.created;
        return route.fulfill({ json: record });
      }
      if (action === 'mirror')
        return route.fulfill(
          start({
            kind: 'source-mirror',
            dataset: body.dataset,
            progress: { resource: id, version },
          }),
        );
      if (action === 'fetch' || action === 'check')
        return route.fulfill(
          start({
            kind: `source-${action}`,
            dataset: '',
            progress: { resource: id, version: version ?? '2' },
          }),
        );
      return route.fulfill({ json: record, headers: { ETag: '"1"' } });
    },
  );
  return s;
}

const nav = (page: Page) => page.getByRole('navigation', { name: 'Pages' });
const notFound = (page: Page) => page.getByTestId('not-found');
const LINKS = [
  '/ui/sources',
  '/ui/sources/obo-go',
  '/ui/sources/obo-go/versions/1',
  '/ui/admin/sources',
];
/** Refresh what the caller may see, as the next poll of the shell would. */
const reprobe = (page: Page) =>
  page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));

test('a hidden caller finds no trace of the catalog', async ({ page }) => {
  const s = await serve(page, 'hidden');
  await page.goto('/ui/no-such-page');
  const unknown = await notFound(page).innerText();
  for (const link of LINKS) {
    await page.goto(link);
    await expect(notFound(page)).toBeVisible();
    expect(await notFound(page).innerText()).toBe(unknown);
    await expect(nav(page).getByRole('link', { name: 'Sources' })).toHaveCount(0);
  }
  await page.goto('/ui/datasets/org?tab=sources');
  await expect(page.getByRole('tab', { name: 'Overview' })).toBeVisible();
  await expect(page.getByRole('tab', { name: 'Sources' })).toHaveCount(0);
  expect(new Set(s.asked)).toEqual(new Set(['GET /api/v1/server/catalog/resources']));
});

test('a reader opens every page and finds no control that changes it', async ({ page }) => {
  const s = await serve(page, 'read-only');
  s.tasks = [sourceTask()];
  for (const link of [...LINKS, '/ui/sources?view=datasets', '/ui/sources?view=tasks']) {
    await page.goto(link);
    await expect(page.getByRole('heading', { level: 1 })).toHaveText(/Sources|Title of obo-go/);
    await expect(nav(page).getByRole('link', { name: 'Sources' })).toBeVisible();
    await expect(
      page.locator('main').getByRole('button', {
        name: /^(Edit|Delete|Load|Add|Fetch|Retire|Remove|Check now|Create|Promote|Register|Cancel|Retry|Mirror)/,
      }),
    ).toHaveCount(0);
  }
  await page.goto('/ui/admin/sources');
  await expect(page).toHaveURL(/\/ui\/sources$/);
  await page.goto('/ui/sources/obo-go');
  await expect(page.getByTestId('check-result')).toHaveText('Unchanged');
  await expect(page.getByTestId('proposal')).toContainText('Proposed version 3');
  await expect(page.getByTestId('transfer')).toContainText('1.0 KiB of 4.0 KiB received');
  expect(s.bodies).toEqual([]);
});

test('a revocation removes the open record and stops its polls', async ({ page }) => {
  const s = await serve(page, 'read-write');
  await page.clock.install();
  await page.goto('/ui/sources/obo-go');
  await expect(page.getByTestId('proposal')).toBeVisible();
  await page.getByRole('button', { name: 'Edit', exact: true }).click();
  await expect(page.getByRole('dialog', { name: 'Edit obo-go' })).toBeVisible();
  s.tier = 'hidden';
  await page.clock.runFor(61_000);
  await expect(notFound(page)).toBeVisible();
  await expect(page.getByRole('dialog')).toHaveCount(0);
  await expect(page.locator('body')).not.toContainText('Title of obo-go');
  await expect(nav(page).getByRole('link', { name: 'Sources' })).toHaveCount(0);
  s.asked = [];
  await page.clock.runFor(10 * 60_000);
  await reprobe(page);
  expect(s.asked.length).toBeGreaterThan(0);
  expect(new Set(s.asked)).toEqual(new Set(['GET /api/v1/server/catalog/resources']));
});

test('losing one source keeps the others', async ({ page }) => {
  const s = await serve(page, 'read-write');
  await page.goto('/ui/sources');
  await expect(page.getByRole('link', { name: 'Title of obo-go' })).toBeVisible();
  s.records = s.records.filter((r) => r.id !== 'obo-go');
  await page.getByRole('button', { name: 'Refresh', exact: true }).click();
  await expect(page.getByRole('link', { name: 'Title of obo-go' })).toHaveCount(0);
  await expect(page.getByRole('link', { name: 'Title of obo-chebi' })).toBeVisible();
  await page.goto('/ui/sources/obo-go');
  await expect(notFound(page)).toBeVisible();
});

test('a writer registers a source within the grant', async ({ page }) => {
  const s = await serve(page, 'read-write');
  await page.goto('/ui/sources');
  await page.getByRole('button', { name: 'Register source' }).click();
  const dialog = page.getByRole('dialog', { name: 'Register a source' });
  await dialog.getByLabel('ID', { exact: true }).fill('other');
  await expect(dialog).toContainText('Your grants let you register obo-*.');
  await dialog.getByLabel('ID', { exact: true }).fill('obo-uberon');
  await dialog.getByLabel('Title').fill('Uberon');
  await dialog.getByLabel('Version', { exact: true }).fill('2026-12');
  await dialog.getByLabel('URL', { exact: true }).fill('s3://bucket/uberon.nt');
  await dialog.getByRole('button', { name: 'Register' }).click();
  await expect(dialog.getByRole('alert')).toContainText('Only server administrators');
  await dialog.getByLabel('URL', { exact: true }).fill('https://example.org/uberon.nt');
  await dialog.getByLabel('SHA-256').fill(digest('a'));
  await dialog.getByRole('button', { name: 'Register' }).click();
  await expect(page).toHaveURL(/\/ui\/sources\/obo-uberon$/);
  await expect(page.getByRole('heading', { name: 'Uberon', level: 1 })).toBeVisible();
  expect(s.bodies).toHaveLength(1);
  expect(s.bodies[0].body).toMatchObject({ id: 'obo-uberon', kind: 'source' });
});

test('a load confirms the replacement, shows progress, cancels and resumes', async ({ page }) => {
  const s = await serve(page, 'read-write');
  await page.goto('/ui/sources/obo-go');
  await page.getByRole('button', { name: 'Load…' }).click();
  await page.getByLabel('Target graph').fill(GRAPH);
  await page.getByRole('combobox', { name: /^Dataset/ }).selectOption('org');
  await page.getByRole('button', { name: 'Review load' }).click();
  const review = page.getByRole('dialog', { name: 'Review the load' });
  await expect(review).toContainText('replaces 3 quads');
  await expect(review.getByRole('button', { name: 'Start load' })).toBeDisabled();
  await review.getByRole('checkbox', { name: /Replace the current content/ }).check();
  await review.getByRole('button', { name: 'Start load' }).click();
  await expect(review).toHaveCount(0);
  expect(s.bodies.at(-1)).toMatchObject({
    path: '/api/v1/datasets/org/catalog/load',
    ifMatch: `W/"${ID}:7:ttl"`,
  });

  const task = page.getByRole('article', { name: /^Load, task/ });
  await expect(task.getByRole('progressbar')).toHaveAttribute('aria-valuenow', '25');
  await task.getByRole('button', { name: 'Cancel' }).click();
  await expect(task).toContainText('Cancelled without a commit');
  const loads = () => s.bodies.filter((b) => b.path === '/api/v1/datasets/org/catalog/load').length;
  await task.getByRole('button', { name: 'Retry' }).click();
  await expect.poll(loads).toBe(2);
  Object.assign(s.tasks[0].detail!.progress, { resumedFrom: 1024, receivedBytes: 2048 });
  await expect(page.getByTestId('transfer').first()).toContainText('Resumed at 1.0 KiB');
});

test('a load into an empty graph needs no confirmation', async ({ page }) => {
  const s = await serve(page, 'read-write');
  await page.goto('/ui/sources/obo-go/versions/1');
  await page.getByRole('button', { name: 'Load…' }).click();
  await page.getByLabel('Target graph').fill(GRAPH);
  await page.getByRole('combobox', { name: /^Dataset/ }).selectOption('lab');
  await page.getByRole('button', { name: 'Review load' }).click();
  await expect(page.getByRole('dialog')).toContainText('new graph');
  await page.getByRole('button', { name: 'Start load' }).click();
  await expect.poll(() => s.bodies.at(-1)?.path).toBe('/api/v1/datasets/lab/catalog/load');
  expect(s.bodies.at(-1)?.ifMatch).toBeUndefined();
});

test('a writer accepts a proposal, promotes it and retires a version', async ({ page }) => {
  const s = await serve(page, 'read-write');
  s.bindings['obo-go'].push({ dataset: 'lab', graph: 'urn:mirror', version: '2', mirror: true });
  await page.goto('/ui/sources/obo-go');
  await page.getByRole('button', { name: 'Add this version' }).click();
  await expect(page.getByTestId('proposal')).toHaveCount(0);
  await expect(page.getByRole('region', { name: 'Mirrors' })).toContainText('behind 3');
  await page.getByRole('button', { name: 'Promote a version to lab' }).click();
  await page.getByRole('dialog').getByRole('button', { name: 'Promote', exact: true }).click();
  await expect
    .poll(() => s.bodies.at(-1))
    .toMatchObject({
      path: '/api/v1/server/catalog/resources/obo-go/versions/3/mirror',
      body: { dataset: 'lab', graph: 'urn:mirror' },
    });

  await page.getByRole('button', { name: 'Retire version 1' }).click();
  const dialog = page.getByRole('dialog', { name: 'Retire obo-go 1?' });
  await expect(dialog.getByTestId('consumers')).toContainText(`org, graph ${GRAPH}`);
  await expect(dialog.getByTestId('consumers')).not.toContainText('lab');
  await dialog.getByRole('button', { name: 'Retire version' }).click();
  await expect(dialog).toHaveCount(0);
  await expect(page.getByRole('button', { name: 'Retire version 1' })).toHaveCount(0);
  await expect(page.getByRole('row', { name: /^1 retired/ })).toBeVisible();
});

test('a load sends what was reviewed, though the form changed during the review', async ({
  page,
}) => {
  const s = await serve(page, 'read-write');
  let answer = () => {};
  s.plan = new Promise<void>((resolve) => (answer = resolve));
  await page.goto('/ui/sources/obo-go');
  await page.getByRole('button', { name: 'Load…' }).click();
  await page.getByLabel('Target graph').fill('urn:reviewed');
  await page.getByRole('combobox', { name: /^Dataset/ }).selectOption('lab');
  await page.getByRole('button', { name: 'Review load' }).click();
  await expect.poll(() => s.asked).toContain('POST /api/v1/server/catalog/sources/plan');
  // the form refuses a person's input, and a change that arrives anyway is not sent
  await expect(page.locator('#load-source')).toHaveAttribute('inert', '');
  await page.locator('#load-source').evaluate((form, graph) => {
    const input = form.querySelector<HTMLInputElement>('input[placeholder$="graph"]')!;
    input.value = graph;
    input.dispatchEvent(new Event('input', { bubbles: true }));
    const dataset = [...form.querySelectorAll('select')].at(-1)!;
    dataset.value = 'org';
    dataset.dispatchEvent(new Event('change', { bubbles: true }));
  }, GRAPH);
  answer();
  const review = page.getByRole('dialog', { name: 'Review the load' });
  await expect(review).toContainText('urn:reviewed');
  await expect(review.locator('strong')).toHaveText('lab');
  await review.getByRole('button', { name: 'Start load' }).click();
  await expect(review).toHaveCount(0);
  const sent = s.bodies.at(-1)!;
  expect(sent.path).toBe('/api/v1/datasets/lab/catalog/load');
  expect(JSON.stringify(sent.body)).toContain('urn:reviewed');
  expect(JSON.stringify(sent.body)).not.toContain(GRAPH);
});

test('a grant lost while the dataset is created ends the load without its review', async ({
  page,
}) => {
  const s = await serve(page, 'read-write');
  await page.clock.install();
  let answer = () => {};
  s.creation = new Promise<void>((resolve) => (answer = resolve));
  const errors: string[] = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.goto('/ui/sources/obo-go');
  await page.getByRole('button', { name: 'Load…' }).click();
  await page.getByLabel('Target graph').fill('urn:g');
  // a second source, so that losing it leaves the dialog open
  await page.getByRole('button', { name: 'Add another graph' }).click();
  await page.getByRole('combobox', { name: 'Source' }).nth(1).selectOption('obo-chebi');
  await page.getByLabel('Target graph').nth(1).fill('urn:chebi');
  await page.getByRole('checkbox', { name: 'Create a new dataset' }).check();
  await page.getByRole('textbox', { name: 'New dataset' }).fill('fresh');
  await page.getByRole('button', { name: 'Review load' }).click();
  await page.getByRole('button', { name: 'Create and load' }).click();
  await expect.poll(() => s.created).toHaveLength(1);
  s.readers = ['obo-chebi'];
  await page.clock.runFor(61_000);
  const form = page.getByRole('dialog', { name: 'Load into a dataset' });
  await expect(form).toBeVisible();
  answer();
  await expect(form.getByRole('alert')).toContainText('The dataset fresh was created, but');
  await expect(form.getByRole('button', { name: 'Review load' })).toBeEnabled();
  await expect(page.getByRole('dialog', { name: 'Review the load' })).toHaveCount(0);
  expect(s.bodies.filter((b) => b.path.endsWith('/load'))).toEqual([]);
  expect(errors).toEqual([]);
});

test('a bundle takes the grant on every import, when it starts and when it is retried', async ({
  page,
}) => {
  const s = await serve(page, 'read-write');
  await page.clock.install();
  const [root, imported] = s.records;
  root.kind = imported.kind = 'vocabulary';
  root.versions[0].imports = [{ resource: imported.id, version: '1' }];
  await page.goto('/ui/sources/obo-go/versions/1');
  const install = page
    .getByRole('button', { name: 'Install bundle…' })
    .or(page.getByRole('menuitem', { name: 'Install bundle…' }));
  const more = page.getByRole('button', { name: 'More actions', exact: true });
  const open = async () => {
    await install.or(more).first().waitFor();
    if (!(await install.isVisible())) await more.click();
    await install.click();
  };
  const dialog = page.getByRole('dialog', { name: 'Install obo-go 1' });
  await open();
  await dialog.getByRole('combobox').selectOption('org');
  await dialog.getByRole('button', { name: 'Install' }).click();
  const task = page.getByRole('article', { name: /^Load, task/ });
  await task.getByRole('button', { name: 'Cancel' }).click();
  await expect(task.getByRole('button', { name: 'Retry' })).toBeVisible();

  await open();
  await expect(dialog).toBeVisible();
  s.readers = [imported.id];
  await page.clock.runFor(61_000);
  await expect(dialog).toHaveCount(0);
  await expect(task).toBeVisible();
  await expect(task.getByRole('button')).toHaveCount(0);
  if (await more.isVisible()) await more.click();
  await expect(install).toHaveCount(0);
  expect(s.bodies.filter((b) => b.path.includes('/bundle/'))).toHaveLength(1);
});

test('a bundle with an import that becomes hidden cannot be installed', async ({ page }) => {
  const s = await serve(page, 'read-write');
  await page.clock.install();
  const [root, imported] = s.records;
  root.kind = imported.kind = 'vocabulary';
  root.versions[0].imports = [{ resource: imported.id, version: '1' }];
  s.records.push(resource('obo-other'));
  await page.goto('/ui/sources/obo-go/versions/1');
  const install = page
    .getByRole('button', { name: 'Install bundle…' })
    .or(page.getByRole('menuitem', { name: 'Install bundle…' }));
  const more = page.getByRole('button', { name: 'More actions', exact: true });
  await expect
    .poll(() => s.asked)
    .toContain('GET /api/v1/server/catalog/resources/obo-go/versions/1/lock');
  await install.or(more).first().waitFor();
  if (!(await install.isVisible())) await more.click();
  await install.click();
  const dialog = page.getByRole('dialog', { name: 'Install obo-go 1' });
  await dialog.getByRole('combobox').selectOption('org');
  const submit = dialog.getByRole('button', { name: 'Install' });
  await expect(submit).toBeEnabled();

  // another grant changes, and nothing is installed before the imports are known again
  let answer = () => {};
  s.lock = new Promise<void>((resolve) => (answer = resolve));
  s.readers = ['obo-other'];
  await page.clock.runFor(61_000);
  await expect(submit).toBeDisabled();
  answer();
  await expect(submit).toBeEnabled();

  s.hidden = [imported.id];
  await page.clock.runFor(61_000);
  await expect(dialog).toHaveCount(0);
  // the record names no import now, and a fresh page finds no install either
  await page.reload();
  await expect(page.locator('main')).toContainText(
    'The bundle of this version cannot be installed',
  );
  await expect(page.locator('main')).not.toContainText(imported.id);
  if (await more.isVisible()) await more.click();
  await expect(install).toHaveCount(0);
  expect(s.bodies).toEqual([]);
});

test('a retried bundle checks the imports that its version has now', async ({ page }) => {
  const s = await serve(page, 'read-write');
  s.records.push(resource('obo-other'));
  for (const r of s.records) r.kind = 'vocabulary';
  s.records[0].versions[0].imports = [{ resource: 'obo-chebi', version: '1' }];
  s.readers = ['obo-other'];
  await page.goto('/ui/sources/obo-go/versions/1');
  const install = page
    .getByRole('button', { name: 'Install bundle…' })
    .or(page.getByRole('menuitem', { name: 'Install bundle…' }));
  const more = page.getByRole('button', { name: 'More actions', exact: true });
  await expect
    .poll(() => s.asked)
    .toContain('GET /api/v1/server/catalog/resources/obo-go/versions/1/lock');
  await install.or(more).first().waitFor();
  if (!(await install.isVisible())) await more.click();
  await install.click();
  const dialog = page.getByRole('dialog', { name: 'Install obo-go 1' });
  await dialog.getByRole('combobox').selectOption('org');
  await dialog.getByRole('button', { name: 'Install' }).click();
  const task = page.getByRole('article', { name: /^Load, task/ });
  await task.getByRole('button', { name: 'Cancel' }).click();
  const retry = task.getByRole('button', { name: 'Retry' });
  await expect(retry).toBeVisible();

  // the version was removed and added again with another import
  s.records[0].versions[0].imports = [{ resource: 'obo-other', version: '1' }];
  await retry.click();
  await expect(page.locator('main')).toContainText('Your access to the source changed');
  expect(s.bodies.filter((b) => b.path.includes('/bundle/'))).toHaveLength(1);
});

test('a refused import lock checks the grants at once', async ({ page }) => {
  const s = await serve(page, 'read-write');
  s.records[0].kind = 'vocabulary';
  const link = '/ui/sources/obo-go/versions/1';
  const load = page.getByRole('button', { name: 'Load…' });
  let answer = () => {};
  const hold = () => (s.lock = new Promise<void>((resolve) => (answer = resolve)));

  // the first read of the page is refused
  hold();
  await page.goto(link);
  await expect(load).toBeVisible();
  s.tier = 'read-only';
  answer();
  await expect(load).toHaveCount(0);

  // a repeated read finds the source gone
  s.tier = 'read-write';
  s.lockFails = true;
  await page.goto(link);
  const again = page.getByRole('button', { name: 'Check again' });
  await expect(again).toBeVisible();
  await expect(load).toBeVisible();
  s.lockFails = false;
  s.tier = 'hidden';
  await again.click();
  await expect(notFound(page)).toBeVisible();
});

test('an open mirror dialog closes when no version can be promoted any more', async ({ page }) => {
  const s = await serve(page, 'read-write');
  await page.clock.install();
  const [go] = s.records;
  go.versions[1].version = '..';
  await page.goto('/ui/sources/obo-go/versions/1');
  const mirror = page
    .getByRole('button', { name: 'Mirror…' })
    .or(page.getByRole('menuitem', { name: 'Mirror…' }));
  const more = page.getByRole('button', { name: 'More actions', exact: true });
  await mirror.or(more).first().waitFor();
  if (!(await mirror.isVisible())) await more.click();
  await mirror.click();
  await expect(page.getByRole('dialog')).toBeVisible();
  go.versions[0].retired = go.created;
  await page.clock.runFor(61_000);
  await expect(page.getByRole('dialog')).toHaveCount(0);
  await expect(page.getByRole('heading', { level: 1 })).toContainText('retired');
});

test('a downgrade to read-only closes every open dialog', async ({ page }) => {
  test.setTimeout(150_000);
  const s = await serve(page, 'read-write');
  await page.clock.install();
  const cases: [string, string][] = [
    ['/ui/sources/obo-go', 'Edit'],
    ['/ui/sources/obo-go', 'Delete'],
    ['/ui/sources/obo-go', 'Add version'],
    ['/ui/sources/obo-go', 'Load…'],
    ['/ui/sources/obo-go', 'Create mirror'],
    ['/ui/sources/obo-go', 'Edit schedule'],
    ['/ui/sources/obo-go', 'Retire version 1'],
    ['/ui/sources/obo-go/versions/1', 'Mirror…'],
    ['/ui/sources/obo-go/versions/1', 'Remove version…'],
    ['/ui/sources', 'Register source'],
    ['/ui/datasets/org?tab=sources', 'Load a source'],
  ];
  for (const [link, button] of cases) {
    const control = page
      .getByRole('button', { name: button, exact: true })
      .or(page.getByRole('menuitem', { name: button, exact: true }));
    // a narrow header folds its last actions into a menu
    const more = page.getByRole('button', { name: 'More actions', exact: true });
    s.tier = 'read-write';
    await page.goto(link);
    await control.or(more).first().waitFor();
    if (!(await control.isVisible())) await more.click();
    await control.click();
    await expect(page.getByRole('dialog'), button).toBeVisible();
    s.tier = 'read-only';
    await page.clock.runFor(61_000);
    await expect(page.getByRole('dialog'), button).toHaveCount(0);
    // a later grant does not bring the dialog back
    s.tier = 'read-write';
    await page.clock.runFor(61_000);
    await expect(control.or(more).first()).toBeVisible();
    await expect(page.getByRole('dialog'), button).toHaveCount(0);
  }
  expect(s.bodies).toEqual([]);
});

test('with mixed grants each task follows its own source', async ({ page }) => {
  const s = await serve(page, 'read-write');
  s.readers = ['obo-chebi'];
  const at = new Date().toISOString();
  s.tasks = [
    ...(['obo-go', 'obo-chebi'] as const).map((id, i) =>
      sourceTask({
        id: String(i + 1),
        startedAt: at,
        kind: 'source-fetch',
        progress: { resource: id },
      }),
    ),
    sourceTask({ id: '5', startedAt: at, progress: { resource: 'obo-go' } }),
    sourceTask({
      id: '3',
      startedAt: at,
      kind: 'source-fetch',
      state: 'failed',
      progress: { resource: 'obo-go' },
    }),
    sourceTask({
      id: '4',
      startedAt: at,
      kind: 'source-fetch',
      state: 'failed',
      progress: { resource: 'obo-chebi' },
    }),
  ];
  await page.goto('/ui/sources?view=tasks');
  const task = (id: string) => page.getByRole('article', { name: new RegExp(`task ${id}$`) });
  await expect(task('1').getByRole('button')).toHaveText(['Cancel']);
  // a load can have more sources than the one it names
  await expect(task('5')).toBeVisible();
  await expect(task('5').getByRole('button')).toHaveCount(0);
  await expect(task('3').getByRole('button')).toHaveText(['Retry']);
  await expect(task('2')).toBeVisible();
  await expect(task('2').getByRole('button')).toHaveCount(0);
  await expect(task('4').getByRole('button')).toHaveCount(0);

  await page.goto('/ui/admin/server');
  await expect(page.getByRole('button', { name: /^Cancel task 1 / })).toBeVisible();
  await expect(page.getByRole('button', { name: /^Cancel task [25] / })).toHaveCount(0);
});

test('a manifest is read again when one of its sources is revoked', async ({ page }) => {
  const s = await serve(page, 'read-write');
  await page.clock.install();
  await page.goto('/ui/datasets/org?tab=sources');
  await page.getByRole('spinbutton', { name: 'Commit' }).fill('7');
  await page.getByRole('button', { name: 'Read manifest' }).click();
  const main = page.locator('main');
  await expect(main).toContainText('secret-obo-chebi');
  await expect(main).toContainText('user:loader');
  s.records = s.records.filter((r) => r.id !== 'obo-chebi');
  await page.clock.runFor(61_000);
  await expect(main).not.toContainText('secret-obo-chebi');
  await expect(main).not.toContainText('user:loader');
  await expect(main).toContainText('secret-obo-go');
  await expect(page.getByRole('button', { name: 'Reload graphs…' })).toHaveCount(0);
});

test('the source store shows only with administration of a visible catalog', async ({ page }) => {
  const s = await serve(page, 'hidden');
  const store = page.getByRole('heading', { name: 'Source store' });
  for (const tier of ['hidden', 'read-write'] as const) {
    s.tier = tier;
    s.asked = [];
    await page.goto('/ui/admin/storage?ds=org');
    await expect(page.getByRole('heading', { level: 1 })).toBeVisible();
    await expect.poll(() => s.asked).toContain('GET /api/v1/server/catalog/resources');
    await page.waitForLoadState('networkidle');
    await expect(store).toHaveCount(0);
    expect(s.asked).not.toContain('GET /api/v1/server/catalog/sources/storage');
  }
  s.admin = true;
  await page.reload();
  await expect(store).toBeVisible();
  await expect.poll(() => s.asked).toContain('GET /api/v1/server/catalog/sources/storage');
});

test('files with the same content list a consumer once', async ({ page }) => {
  const s = await serve(page, 'read-write');
  s.bindings['obo-go'].push({ dataset: 'org', graph: GRAPH });
  const errors: string[] = [];
  page.on('pageerror', (e) => errors.push(e.message));
  await page.goto('/ui/datasets/org?tab=sources');
  await expect(page.getByRole('row', { name: new RegExp(GRAPH) })).toHaveCount(2);
  await page.goto('/ui/sources/obo-go');
  await page.getByRole('button', { name: 'Retire version 1' }).click();
  await expect(page.getByTestId('consumers').getByRole('listitem')).toHaveCount(1);
  expect(errors).toEqual([]);
});

test('two datasets share one stored file', async ({ page }) => {
  const s = await serve(page, 'read-only');
  s.bindings['obo-go'].push({ dataset: 'lab', graph: GRAPH });
  await page.goto('/ui/sources');
  const figures = page.locator('dl.figures');
  await expect(figures).toContainText('Logical bytes 8.0 KiB', { useInnerText: true });
  await expect(figures).toContainText('Stored bytes 1.0 KiB', { useInnerText: true });
  await page.getByRole('tab', { name: 'By dataset' }).click();
  for (const ds of DS)
    await expect(page.getByRole('row', { name: new RegExp(ds) })).toContainText('4.0 KiB');
  await page.getByRole('link', { name: 'org', exact: true }).click();
  await expect(page.getByRole('tab', { name: 'Sources' })).toHaveAttribute('aria-selected', 'true');
  await expect(page.getByRole('row', { name: new RegExp(GRAPH) })).toContainText('obo-go 1');
});

test('the tabs and a dialog work from the keyboard', async ({ page }) => {
  await serve(page, 'read-write');
  await page.goto('/ui/sources');
  await page.getByRole('tab', { name: /Resources/ }).focus();
  await page.keyboard.press('ArrowRight');
  await expect(page.getByRole('tab', { name: 'By dataset' })).toBeFocused();
  await expect(page).toHaveURL(/view=datasets/);
  const open = page.getByRole('button', { name: 'Register source' });
  await open.focus();
  await page.keyboard.press('Enter');
  await expect(page.getByRole('dialog', { name: 'Register a source' })).toBeVisible();
  await page.keyboard.press('Escape');
  await expect(page.getByRole('dialog')).toHaveCount(0);
  await expect(open).toBeFocused();
});

test.describe('on a phone', () => {
  test.use(phone);
  test('the pages fit the screen', async ({ page }) => {
    await serve(page, 'read-write');
    for (const link of [...LINKS.slice(0, 3), '/ui/datasets/org?tab=sources']) {
      await page.goto(link);
      await expect(page.getByText(/obo-go/).first()).toBeVisible();
      await expectNoSidewaysScroll(page, link);
    }
  });
});
