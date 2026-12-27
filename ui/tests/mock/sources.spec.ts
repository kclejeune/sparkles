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

/** A server with one catalog, whose tier for the caller a test changes at any time. */
async function serve(page: Page, tier: 'hidden' | 'read-only' | 'read-write') {
  const s = {
    tier,
    records: [resource('obo-go'), resource('obo-chebi')] as Resource[],
    bindings: { 'obo-go': [{ dataset: 'org', graph: GRAPH }] } as Record<string, Binding[]>,
    tasks: [] as SourceTask[],
    proposal: true,
    /** Every request about the catalog, as `METHOD path`. */
    asked: [] as string[],
    bodies: [] as { path: string; body: unknown; ifMatch?: string }[],
  };
  const seen = () => (s.tier === 'read-only' ? s.records.map(readOnly) : s.records);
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
    (url) => /^\/\$\/(resources|sources|tasks|datasets|branches|stats)(\/|$)/.test(url.pathname),
    async (route) => {
      const request = route.request();
      const url = new URL(request.url());
      const path = decodeURIComponent(url.pathname);
      const method = request.method();
      const body = request.postData() ? JSON.parse(request.postData()!) : undefined;
      const at = /^\/\$\/resources\/([^/]+)(?:\/versions\/([^/]+))?(?:\/([a-z]+))?$/.exec(path);

      if (path === '/$/datasets' && method === 'GET')
        return route.fulfill({
          json: { datasets: DS.map((name) => ({ name, type: 'persistent', quads: 3, head: 7 })) },
        });
      if (path.startsWith('/$/branches/'))
        return route.fulfill({
          json: { datasetId: ID, branches: [{ name: 'main', id: ID, head: 7, from: null }] },
        });
      if (path.startsWith('/$/stats/')) {
        const real = await route.fetch({ url: new URL('/$/stats/org', url).href });
        const graphs = path.endsWith('org') ? [{ name: GRAPH, quads: 3 }] : [];
        return route.fulfill({ json: { ...(await real.json()), commit: 7, graphs } });
      }
      if (path === '/$/tasks') return route.fulfill({ json: s.tasks });
      if (path.startsWith('/$/tasks/')) {
        const task = s.tasks.find((t) => t.id === path.split('/').at(-1));
        if (method === 'DELETE' && task) Object.assign(task, { state: 'cancelled' });
        return route.fulfill({ status: 202, json: task });
      }
      if (!path.startsWith('/$/resources') && !path.startsWith('/$/sources'))
        return route.fallback();

      s.asked.push(`${method} ${path}`);
      if (method !== 'GET') s.bodies.push({ path, body, ifMatch: request.headers()['if-match'] });
      if (s.tier === 'hidden') return route.fulfill(gone);
      if (path === '/$/resources' && method === 'GET')
        return route.fulfill({ json: list(seen(), s.tier === 'read-only' ? [] : ['obo-*']) });
      if (method !== 'GET' && s.tier === 'read-only')
        return route.fulfill({ status: 403, json: { error: 'forbidden', code: 'forbidden' } });
      if (path === '/$/resources') {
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
      if (path === '/$/sources/plan') {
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
      const load = /^\/\$\/sources\/([^/]+)\/load$/.exec(path);
      if (load) {
        const { resource: id, version } = body.inputs[0].source;
        return route.fulfill(start({ dataset: load[1], progress: { resource: id, version } }));
      }
      const record = at && seen().find((r) => r.id === at[1]);
      if (!record) return route.fulfill(gone);
      const [, id, version, action] = at;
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
  expect(new Set(s.asked)).toEqual(new Set(['GET /$/resources']));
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
  expect(new Set(s.asked)).toEqual(new Set(['GET /$/resources']));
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
    path: '/$/sources/org/load',
    ifMatch: `W/"${ID}:7:ttl"`,
  });

  const task = page.getByRole('article', { name: /^Load, task/ });
  await expect(task.getByRole('progressbar')).toHaveAttribute('aria-valuenow', '25');
  await task.getByRole('button', { name: 'Cancel' }).click();
  await expect(task).toContainText('Cancelled without a commit');
  const loads = () => s.bodies.filter((b) => b.path === '/$/sources/org/load').length;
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
  await expect.poll(() => s.bodies.at(-1)?.path).toBe('/$/sources/lab/load');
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
      path: '/$/resources/obo-go/versions/3/mirror',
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
