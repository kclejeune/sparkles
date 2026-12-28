// Facet histograms and Use in query (docs/specs/U11-linked-views.md, Phase 2) against the
// mock's `world` dataset (mock/world.mjs): 41 people with an age, a date joined, a city and
// an employer, whose facets the mock counts with the server's queries (mock/facets.mjs).
// The tests run A4 and the keyboard and phone parts of A10 in Explore, Apply to query from
// Explore and from the query page with the count of the applied query, Use in query from a
// selection made on a result's map, the selection shared by a result's views, and the empty
// state.

import { devices, expect as baseExpect, test, type Locator, type Page } from '@playwright/test';
import { expectNoSidewaysScroll } from '../phone';
import { expectKeyboardRing, facetPanel, facetSection } from '../helpers/explore';
import { editor, editorLineText, openAndRunQuery, resultsRegion, runQuery } from '../helpers/query';

test.describe.configure({ timeout: 90_000 });
test.use({ actionTimeout: 15_000 });

const expect = baseExpect.configure({ timeout: 15_000 });

const WORLD = 'http://example.org/world/';
const AMIRA = encodeURIComponent(`${WORLD}amira-haddad`);
const PREFIXES = `PREFIX ex: <${WORLD}>\n`;

async function openFacets(page: Page, iri = AMIRA) {
  await page.goto(`/ui/explore?ds=world&iri=${iri}`);
  await expect(page.getByText(/\d+ nodes, \d+ edges/)).toBeVisible();
  // the class of the selected entity is read with its properties
  await expect(page.getByRole('complementary', { name: 'Resource details' })).toContainText(
    'Person',
  );
  await page.keyboard.press('Shift+F');
  const panel = facetPanel(page);
  await expect(panel).toBeVisible();
  await expect(panel.getByTestId('facet')).toHaveCount(3);
  await expect(panel.getByRole('heading', { name: /Facets · 41 instances of/ })).toBeVisible();
  return panel;
}

const facet = (panel: Locator, local: string) => facetSection(panel, `${WORLD}${local}`);

/** The counts of a bar list, by label. */
async function bars(f: Locator): Promise<Record<string, number>> {
  const out: Record<string, number> = {};
  for (const b of await f.locator('button.val').all()) {
    const label = (await b.locator('.vlabel').innerText()).trim();
    out[label] = Number((await b.locator('.num').innerText()).replace(/,/g, ''));
  }
  return out;
}

const binTitles = (f: Locator) =>
  f.locator('.bin').evaluateAll((els) => els.map((e) => e.getAttribute('title')));

test('keyboard focus follows the histogram cursor and both range handles', async ({ page }) => {
  const age = facet(await openFacets(page), 'age');
  const hist = age.getByRole('group', { name: /age histogram/ });
  await expect(hist).toBeVisible();
  await age.getByRole('button', { name: /Remove the facet/ }).press('Tab');
  await page.keyboard.press('Home');
  await page.keyboard.press('ArrowRight');
  await expectKeyboardRing(hist, hist.locator('.bin').nth(1));
  await page.keyboard.press('Tab');
  await expectKeyboardRing(age.getByRole('slider', { name: /age from/ }));
  await expect(hist).toHaveCSS('outline-style', 'none');
  await page.keyboard.press('Tab');
  await expectKeyboardRing(age.getByRole('slider', { name: /age to/ }));
});

