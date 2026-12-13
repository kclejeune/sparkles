// The query page's reasoning selector against a real server (docs/specs/F17-query-time-reasoning.md
// §2.1 and §10). The dataset holds `ex:ann a ex:Professor` and
// `ex:Professor rdfs:subClassOf ex:Person` and has no materialization, so a query for the
// people finds ex:ann only when it reasons at query time. The selector sends
// `reasoning=` and `reasoningProfile=`, and the result shows what the server derived from
// its `Sparkles-Reasoning` header.

import { readFileSync } from 'node:fs';
import type { Page, Route } from '@playwright/test';
import { expect, open } from './fixtures';

open.describe.configure({ mode: 'serial' });

const EX = 'http://example.org/';
const QUERY = `SELECT ?x WHERE { ?x a <${EX}Person> }`;

open.beforeAll(async ({ request }) => {
  const r = await request.post('/$/datasets', {
    data: { dbName: 'query-reasoning', dbType: 'persistent' },
  });
  expect(r.ok() || r.status() === 409, await r.text()).toBe(true);
  if (r.status() === 409) return;
  const l = await request.post('/query-reasoning/data', {
    headers: { 'Content-Type': 'text/turtle' },
    data: `@prefix ex: <${EX}> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
ex:ann a ex:Professor .
ex:Professor rdfs:subClassOf ex:Person .
`,
  });
  expect(l.ok(), await l.text()).toBe(true);
});

open.beforeEach(async ({ page }) => {
  await page.addInitScript(
    ([query]) => {
      // once per test: a reload keeps what the page saved
      if (sessionStorage.getItem('seeded')) return;
      sessionStorage.setItem('seeded', '1');
      localStorage.setItem('sparkles.dataset', 'query-reasoning');
      localStorage.setItem(
        'sparkles.queryTabs',
        JSON.stringify({ tabs: [{ id: 't1', title: 'Query 1', query }], active: 't1' }),
      );
    },
    [QUERY],
  );
});

const grid = (page: Page) => page.getByRole('grid');
const options = (page: Page) => page.getByRole('button', { name: /^Options\b/ });
const toolbarMode = (page: Page) =>
  page.getByRole('combobox', { name: 'Reasoning mode', exact: true });
const toolbarProfile = (page: Page) =>
  page.getByRole('combobox', { name: 'Query reasoning profile', exact: true });

/** Runs the query and returns the URL of the request it sent. */
async function run(page: Page) {
  const sent = page.waitForRequest((r) => new URL(r.url()).pathname === '/query-reasoning/sparql');
  await page.getByRole('button', { name: /^Run/ }).click();
  return new URL((await sent).url());
}

async function explain(page: Page) {
  const sent = page.waitForRequest((r) => new URL(r.url()).pathname === '/query-reasoning/explain');
  await page.getByRole('button', { name: 'Explain', exact: true }).click();
  await expect(page.locator('.explain-plan')).toBeVisible();
  return new URL((await sent).url());
}

open('the selector derives on demand with the profile it names', async ({ page }) => {
  await page.goto('/ui/query');
  // the dataset has no materialization and no query-time default: nothing is inferred
  let url = await run(page);
  expect(url.searchParams.has('reasoning')).toBe(false);
  await expect(page.getByText(/^No results/).first()).toBeVisible();

  await options(page).click();
  const mode = page.getByRole('combobox', { name: 'Reasoning', exact: true });
  const profile = page.getByRole('combobox', { name: 'Reasoning profile', exact: true });
  await expect(mode).toHaveValue('');
  // the profile applies only to the query-time modes
  await expect(profile).toHaveCount(0);
  await expect(toolbarProfile(page)).toHaveCount(0);
  await mode.selectOption('demand');
  await profile.selectOption('rdfs-simple');
  await expect(toolbarMode(page)).toHaveValue('demand');
  await expect(toolbarProfile(page)).toHaveValue('rdfs-simple');
  await options(page).click();
  await toolbarProfile(page).selectOption('rdfs');
  await expect(options(page)).toContainText('demand rdfs');

  url = await run(page);
  expect(url.searchParams.get('reasoning')).toBe('demand');
  expect(url.searchParams.get('reasoningProfile')).toBe('rdfs');
  await expect(grid(page)).toContainText('ex:ann');
  await expect(grid(page).getByRole('row')).toHaveCount(2);
  const badge = page.locator('.badge.derivation');
  await expect(badge).toContainText(/^demand · \d+ derived · \d+\/\d+ cached$/);

  // the choice outlives a reload
  await page.reload();
  await expect(toolbarMode(page)).toHaveValue('demand');
  await expect(toolbarProfile(page)).toHaveValue('rdfs');
  await options(page).click();
  await expect(mode).toHaveValue('demand');
  await expect(profile).toHaveValue('rdfs');

  // auto has no materialization to read here, so it derives too
  await mode.selectOption('auto');
  await page.keyboard.press('Escape');
  url = await run(page);
  expect(url.searchParams.get('reasoning')).toBe('auto');
  expect(url.searchParams.get('reasoningProfile')).toBe('rdfs');
  await expect(grid(page)).toContainText('ex:ann');
  await expect(badge).toContainText(/^auto · /);

  // The demand plan has no execution counters from the previous auto run.
  await toolbarMode(page).selectOption('demand');
  url = await explain(page);
  expect(url.searchParams.get('reasoning')).toBe('demand');
  expect(url.searchParams.get('reasoningProfile')).toBe('rdfs');
  await expect(page.getByTestId('ql-derivation')).toHaveCount(0);
});