test('A4 and A10. Brushing ages with the keyboard filters the other facets, dims the graph and keeps its own counts', async ({
  page,
}) => {
  const panel = await openFacets(page);
  const age = facet(panel, 'age');
  const works = facet(panel, 'worksFor');
  await expect(age.locator('.bin').first()).toBeVisible();
  await expect(works.locator('button.val').first()).toBeVisible();
  const before = await binTitles(age);
  const allWorks = await bars(works);
  expect(Object.values(allWorks).reduce((a, b) => a + b, 0)).toBe(41);

  // the histogram's keys: Home, two bins right, then Shift with arrows brushes three more
  const hist = age.getByRole('group', { name: /age histogram/ });
  await hist.focus();
  await page.keyboard.press('Home');
  await page.keyboard.press('ArrowRight');
  await page.keyboard.press('ArrowRight');
  await page.keyboard.press('Shift+ArrowRight');
  await page.keyboard.press('Shift+ArrowRight');
  await page.keyboard.press('Shift+ArrowRight');
  const count = panel.getByTestId('facet-count');
  await expect(count).toContainText(/of 41 match/);
  const matching = Number((await count.locator('strong').innerText()).replace(/,/g, ''));
  expect(matching).toBeGreaterThan(0);
  expect(matching).toBeLessThan(41);
  // A4: the employer facet counts the brushed people, the age facet keeps its own counts
  await expect
    .poll(async () => Object.values(await bars(works)).reduce((a, b) => a + b, 0))
    .toBe(matching);
  expect(await binTitles(age)).toEqual(before);
  await expect(age.locator('.bin.in')).toHaveCount(4);
  // the handles say what the brush is
  const from = age.getByRole('slider', { name: /age from/ });
  await expect(from).toHaveAttribute('aria-valuenow', '2');
  await expect(from).toHaveAttribute('aria-valuetext', new RegExp(`${matching} entities`));
  // the drawn people outside the brush are dimmed through the shared selection
  const bar = page.getByRole('region', { name: 'Selection' });
  await expect(bar).toContainText('selected by the facets');
  await expect(page.locator('.wrap[data-muted]')).not.toHaveAttribute('data-muted', '0');
  // a handle moves with the arrows and widens the brush by a bin
  await from.focus();
  await page.keyboard.press('ArrowLeft');
  await expect(age.locator('.bin.in')).toHaveCount(5);
  // Escape on the histogram clears its brush, and the selection with it
  await hist.focus();
  await page.keyboard.press('Escape');
  await expect(age.locator('.bin.in')).toHaveCount(0);
  await expect(count).not.toContainText('match');
  await expect(bar).toHaveCount(0);
  await expect.poll(async () => bars(works)).toEqual(allWorks);
});

test('a bar list brushes by values, the table lists the bins, and Apply to query opens the query', async ({
  page,
}) => {
  const panel = await openFacets(page);
  const works = facet(panel, 'worksFor');
  const meridian = works.getByRole('button', { name: /Meridian Logistics/ });
  await meridian.click();
  await expect(meridian).toHaveAttribute('aria-pressed', 'true');
  const count = panel.getByTestId('facet-count');
  await expect(count).toContainText('24 of 41 match');
  // Space toggles a value as well
  const northgate = works.getByRole('button', { name: /Northgate Rail/ });
  await northgate.focus();
  await page.keyboard.press('Space');
  await expect(count).toContainText('28 of 41 match');
  await page.keyboard.press('Space');
  await expect(count).toContainText('24 of 41 match');
  // the table alternative of a histogram
  const age = facet(panel, 'age');
  await age.getByRole('button', { name: 'Table' }).click();
  const table = age.getByRole('table');
  await expect(table.getByRole('row')).not.toHaveCount(0);
  const counted = await table
    .locator('tbody td.num')
    .evaluateAll((els) => els.reduce((a, e) => a + Number(e.textContent!.replace(/,/g, '')), 0));
  expect(counted).toBe(24);
  // Apply to query opens a query for the people of the brush
  await panel.getByRole('button', { name: 'Apply to query' }).click();
  await expect(page).toHaveURL(/\/ui\/query/);
  const editor = page.locator('.cm-content');
  await expect(editor).toContainText('?entity a ');
  await expect(editor).toContainText('FILTER(?worksFor IN (<http://example.org/world/meridian>))');
  const run = page.getByRole('button', { name: /^Run\b/ });
  await expect(run.locator('.kbd')).toHaveCSS('font-size', '12px');
  await expect(run.locator('.kbd')).toHaveCSS('opacity', '1');
  await run.click();
  const results = page.getByRole('region', { name: 'Results' });
  await expect(results.getByRole('tab', { name: /Table/ })).toContainText('24');
});

test('A5 on the query page: the facets of a variable, Apply to query, and the count of the applied query', async ({
  page,
}) => {
  const text = `${PREFIXES}SELECT ?person ?city WHERE {\n  ?person a ex:Person ;\n    ex:livesIn ?city .\n}\nORDER BY ?person\n`;
  await openAndRunQuery(page, 'world', text);
  const results = resultsRegion(page);
  await expect(results.getByRole('grid')).toBeVisible();
  await results.getByRole('tab', { name: 'Facets' }).click();
  const panel = facetPanel(page);
  await expect(panel.getByRole('combobox', { name: /variable whose values/ })).toHaveValue(
    'person',
  );
  await expect(panel.getByRole('heading', { name: /41 values of \?person/ })).toBeVisible();
  const works = facet(panel, 'worksFor');
  await works.getByRole('button', { name: /Meridian Logistics/ }).click();
  const age = facet(panel, 'age');
  await age.getByRole('group', { name: /age histogram/ }).focus();
  await page.keyboard.press('Home');
  await page.keyboard.press('Shift+ArrowRight');
  await page.keyboard.press('Shift+ArrowRight');
  await page.keyboard.press('Shift+ArrowRight');
  await page.keyboard.press('Shift+ArrowRight');
  const count = panel.getByTestId('facet-count');
  await expect(count).toContainText(/of 41 match/);
  await page.waitForTimeout(400);
  const matching = Number((await count.locator('strong').innerText()).replace(/,/g, ''));
  // the people of the result the brushes keep become the selection, which the graph dims by
  const bar = page.getByRole('region', { name: 'Selection' });
  await expect(bar).toContainText('selected by the facets');
  await panel.getByRole('button', { name: 'Apply to query' }).click();
  await expect(editor(page)).toContainText('?person ex:worksFor ?worksFor .');
  await expect(editor(page)).toContainText('?person ex:age ?age .');
  await expect(editor(page)).toContainText('FILTER(?age >= ');
  await expect(editor(page)).toContainText(
    'FILTER(?worksFor IN (<http://example.org/world/meridian>))',
  );
  // the rest of the text is as it was
  const now = await editorLineText(page);
  expect(now.startsWith(`${PREFIXES}SELECT ?person ?city WHERE {`)).toBe(true);
  expect(now.trimEnd().endsWith('ORDER BY ?person')).toBe(true);
  // the selection stays when the Graph tab opens, and the graph dims what it does not hold
  await results.getByRole('tab', { name: 'Graph' }).click();
  await expect(bar).toContainText('selected by the facets');
  await expect(page.locator('.wrap[data-muted]')).not.toHaveAttribute('data-muted', '0');
  // the applied query counts what the panel said
  await runQuery(page);
  await expect(results.getByRole('tab', { name: /Table/ })).toContainText(String(matching));
});

test('the selection the brushes make never moves the facets to another column', async ({
  page,
}) => {
  // every row's ?q is Amira, so once a brush keeps her the ?q column holds the most
  // selected entities, yet the facets stay on ?p and keep their brush
  await openAndRunQuery(
    page,
    'world',
    `${PREFIXES}SELECT ?p ?q WHERE { ?p a ex:Person . BIND(ex:amira-haddad AS ?q) }`,
  );
  const results = resultsRegion(page);
  await expect(results.getByRole('grid')).toBeVisible();
  await results.getByRole('tab', { name: 'Facets' }).click();
  const panel = facetPanel(page);
  await expect(panel.getByRole('heading', { name: /41 values of \?p/ })).toBeVisible();
  const works = facet(panel, 'worksFor');
  await works.getByRole('button', { name: /Meridian Logistics/ }).click();
  const bar = page.getByRole('region', { name: 'Selection' });
  await expect(bar).toContainText('24 selected by the facets');
  await page.waitForTimeout(600);
  await expect(panel.getByRole('heading', { name: /41 values of \?p/ })).toBeVisible();
  await expect(panel.getByTestId('facet-count')).toContainText('24 of 41 match');
  await expect(bar).toContainText('24 selected by the facets');
});