open('Explain with Off keeps the demand result and its RDFS download', async ({ page }) => {
  await page.goto('/ui/query');
  await toolbarMode(page).selectOption('demand');
  await toolbarProfile(page).selectOption('rdfs');
  await run(page);
  await expect(grid(page)).toContainText('ex:ann');

  await toolbarMode(page).selectOption('false');
  const url = await explain(page);
  expect(url.searchParams.get('reasoning')).toBe('false');
  expect(url.searchParams.has('reasoningProfile')).toBe(false);
  await expect(page.getByTestId('ql-rewrite-inspector')).toHaveCount(0);

  const results = page.getByRole('region', { name: 'Results' });
  await results.getByRole('tab', { name: /^Table/ }).click();
  await expect(grid(page)).toContainText('ex:ann');
  await expect(results.getByText('no inferences', { exact: true })).toHaveCount(0);
  await expect(results.locator('.badge.derivation')).toContainText(/^demand · /);
  await expect(results.getByTestId('ql-derivation')).toContainText(/^demand · /);
  await expect(results.getByTestId('compare-off-btn')).toBeVisible();

  await results.getByRole('tab', { name: 'Raw', exact: true }).click();
  const sent = page.waitForRequest((r) => new URL(r.url()).pathname === '/query-reasoning/sparql');
  const download = page.waitForEvent('download');
  await results.getByRole('button', { name: 'CSV', exact: true }).click();
  const params = new URL((await sent).url()).searchParams;
  expect(params.get('reasoning')).toBe('demand');
  expect(params.get('reasoningProfile')).toBe('rdfs');
  const csv = await download;
  expect(readFileSync(await csv.path(), 'utf8')).toContain(`${EX}ann`);
});

open(
  'Explain during a History read keeps the Off result separate from the demand plan',
  async ({ page }) => {
    await page.goto('/ui/query');
    await toolbarMode(page).selectOption('false');
    await run(page);
    const off = page
      .getByRole('region', { name: 'Results' })
      .getByText('no inferences', { exact: true });
    await expect(page.getByText(/^No results/).first()).toBeVisible();
    await expect(off).toBeVisible();

    await page.getByRole('button', { name: 'History', exact: true }).click();
    await toolbarMode(page).selectOption('demand');
    await toolbarProfile(page).selectOption('rdfs');
    let hold!: (route: Route) => void;
    const pending = new Promise<Route>((resolve) => (hold = resolve));
    await page.route(/\/query-reasoning\/sparql\?/, hold, { times: 1 });
    await run(page);
    const read = await pending;
    await expect(off).toBeVisible();
    await explain(page);
    await read.abort();
    const inspector = page.getByTestId('ql-rewrite-inspector');
    await expect(inspector).toContainText('Query-Time Reasoning Inspector');
    await toolbarProfile(page).selectOption('owl-ql');
    await expect(inspector).toContainText('Query-Time Reasoning Inspector');
    await page.getByRole('tab', { name: /^Table/ }).click();
    await expect(off).toBeVisible();
    await expect(inspector).toHaveCount(0);
    await expect(page.getByTestId('compare-off-btn')).toHaveCount(0);
  },
);

open('materialized and off send their values and leave the profile out', async ({ page }) => {
  await page.goto('/ui/query');
  await options(page).click();
  const mode = page.getByRole('combobox', { name: 'Reasoning', exact: true });
  await mode.selectOption('materialized');
  await page.keyboard.press('Escape');
  await expect(options(page)).toContainText('materialized');
  let url = await run(page);
  expect(url.searchParams.get('reasoning')).toBe('materialized');
  expect(url.searchParams.has('reasoningProfile')).toBe(false);
  await expect(page.getByText(/^No results/).first()).toBeVisible();
  await expect(page.locator('.badge.derivation')).toHaveCount(0);

  await options(page).click();
  await mode.selectOption('false');
  await page.keyboard.press('Escape');
  await expect(options(page)).toContainText('no inferences');
  url = await run(page);
  expect(url.searchParams.get('reasoning')).toBe('false');
});

open(
  'off leaves out a query-time default that the dataset default applies',
  async ({ page, request }) => {
    const set = await request.put('/$/reason/query-reasoning/query', {
      data: { default: 'demand', profile: 'rdfs' },
    });
    expect(set.ok(), await set.text()).toBe(true);
    try {
      await page.goto('/ui/query');
      let url = await run(page);
      expect(url.searchParams.has('reasoning')).toBe(false);
      await expect(grid(page)).toContainText('ex:ann');
      await expect(page.locator('.badge.derivation')).toContainText(/^demand · /);
      // An omitted profile used the dataset's RDFS default, even after a new selection.
      await toolbarMode(page).selectOption('demand');
      await toolbarProfile(page).selectOption('owl-ql');
      await expect(page.getByTestId('ql-rewrite-inspector')).toContainText(
        'Query-Time Reasoning Inspector',
      );
      await options(page).click();
      await page.getByRole('combobox', { name: 'Reasoning', exact: true }).selectOption('false');
      await page.keyboard.press('Escape');
      url = await run(page);
      expect(url.searchParams.get('reasoning')).toBe('false');
      await expect(page.getByText(/^No results/).first()).toBeVisible();
    } finally {
      const r = await request.delete('/$/reason/query-reasoning/query');
      expect(r.ok(), await r.text()).toBe(true);
    }
  },
);