test('a selection on a result map reaches its graph and becomes a VALUES block with Use in query', async ({
  page,
}) => {
  await openAndRunQuery(
    page,
    'world',
    `${PREFIXES}SELECT ?person ?city WHERE { ?person a ex:Person ; ex:livesIn ?city }`,
  );
  const results = resultsRegion(page);
  await expect(results.getByRole('grid')).toBeVisible();
  await results.getByRole('tab', { name: 'Map' }).click();
  const arcmap = page.locator('.arcmap');
  await expect(arcmap).toHaveAttribute('data-loading', 'false');
  await arcmap.locator('details.list summary').click();
  await arcmap.getByRole('list', { name: 'Markers in view' }).getByRole('button').first().click();
  const bar = page.getByRole('region', { name: 'Selection' });
  await expect(bar).toContainText('selected by the map');
  const size = Number(await bar.getAttribute('data-size'));
  // the selection stays when the Graph tab opens, and the graph dims what it does not hold
  await results.getByRole('tab', { name: 'Graph' }).click();
  await expect(bar).toContainText(`${size} selected by the map`);
  // Use in query writes the selected entities as VALUES on the chosen variable
  const as = bar.getByRole('combobox', { name: /variable of the VALUES block/ });
  // the variable follows the column that holds the selection until the person picks one,
  // and follows it again once the selection is cleared
  const first = await as.inputValue();
  const other = first === 'person' ? 'city' : 'person';
  await as.selectOption(other);
  await bar.getByRole('button', { name: 'Clear' }).click();
  await expect(bar).toHaveCount(0);
  await results.getByRole('tab', { name: 'Map' }).click();
  await arcmap.locator('details.list summary').click();
  await arcmap.getByRole('list', { name: 'Markers in view' }).getByRole('button').first().click();
  await expect(bar).toContainText('selected by the map');
  await expect(as).toHaveValue(first);
  await results.getByRole('tab', { name: 'Graph' }).click();
  await as.selectOption('person');
  await bar.getByRole('button', { name: 'Use in query' }).click();
  await expect(editor(page)).toContainText('VALUES ?person {');
  await expect(page.getByText(/Added VALUES \?person with/)).toBeVisible();
  // a new run starts without a selection
  await runQuery(page);
  await expect(results.getByRole('grid').or(results.locator('.gcanvas'))).toBeVisible();
  await expect(bar).toHaveCount(0);
});

async function runWorld(page: Page, query: string) {
  await openAndRunQuery(page, 'world', `${PREFIXES}${query}`);
  const results = resultsRegion(page);
  await expect(results.getByRole('grid').or(results.locator('.gcanvas'))).toBeVisible();
  return results;
}

test('a selection of entities the WebGL view does not draw dims all of it', async ({ page }) => {
  // the graph draws the cities of ?c1 and ?c2, while the facets count ?person
  const results = await runWorld(
    page,
    'SELECT ?c1 ?c2 ?k ?person WHERE { ?person a ex:Person ; ex:livesIn ?c1 . BIND(?c1 AS ?c2) BIND(1 AS ?k) }',
  );
  await results.getByRole('tab', { name: 'Facets' }).click();
  const panel = facetPanel(page);
  await panel.getByRole('combobox', { name: /variable whose values/ }).selectOption('person');
  await expect(panel.getByRole('heading', { name: /41 values of \?person/ })).toBeVisible();
  await facet(panel, 'worksFor')
    .getByRole('button', { name: /Meridian Logistics/ })
    .click();
  const bar = page.getByRole('region', { name: 'Selection' });
  await expect(bar).toContainText('24 selected by the facets');
  await results.getByRole('tab', { name: 'Graph' }).click();
  await page.getByRole('combobox', { name: 'Renderer' }).selectOption('webgl');
  const overlay = page.locator('.lg-overlay');
  await expect(overlay).toHaveAttribute('data-near-marks', 'true');
  await expect(overlay).toHaveAttribute('data-near', '0');
});

test("Clear ends the WebGL view's own selection", async ({ page }) => {
  const results = await runWorld(
    page,
    'SELECT ?person ?city WHERE { ?person a ex:Person ; ex:livesIn ?city }',
  );
  await results.getByRole('tab', { name: 'Graph' }).click();
  await page.getByRole('combobox', { name: 'Renderer' }).selectOption('webgl');
  const overlay = page.locator('.lg-overlay');
  await expect(overlay).toHaveAttribute('data-selected', '');
  // a node picked in the list of drawn nodes is the view's selection
  await page.getByRole('button', { name: 'List' }).click();
  await page.getByRole('table', { name: 'Drawn nodes' }).locator('button.name').first().click();
  await page.getByRole('button', { name: 'List' }).click();
  await expect(overlay).not.toHaveAttribute('data-selected', '');
  // a selection made on the map, then cleared, takes it away
  await results.getByRole('tab', { name: 'Map' }).click();
  const arcmap = page.locator('.arcmap');
  await expect(arcmap).toHaveAttribute('data-loading', 'false');
  await arcmap.locator('details.list summary').click();
  await arcmap.getByRole('list', { name: 'Markers in view' }).getByRole('button').first().click();
  const bar = page.getByRole('region', { name: 'Selection' });
  await expect(bar).toContainText('selected by the map');
  await bar.getByRole('button', { name: 'Clear' }).click();
  await results.getByRole('tab', { name: 'Graph' }).click();
  await expect(page.locator('.lg-overlay')).toHaveAttribute('data-selected', '');
  await expect(page.locator('.lg-overlay')).toHaveAttribute('data-near', '');
});

test('a set without literal properties says so', async ({ page }) => {
  await page.goto(`/ui/explore?ds=world&iri=${encodeURIComponent(`${WORLD}dubai`)}`);
  await expect(page.getByText(/\d+ nodes, \d+ edges/)).toBeVisible();
  await expect(page.getByRole('complementary', { name: 'Resource details' })).toContainText('City');
  await page.getByRole('button', { name: 'Facets' }).click();
  const panel = page.getByTestId('facet-panel');
  // the set picker offers the class and the drawn entities; the cities have only labels
  // and geometries, which make no facets
  const sets = panel.getByRole('combobox', { name: 'Count' });
  const labels = await sets.locator('option').allInnerTexts();
  await sets.selectOption({ label: labels.find((o) => o.startsWith('Instances of'))! });
  await expect(panel).toContainText('These entities have no literal properties to facet.');
  await page.keyboard.press('Shift+F');
  await expect(panel).toHaveCount(0);
});

test.describe('at 390 px', () => {
  const { defaultBrowserType: _ignored, ...iphone } = devices['iPhone 12'];
  test.use(iphone);
  test('A10. the facets are brushed with taps, without sideways scrolling', async ({ page }) => {
    await page.goto(`/ui/explore?ds=world&iri=${AMIRA}&facets=1`);
    const panel = page.getByTestId('facet-panel');
    await expect(panel.getByTestId('facet')).toHaveCount(3);
    const works = facet(panel, 'worksFor');
    const meridian = works.getByRole('button', { name: /Meridian Logistics/ });
    await meridian.scrollIntoViewIfNeeded();
    const box = (await meridian.boundingBox())!;
    expect(box.height).toBeGreaterThanOrEqual(44);
    await meridian.tap();
    await expect(panel.getByTestId('facet-count')).toContainText('24 of 41 match');
    // a handle is a 44 px target that a drag moves
    const age = facet(panel, 'age');
    const handle = age.getByRole('slider', { name: /age to/ });
    await handle.scrollIntoViewIfNeeded();
    const hb = (await handle.boundingBox())!;
    expect(hb.width).toBeGreaterThanOrEqual(22);
    const track = (await age.locator('.track').boundingBox())!;
    await page.mouse.move(hb.x + hb.width / 2, hb.y + hb.height / 2);
    await page.mouse.down();
    await page.mouse.move(track.x + track.width * 0.5, hb.y + hb.height / 2, { steps: 5 });
    await page.mouse.up();
    await expect(age.locator('.bin.in').first()).toBeVisible();
    await expect(panel.getByTestId('facet-count')).toContainText(/of 41 match/);
    await expectNoSidewaysScroll(page, 'Explore with the facets');
  });

  test('The facets are a full-screen tab beside the graph and the map, over one selection bar', async ({
    page,
  }) => {
    await page.goto(`/ui/explore?ds=world&iri=${AMIRA}`);
    await expect(page.getByRole('button', { name: 'Graph', exact: true })).toBeVisible();
    await expect(page.getByRole('tablist', { name: 'Views of the entities' })).toHaveCount(0);
    await page.getByRole('button', { name: 'Facets', exact: true }).tap();
    const tabs = page.getByRole('tablist', { name: 'Views of the entities' });
    const tab = (name: string) => tabs.getByRole('tab', { name });
    await expect(tab('Facets')).toHaveAttribute('aria-selected', 'true');
    await expect(tab('Facets')).toBeFocused();
    for (const name of ['Graph', 'Map', 'Facets'])
      expect((await tab(name).boundingBox())!.height).toBeGreaterThanOrEqual(44);
    // the tab takes the screen below the page's heads: the graph and the details are away
    const panel = page.getByTestId('facet-panel');
    await expect(panel.getByTestId('facet')).toHaveCount(3);
    const screen = page.viewportSize()!;
    const main = (await page.getByRole('main').boundingBox())!;
    const bottom = async () => {
      const b = (await panel.boundingBox())!;
      return b.y + b.height;
    };
    expect((await panel.boundingBox())!.width).toBe(screen.width);
    expect(Math.abs((await bottom()) - (main.y + main.height))).toBeLessThanOrEqual(1);
    await expect(page.locator('#view-canvas')).toBeHidden();
    await expect(page.getByRole('complementary', { name: 'Resource details' })).toBeHidden();

    // a brush selects, and the bar sits at the bottom of every tab
    await facet(panel, 'worksFor')
      .getByRole('button', { name: /Meridian Logistics/ })
      .tap();
    await expect(panel.getByTestId('facet-count')).toContainText('24 of 41 match');
    const bar = page.getByRole('region', { name: 'Selection' });
    await expect(bar).toContainText('selected by the facets');
    const atBottom = async () => {
      const b = (await bar.boundingBox())!;
      expect(Math.abs(b.y + b.height - (main.y + main.height))).toBeLessThanOrEqual(1);
      expect(await bottom().catch(() => 0)).toBeLessThanOrEqual(b.y + 1);
    };
    await atBottom();
    const said = await bar.locator('.what').innerText();
    await tab('Graph').tap();
    await expect(page.locator('#view-canvas')).toBeVisible();
    await expect(panel).toBeHidden();
    await expect(bar.locator('.what')).toHaveText(said);
    const g = (await bar.boundingBox())!;
    expect(Math.abs(g.y + g.height - (main.y + main.height))).toBeLessThanOrEqual(1);
    await expectNoSidewaysScroll(page, 'the graph tab beside the facets');
    await tab('Map').tap();
    await expect(page.locator('.graphmap')).toBeVisible();
    await expect(tab('Map')).toHaveAttribute('aria-selected', 'true');
    // the brush is kept, and an arrow key moves between the tabs
    await tab('Map').press('ArrowRight');
    await expect(tab('Facets')).toBeFocused();
    await expect(panel.getByTestId('facet-count')).toContainText('24 of 41 match');
    await expectNoSidewaysScroll(page, 'the facets tab');
    // closing the facets clears their brush and gives the toolbar back
    await panel.getByRole('button', { name: 'Close the facets' }).tap();
    await expect(tabs).toHaveCount(0);
    await expect(bar).toHaveCount(0);
    await expect(page.getByRole('button', { name: 'Facets', exact: true })).toBeFocused();
  });
});

test('the facets count with the shared reasoning mode', async ({ page }) => {
  const sent: URLSearchParams[] = [];
  page.on('request', (r) => {
    const u = new URL(r.url());
    if (u.pathname.endsWith('/api/v1/datasets/world/graph/facets')) sent.push(u.searchParams);
  });
  const panel = await openFacets(page);
  expect(sent.every((p) => !p.has('reasoning'))).toBe(true);
  const mode = panel.getByRole('combobox', { name: 'Reasoning for facets' });
  await mode.selectOption('demand');
  await panel.getByRole('combobox', { name: 'Rules for facets' }).selectOption('rdfs');
  await expect
    .poll(() => [sent.at(-1)?.get('reasoning'), sent.at(-1)?.get('reasoningProfile')])
    .toEqual(['demand', 'rdfs']);
  await mode.selectOption('false');
  await expect.poll(() => sent.at(-1)?.get('reasoning')).toBe('false');
  expect(sent.at(-1)?.has('reasoningProfile')).toBe(false);
  // the Query and GraphQL pages read with the same mode
  await page.goto('/ui/query?ds=world');
  await page.getByRole('button', { name: /^Options/ }).click();
  await expect(page.getByRole('combobox', { name: 'Reasoning', exact: true })).toHaveValue('false');
  await page.goto('/ui/graphql?ds=world');
  await expect(page.getByRole('combobox', { name: 'Reasoning', exact: true })).toHaveValue('false');
});
