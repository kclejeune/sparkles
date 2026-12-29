// The README's screenshots of branches, of the agent pages and of the Explore overview
// grouped by the GraphRAG communities, in the dark theme, against
// the mock backend that playwright.screenshots-mock.config.ts starts. The SKOS editing forms
// use a `thesaurus` dataset and the SKOS layouts of mock/forms.mjs. The `org` dataset
// gets a branch whose changes clash with main, so that the dataset page shows branches and
// the commit graph and the merge page shows conflicts. The Ask thread runs the scripted
// pipeline of mock/assistant.mjs on its page, docked on the Query page and on a Browse
// page, and a handoff link stands in for an agent's
// `share_query`. The maps of relations, the communities, the Pattern pane, the diff graph
// and the path finder on a query's graph use the `world` showcase dataset of
// mock/world.mjs. The model configuration form uses the declared configuration of
// mock/models.mjs, and the Notifications section the declared channels of
// mock/notifications.mjs. The ontology editor uses the `uni` dataset of mock/ontology.mjs, and the
// thesaurus editor the `thes` dataset of mock/skos.mjs. Run
// with `mise run docs:screenshots`.

import { test as base, expect, type APIRequestContext, type Page } from '@playwright/test';
import { encodeHandoff } from '../../src/lib/handoff';
import { ontologyUrl } from '../helpers/workbench';
import { seedLayout, settle, shoot, shotPath, type ShotTheme } from '../shoot';
import { worldFlights } from '../../mock/world.mjs';

const DATASET = 'org';
const PREFIXES = `PREFIX ex: <http://example.org/ontology#>
PREFIX res: <http://example.org/resource/>
PREFIX foaf: <http://xmlns.com/foaf/0.1/>
PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
`;

const test = base.extend({
  page: async ({ page, colorScheme }, use) => {
    const theme: ShotTheme = colorScheme === 'light' ? 'light' : 'dark';
    await page.addInitScript(
      ({ ds, t }) => {
        localStorage.setItem('sparkles.theme', t);
        localStorage.setItem('sparkles.dataset', ds);
        localStorage.removeItem('sparkles.queryTabs');
      },
      { ds: DATASET, t: theme },
    );
    await use(page);
  },
});

test.describe.configure({ mode: 'serial' });

const update = (request: APIRequestContext, target: string, sparql: string, message: string) =>
  request
    .post(`/${target}/update`, {
      headers: {
        'Content-Type': 'application/sparql-update',
        'Sparkles-Commit-Message': message,
      },
      data: PREFIXES + sparql,
    })
    .then((r) => expect(r.ok(), `update on ${target}`).toBe(true));

const history = (page: Page) =>
  page.locator('section.panel', {
    has: page.getByRole('heading', { name: 'History', exact: true }),
  });

test.beforeAll(async ({ request }) => {
  // a branch that was merged back, and one whose changes clash with main's (seeded once
  // across the dark and light projects)
  const existing = await request.get(`/api/v1/datasets/${DATASET}/branches`);
  if (existing.ok()) {
    const body = (await existing.json()) as { branches?: { name: string }[] };
    if (body.branches?.some((b) => b.name === 'reorg-2027')) return;
  }
  const branch = (name: string, note: string) =>
    request
      .post(`/api/v1/datasets/${DATASET}/branches`, { data: { name, note } })
      .then((r) => expect(r.status()).toBe(201));
  await branch('onboarding', 'new starters for November');
  await update(
    request,
    `${DATASET}@onboarding`,
    'INSERT DATA { res:noor a ex:Person ; foaf:name "Noor Haddad"@en ; ex:memberOf res:platform }',
    'Add Noor to the platform team',
  );
  await update(
    request,
    `${DATASET}@onboarding`,
    'INSERT DATA { GRAPH <https://example.org/hr> { res:noor ex:startDate "2026-11-02"^^xsd:date } }',
    "Record Noor's start date",
  );
  const merged = await request.post(`/api/v1/datasets/${DATASET}/merge`, {
    data: { source: 'onboarding' },
  });
  expect(merged.ok()).toBe(true);

  await branch('reorg-2027', 'team changes for next year');
  await update(
    request,
    `${DATASET}@reorg-2027`,
    'DELETE DATA { res:lea ex:memberOf res:checkout } ; INSERT DATA { res:lea ex:memberOf res:payments }',
    'Move Lea to the payments team',
  );
  await update(
    request,
    `${DATASET}@reorg-2027`,
    'INSERT DATA { res:risk a ex:Team ; rdfs:label "Risk team"@en . res:kai ex:memberOf res:risk }',
    'Start a risk team with Kai',
  );
  await update(
    request,
    `${DATASET}@reorg-2027`,
    'DELETE DATA { GRAPH <https://example.org/hr> { res:kai ex:startDate "2026-03-02"^^xsd:date } } ; INSERT DATA { GRAPH <https://example.org/hr> { res:kai ex:startDate "2026-03-16"^^xsd:date } }',
    "Correct Kai's start date",
  );
  await update(
    request,
    DATASET,
    'DELETE DATA { res:lea ex:memberOf res:checkout } ; INSERT DATA { res:lea ex:memberOf res:platform }',
    'Lea joins the platform team',
  );
  await update(
    request,
    DATASET,
    'DELETE DATA { GRAPH <https://example.org/hr> { res:kai ex:startDate "2026-03-02"^^xsd:date } } ; INSERT DATA { GRAPH <https://example.org/hr> { res:kai ex:startDate "2026-03-09"^^xsd:date } }',
    "Fix Kai's start date from the contract",
  );
});

test('branches', async ({ page }) => {
  await page.goto(`/ui/datasets/${DATASET}?tab=data`);
  const panel = page.getByRole('region', { name: 'Branches' });
  await expect(panel.getByRole('row').filter({ hasText: 'reorg-2027' })).toBeVisible({
    timeout: 30_000,
  });
  const toggle = history(page).getByRole('button', { name: 'Graph', exact: true });
  await toggle.click();
  await expect(toggle).toHaveAttribute('aria-pressed', 'true');
  await expect(history(page)).toContainText('commits of');
  await panel.evaluate((el) => el.scrollIntoView({ block: 'start' }));
  await page.mouse.wheel(0, -16);
  await shoot(page, 'branches');
});

test('merge', async ({ page }) => {
  await page.goto(`/ui/datasets/${DATASET}/merge?source=reorg-2027&target=main`);
  const conflicts = page.getByRole('region', { name: 'Conflicts' });
  await expect(conflicts).toContainText('2 conflicts still open', { timeout: 30_000 });
  // one conflict resolved, so the page shows a choice and the changes it makes
  await page
    .getByRole('radiogroup', { name: /^Take for \S*lea\b/ })
    .getByRole('radio', { name: 'Theirs' })
    .click();
  await expect(conflicts).toContainText('1 conflict still open');
  await shoot(page, 'merge');
});

async function runMode(page: Page) {
  await page.addInitScript(() =>
    localStorage.setItem('sparkles.askPrefs.local', JSON.stringify({ mode: 'run' })),
  );
}

async function ask(scope: ReturnType<Page['getByRole']>, question: string) {
  await scope.getByRole('textbox', { name: 'Question' }).fill(question);
  await scope.getByRole('textbox', { name: 'Question' }).press('Enter');
}

test('ask-steps', async ({ page }) => {
  // the mock holds this ask before its summary, so the turn shows its step and Stop
  await page.route(`**/api/v1/datasets/${DATASET}/ai/asks`, (route) =>
    route.continue({
      postData: JSON.stringify({ ...route.request().postDataJSON(), hold: 'summary' }),
    }),
  );
  await runMode(page);
  await page.goto(`/ui/query?ds=${DATASET}`);
  await page.getByRole('button', { name: 'Ask', exact: true }).click({ timeout: 30_000 });
  const drawer = page.getByRole('complementary', { name: 'Ask' });
  await ask(drawer, 'Who is in the payments team?');
  await expect(drawer.getByRole('status')).toContainText('Summarizing');
  await expect(page.getByRole('grid')).toContainText('Kai Ito');
  await shoot(page, 'ask-steps', { spinners: 1 });
});

test('ask-answer', async ({ page }) => {
  await runMode(page);
  await page.goto(`/ui/ask?ds=${DATASET}`);
  const thread = page.getByRole('region', { name: 'Thread' });
  await ask(thread, 'Who is in the payments team?');
  const turn = thread.getByRole('article', { name: 'Who is in the payments team?' });
  await expect(turn.getByRole('group', { name: 'Feedback' })).toBeVisible({ timeout: 30_000 });
  await turn.getByRole('button', { name: /^Query/ }).click();
  await turn.getByRole('button', { name: 'Citation [1]' }).click();
  await expect(turn.getByText('Cited rows', { exact: true })).toBeVisible();
  await expect(turn.locator('blockquote').first()).toBeVisible();
  await shoot(page, 'ask-answer');
});

test('ask-drawer', async ({ page, request }) => {
  expect(
    (
      await request.put('/api/v1/datasets/uni/settings/assistant', {
        data: { enabled: true, send: 'rows' },
      })
    ).ok(),
  ).toBe(true);
  try {
    await runMode(page);
    await page.goto(
      `/ui/browse?ds=uni&iri=${encodeURIComponent('http://example.org/uni#Professor')}`,
    );
    await expect(page.locator('h1.term-title')).toBeVisible({ timeout: 30_000 });
    await page.locator('h1.term-title').click();
    await page.keyboard.press('Shift+A');
    const drawer = page.getByRole('complementary', { name: 'Ask' });
    // the empty thread offers questions about the class it carries as context
    await expect(
      drawer
        .getByRole('group', { name: 'Suggested questions' })
        .getByRole('button', { name: 'What are its subclasses?' }),
    ).toBeVisible();
    await shoot(page, 'ask-drawer');
  } finally {
    await request.put('/api/v1/datasets/uni/settings/assistant', { data: {} });
  }
});

test('handoff', async ({ page }) => {
  const handoff = encodeHandoff({
    dataset: DATASET,
    question: 'Who is on the payments team, and since when?',
    query: `${PREFIXES.split('\n').slice(0, 3).join('\n')}
SELECT ?person ?name ?since WHERE {
  ?person ex:memberOf res:payments ;
          foaf:name ?name .
  OPTIONAL { GRAPH <https://example.org/hr> { ?person ex:startDate ?since } }
}
ORDER BY ?since`,
    explanation:
      'Finds the members of the payments team with their names, and their start dates from the HR graph where it has one.',
    assumptions: ['"payments team" = res:payments', '"since" = the start date in the HR graph'],
  });
  await page.goto(`/ui/query?ds=${DATASET}#ask=${handoff}`);
  const header = page.getByRole('region', { name: 'Question' });
  await expect(header.getByRole('list', { name: 'Terms used' })).toContainText('ex:startDate', {
    timeout: 30_000,
  });
  await shoot(page, 'handoff');
});

test('memory', async ({ page }) => {
  await page.goto(`/ui/memory?ds=${DATASET}`);
  await expect(page.getByRole('region', { name: 'Agents' })).toContainText('agent-7', {
    timeout: 30_000,
  });
  await page
    .getByRole('search', { name: 'Search memory' })
    .getByRole('searchbox', { name: 'Search memory' })
    .fill('payments team');
  await page.keyboard.press('Enter');
  const search = page.getByRole('region', { name: 'Memory search results' });
  await expect(search.getByRole('region', { name: /Facts about/ }).first()).toBeVisible();
  await shoot(page, 'memory');
});

test('memory-facts', async ({ page }) => {
  // what memory holds about one person, as cards with their provenance, and the history of
  // the facts that were superseded
  await page.goto(
    `/ui/explore?ds=${DATASET}&iri=${encodeURIComponent('http://example.org/resource/ana')}&view=memory`,
  );
  const memory = page.getByLabel('Memory', { exact: true });
  await expect(memory.getByRole('article', { name: 'ex:memberOf' })).toContainText('agent-7', {
    timeout: 30_000,
  });
  const history = memory.getByRole('list', { name: 'History' });
  await expect(history).toContainText('res:platform');
  await history.scrollIntoViewIfNeeded();
  await shoot(page, 'memory-facts');
});

test('memory-matches', async ({ page }) => {
  const EV = 'urn:x-sparkles:evidence:';
  const EX = 'http://example.org/ontology#';
  const RES = 'http://example.org/resource/';
  const CRM = 'http://crm.example.org/record/';
  const FOAF = 'http://xmlns.com/foaf/0.1/';
  const RDFS = 'http://www.w3.org/2000/01/rdf-schema#';
  const SKOS = 'http://www.w3.org/2004/02/skos/core#';
  const uri = (value: string) => ({ type: 'uri', value });
  const lit = (value: string) => ({ type: 'literal', value });

  await page.route(
    (url) =>
      url.pathname === `/api/v1/datasets/${DATASET}/settings/evidence` ||
      url.pathname === `/${DATASET}/sparql`,
    async (route) => {
      const req = route.request();
      const url = new URL(req.url());
      if (url.pathname === `/api/v1/datasets/${DATASET}/settings/evidence`) {
        return route.fulfill({
          json: {
            settings: {
              enabled: true,
              matchingPolicies: {
                'people-identity': {
                  version: 2,
                  boundary: [`${EV}proposals/crm`, `${EV}proposals/hr`],
                  decisions: `${EV}decisions/people-identity`,
                },
              },
            },
          },
        });
      }
      const body = req.postData() ?? url.searchParams.get('query') ?? '';
      if (body.includes('ev:IdentityProposal')) {
        return route.fulfill({
          json: {
            queryType: 'SELECT',
            vars: [
              'proposal',
              'digest',
              'g',
              'preferred',
              'method',
              'version',
              'by',
              'decision',
              'disposition',
              'entities',
            ],
            rows: [
              [
                uri(`${EV}proposal/ana-hr-crm`),
                lit('sha256:9f24a0d1c8b7'),
                uri(`${EV}proposals/crm`),
                uri(`${RES}ana`),
                lit('blocking-email-name'),
                lit('1.2'),
                lit('service:entity-matcher'),
                null,
                null,
                lit(`${RES}ana ${CRM}ana-lima`),
              ],
              [
                uri(`${EV}proposal/atlas-org-crm`),
                lit('sha256:41c8e2ab3019'),
                uri(`${EV}proposals/hr`),
                uri(`${RES}atlas`),
                lit('trigram-org-name'),
                lit('1.2'),
                lit('service:entity-matcher'),
                uri(`${EV}decision/atlas-defer-1`),
                uri(`${EV}NeedsEvidence`),
                lit(`${RES}atlas ${CRM}atlas-foundation`),
              ],
            ],
            meta: { commit: 4, totalRows: 2, status: 'complete' },
          },
        });
      }
      if (body.includes(`${CRM}ana-lima`) || body.includes(`${CRM}atlas-foundation`)) {
        const gCrm = uri(`${EV}graph/crm`);
        const gHr = uri(`${EV}graph/hr`);
        return route.fulfill({
          json: {
            queryType: 'SELECT',
            vars: ['s', 'p', 'o', 'g'],
            rows: [
              [uri(`${RES}ana`), uri(`${RDFS}label`), lit('Ana Lima'), gHr],
              [uri(`${RES}ana`), uri(`${SKOS}altLabel`), lit('A. Lima'), gHr],
              [uri(`${RES}ana`), uri(`${FOAF}mbox`), lit('ana.lima@example.org'), gHr],
              [uri(`${RES}ana`), uri(`${EX}memberOf`), uri(`${RES}payments`), gHr],
              [uri(`${RES}ana`), uri(`${EX}location`), lit('Lisbon'), gHr],
              [uri(`${RES}ana`), uri(`${EX}role`), lit('Staff Engineer'), gHr],
              [uri(`${CRM}ana-lima`), uri(`${RDFS}label`), lit('Ana Lima'), gCrm],
              [uri(`${CRM}ana-lima`), uri(`${FOAF}mbox`), lit('ana.lima@example.org'), gCrm],
              [uri(`${CRM}ana-lima`), uri(`${EX}memberOf`), uri(`${RES}payments`), gCrm],
              [uri(`${CRM}ana-lima`), uri(`${EX}location`), lit('Lisbon'), gCrm],
              [uri(`${CRM}ana-lima`), uri(`${EX}role`), lit('Principal Engineer'), gCrm],
              [uri(`${RES}atlas`), uri(`${RDFS}label`), lit('Atlas Open Data'), gHr],
              [uri(`${RES}atlas`), uri(`${EX}domain`), lit('atlasopendata.org'), gHr],
              [uri(`${RES}atlas`), uri(`${EX}city`), lit('Zurich'), gHr],
              [
                uri(`${CRM}atlas-foundation`),
                uri(`${RDFS}label`),
                lit('Atlas Data Foundation'),
                gCrm,
              ],
              [uri(`${CRM}atlas-foundation`), uri(`${EX}domain`), lit('atlasopendata.org'), gCrm],
              [uri(`${CRM}atlas-foundation`), uri(`${EX}city`), lit('Basel'), gCrm],
            ],
            meta: { commit: 4, totalRows: 17, status: 'complete' },
          },
        });
      }
      return route.fallback();
    },
  );

  await page.goto(`/ui/memory?ds=${DATASET}&tab=matches`);
  const matches = page.getByRole('region', { name: 'Entity matches' });
  const anaCard = matches.getByRole('article', { name: 'Possible match: Ana Lima' });
  await expect(anaCard).toBeVisible({ timeout: 30_000 });
  await expect(anaCard).toContainText('4 of 5 shared attributes agree');
  await expect(anaCard.getByRole('button', { name: 'Accept match' })).toBeVisible();
  await expect(
    matches.getByRole('article', { name: /Possible match: Atlas Open Data/ }),
  ).toBeVisible();
  await shoot(page, 'memory-matches');
});

test('communities-map', async ({ page }) => {
  // the hierarchy of `world`'s GraphRAG communities as a treemap, with a report below it
  await page.goto('/ui/datasets/world?tab=communities');
  const panel = page.getByTestId('communities');
  await panel
    .getByRole('group', { name: 'Hierarchy view' })
    .getByRole('button', { name: 'Map' })
    .click();
  const map = panel.getByRole('group', { name: 'Community map' });
  await expect(map).toBeVisible({ timeout: 30_000 });
  // a parent's title strip is the part of its box its children leave free
  await map.getByRole('button', { name: /^Gulf head office/ }).click({ position: { x: 10, y: 8 } });
  await expect(panel.getByRole('heading', { name: 'Gulf head office' })).toBeVisible();
  await shoot(page, 'communities-map');
});

test('time-slider', async ({ page }) => {
  // the last two commits of main moved Lea to the platform team and corrected Kai's date
  const query = `PREFIX ex: <http://example.org/ontology#>
PREFIX res: <http://example.org/resource/>
PREFIX foaf: <http://xmlns.com/foaf/0.1/>
SELECT ?name ?team WHERE {
  VALUES ?person { res:lea res:kai res:noor }
  ?person foaf:name ?name ; ex:memberOf ?team .
} ORDER BY ?name`;
  await page.addInitScript(
    ([q]) =>
      localStorage.setItem(
        'sparkles.queryTabs',
        JSON.stringify({ tabs: [{ id: 't1', title: 'Team members', query: q }], active: 't1' }),
      ),
    [query],
  );
  await page.goto(`/ui/query?ds=${DATASET}`);
  await page.getByRole('button', { name: /^Run/ }).click();
  await expect(page.getByRole('grid')).toBeVisible({ timeout: 30_000 });
  await page.getByRole('button', { name: 'History', exact: true }).click();
  const slider = page.getByRole('region', { name: 'History time slider' });
  const right = slider.getByRole('slider', { name: /^(Commit|Compared to)$/ });
  await right.focus();
  await page.keyboard.press('c');
  const left = slider.getByRole('slider', { name: 'Compared from' });
  await left.focus();
  await page.keyboard.press('ArrowLeft');
  await expect(page.getByRole('grid').getByRole('gridcell', { name: 'removed' })).not.toHaveCount(
    0,
  );
  await shoot(page, 'time-slider');
});

test('time-slider-graph', async ({ page }) => {
  await page.goto(
    `/ui/explore?ds=${DATASET}&iri=${encodeURIComponent('http://example.org/resource/lea')}`,
  );
  await expect(page.locator('.wrap[data-graph]')).toBeVisible({ timeout: 30_000 });
  await page.getByRole('button', { name: 'Graph history' }).click();
  const bar = page.getByRole('region', { name: 'Graph history time slider' });
  await bar.getByRole('slider', { name: /^(Commit|Compared to)$/ }).focus();
  await page.keyboard.press('c');
  await bar.getByRole('slider', { name: 'Compared from' }).focus();
  await page.keyboard.press('ArrowLeft');
  await expect(bar.getByRole('status')).toContainText('added', { timeout: 30_000 });
  await shoot(page, 'time-slider-graph');
});

// the mock's `world` dataset (mock/world.mjs): a freight company with its head office in
// Dubai, its offices, partners and people around the world, and routes between cities
const WORLD = 'http://example.org/world/';

test('map-arcs', async ({ page }) => {
  await page.goto(`/ui/explore?ds=world&iri=${encodeURIComponent(`${WORLD}meridian`)}`);
  await expect(page.getByText(/\d+ nodes, \d+ edges/)).toBeVisible({ timeout: 30_000 });
  await page
    .getByRole('group', { name: 'Show the graph as' })
    .getByRole('button', { name: 'Map' })
    .click();
  const arcmap = page.locator('.arcmap');
  await expect(arcmap).toHaveAttribute('data-loading', 'false', { timeout: 30_000 });
  const region = page.getByRole('region', { name: 'Graph map' });
  await expect(region).toHaveAttribute('data-state', 'ready');
  await shoot(page, 'map-arcs');
});

test('result-arcs', async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem('sparkles.dataset', 'world'));
  const query = `PREFIX ex: <${WORLD}>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
SELECT ?label ?from ?to WHERE {
  ?route a ex:Route ; rdfs:label ?label ; ex:fromGeom ?from ; ex:toGeom ?to .
} ORDER BY ?label`;
  await page.addInitScript(
    ([q]) =>
      localStorage.setItem(
        'sparkles.queryTabs',
        JSON.stringify({ tabs: [{ id: 't1', title: 'Routes', query: q }], active: 't1' }),
      ),
    [query],
  );
  await page.goto('/ui/query?ds=world');
  // a short editor, so the map has room
  const top = (await page.locator('.cm-editor').boundingBox())!.y;
  const split = (await page.getByRole('separator', { name: 'Resize editor' }).boundingBox())!;
  await page.mouse.move(split.x + split.width / 2, split.y + split.height / 2);
  await page.mouse.down();
  await page.mouse.move(split.x + split.width / 2, top + 150, { steps: 5 });
  await page.mouse.up();
  await page.getByRole('button', { name: /^Run/ }).click();
  const results = page.getByRole('region', { name: 'Results' });
  await expect(results.getByRole('grid')).toBeVisible({ timeout: 30_000 });
  await results.getByRole('tab', { name: 'Map' }).click();
  await results.getByRole('button', { name: 'Arcs' }).click();
  await results.getByLabel('Column that labels the arcs').selectOption('label');
  const arcmap = page.locator('.arcmap');
  await expect(arcmap).toHaveAttribute('data-loading', 'false', { timeout: 30_000 });
  await expect(page.getByRole('region', { name: 'Result arcs' })).toHaveAttribute(
    'data-state',
    'ready',
  );
  await shoot(page, 'result-arcs');
});

test('explore-facets', async ({ page }) => {
  // the facets of the people of `world` beside the graph of the chief executive, with a
  // brush on their ages and their employer, which dims the drawn people outside it
  await page.goto(
    `/ui/explore?ds=world&iri=${encodeURIComponent(`${WORLD}amira-haddad`)}&facets=1`,
  );
  const panel = page.getByTestId('facet-panel');
  await expect(panel.getByTestId('facet')).toHaveCount(3, { timeout: 30_000 });
  const facet = (local: string) =>
    panel.locator(`[data-testid="facet"][data-property="${WORLD}${local}"]`);
  await expect(facet('age').locator('.bin').first()).toBeVisible();
  await facet('worksFor')
    .getByRole('button', { name: /Meridian Logistics/ })
    .click();
  await facet('age')
    .getByRole('group', { name: /age histogram/ })
    .focus();
  await page.keyboard.press('Home');
  for (let i = 0; i < 3; i++) await page.keyboard.press('ArrowRight');
  for (let i = 0; i < 6; i++) await page.keyboard.press('Shift+ArrowRight');
  await expect(panel.getByTestId('facet-count')).toContainText(/of 41 match/);
  await expect(page.getByRole('region', { name: 'Selection' })).toContainText(
    'selected by the facets',
  );
  await shoot(page, 'explore-facets');
});

test('embedding-map', async ({ page, request }) => {
  // the 6,000 invented shipments of `world` projected by the server and coloured by cargo
  // class, with a lasso around one lobe of the largest class in the shared selection
  await page.goto('/ui/similar/map?ds=world&index=shipments');
  const map = page.locator('.emap[data-ready="true"]');
  await expect(map).toHaveAttribute('data-points', '6000', { timeout: 30_000 });
  await expect(page.getByTestId('progress')).toHaveCount(0);
  await page.waitForTimeout(500);
  const r = await request.get('/api/v1/datasets/world/indexes/vector/shipments/projection');
  const points: { x: number; y: number; class?: number }[] = (await r.json()).points;
  const [ax, bx, ay, by] = (await map.getAttribute('data-transform'))!.split(',').map(Number);
  const box = (await map.boundingBox())!;
  // the densest cell of class 0 at a coarse grid, in viewport pixels
  const cells = new Map<string, { n: number; x: number; y: number }>();
  for (const p of points) {
    if (p.class !== 0) continue;
    const vx = box.x + ax * p.x + bx;
    const vy = box.y + ay * p.y + by;
    const key = `${Math.floor(vx / 80)},${Math.floor(vy / 80)}`;
    const c = cells.get(key) ?? { n: 0, x: 0, y: 0 };
    c.n++;
    c.x += vx;
    c.y += vy;
    cells.set(key, c);
  }
  const best = [...cells.values()].sort((a, b) => b.n - a.n)[0];
  const cx = best.x / best.n;
  const cy = best.y / best.n;
  await page.getByRole('radio', { name: 'Lasso' }).click();
  await page.mouse.move(cx + 70, cy);
  await page.mouse.down();
  for (let k = 1; k <= 24; k++) {
    const a = (k / 24) * Math.PI * 2;
    await page.mouse.move(
      cx + 70 * Math.cos(a) * (1 + 0.15 * Math.sin(3 * a)),
      cy + 55 * Math.sin(a),
    );
  }
  await page.mouse.up();
  await expect(page.getByRole('region', { name: 'Selection' })).toContainText(
    'selected by the embedding map',
  );
  await shoot(page, 'embedding-map');
});

test('query-facets', async ({ page }) => {
  // the query page's facets of a variable, with the brushes Apply to query writes
  await page.addInitScript(() => localStorage.setItem('sparkles.dataset', 'world'));
  const query = `PREFIX ex: <${WORLD}>
SELECT ?person ?city WHERE {
  ?person a ex:Person ;
    ex:livesIn ?city .
}
ORDER BY ?person`;
  await page.addInitScript(
    ([q]) =>
      localStorage.setItem(
        'sparkles.queryTabs',
        JSON.stringify({ tabs: [{ id: 't1', title: 'People', query: q }], active: 't1' }),
      ),
    [query],
  );
  await page.goto('/ui/query?ds=world');
  await page.getByRole('button', { name: /^Run/ }).click();
  const results = page.getByRole('region', { name: 'Results' });
  await expect(results.getByRole('grid')).toBeVisible({ timeout: 30_000 });
  await results.getByRole('tab', { name: 'Facets' }).click();
  const panel = page.getByTestId('facet-panel');
  await expect(panel.getByTestId('facet')).toHaveCount(3, { timeout: 30_000 });
  const facet = (local: string) =>
    panel.locator(`[data-testid="facet"][data-property="${WORLD}${local}"]`);
  await expect(facet('joined').locator('.bin').first()).toBeVisible();
  await facet('joined')
    .getByRole('group', { name: /joined histogram/ })
    .focus();
  await page.keyboard.press('End');
  for (let i = 0; i < 4; i++) await page.keyboard.press('Shift+ArrowLeft');
  await expect(panel.getByTestId('facet-count')).toContainText(/of 41 match/);
  await panel.getByRole('button', { name: 'Apply to query' }).click();
  await expect(page.locator('.cm-content')).toContainText('FILTER(YEAR(?joined)');
  // the toast that confirms the edit would cover the facets
  await page.getByRole('button', { name: 'Dismiss' }).click();
  await page.waitForTimeout(400);
  await shoot(page, 'query-facets');
});

test('explore-communities', async ({ page }) => {
  // the overview of `world` grouped by its GraphRAG communities (mock/world.mjs), with the
  // report of the head office, which links every region, beside it
  await page.goto(`/ui/explore?ds=world&overview=communities`);
  const ov = page.getByTestId('overview');
  await expect(ov).toHaveAttribute('data-mode', 'communities');
  await ov.getByRole('button', { name: 'List' }).click();
  const row = (name: RegExp) =>
    ov.locator('tbody tr').filter({ has: page.getByRole('button', { name }) });
  await row(/^Gulf head office/)
    .getByRole('button', { name: /^Gulf head office/ })
    .click();
  const side = page.getByTestId('community-side');
  await expect(side.getByRole('heading', { name: 'Gulf head office' })).toBeVisible();
  await ov.getByRole('button', { name: 'List' }).click();
  await expect(ov.locator('canvas').first()).toBeVisible();
  await shoot(page, 'explore-communities');
});

test('query-paths', async ({ page, request }) => {
  // the freight routes of `world` as a result graph on the query page, with the three
  // shortest ways from Vancouver to Auckland by distance, which the reifiers of the flights
  // carry in ex:km, drawn over it
  await update(request, 'world', `INSERT DATA {\n${worldFlights()}\n}`, 'Add the flight distances');
  const query = `PREFIX ex: <${WORLD}>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

# The flights between the cities, named by their labels
CONSTRUCT { ?a ex:flight ?b . ?a rdfs:label ?from . ?b rdfs:label ?to }
WHERE { ?a ex:flight ?b ; rdfs:label ?from . ?b rdfs:label ?to }`;
  await page.addInitScript(
    ([q]) => {
      localStorage.setItem(
        'sparkles.queryTabs',
        JSON.stringify({ tabs: [{ id: 't1', title: 'Flights', query: q }], active: 't1' }),
      );
      localStorage.setItem('sparkles.dataset', 'world');
    },
    [query],
  );
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await page.goto('/ui/query?ds=world');
  // a short editor, so the graph has room
  const top = (await page.locator('.cm-editor').boundingBox())!.y;
  const split = (await page.getByRole('separator', { name: 'Resize editor' }).boundingBox())!;
  await page.mouse.move(split.x + split.width / 2, split.y + split.height / 2);
  await page.mouse.down();
  await page.mouse.move(split.x + split.width / 2, top + 150, { steps: 5 });
  await page.mouse.up();
  await page.getByRole('button', { name: /^Run/ }).click();
  const results = page.getByRole('region', { name: 'Results' });
  await results.getByRole('tab', { name: 'Graph' }).click();
  await expect(results.locator('.wrap[data-graph]')).toBeAttached({ timeout: 30_000 });
  await results.getByRole('button', { name: 'Paths', exact: true }).click();
  const panel = page.getByRole('region', { name: 'Paths' });
  for (const [end, text, name] of [
    ['From', 'Vanc', /^Vancouver\b/],
    ['To', 'Auck', /^Auckland\b/],
  ] as const) {
    await panel.getByRole('combobox', { name: end }).fill(text);
    await panel.getByRole('option', { name }).first().click();
  }
  await panel.getByLabel('k shortest').check();
  await panel.getByLabel('only', { exact: true }).check();
  await panel.getByRole('combobox', { name: 'Add a predicate' }).fill('ex:flight');
  await panel.getByRole('combobox', { name: 'Add a predicate' }).press('Enter');
  const weight = panel.getByRole('combobox', { name: 'Weight' });
  await weight.focus();
  await expect(weight.locator(`option[value="${WORLD}km"]`)).toHaveCount(1);
  await weight.selectOption(`${WORLD}km`);
  await panel.getByRole('button', { name: 'Find paths' }).click();
  await expect(panel.getByRole('listbox', { name: 'Paths found' }).getByRole('option')).toHaveCount(
    3,
  );
  // the filters folded away, so the list shows the three paths with their costs
  await panel.locator('summary', { hasText: 'Filters' }).click();
  await page.waitForTimeout(1000);
  await results.getByRole('button', { name: 'Fit to view' }).click();
  await shoot(page, 'query-paths');
});

test('pattern', async ({ page }) => {
  // the Pattern pane beside the editor: required triples, an optional one in its hull, a
  // filter as a chip on its variable and a BIND as a locked block
  const query = `PREFIX ex: <${WORLD}>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

# The heads of the regions, and the company they work for
SELECT ?name ?region ?company ?home WHERE {
  ?person a ex:Person ;
          rdfs:label ?name ;
          ex:jobTitle ?title ;
          ex:worksFor ?org .
  ?org rdfs:label ?company .
  OPTIONAL { ?person ex:livesIn ?home }
  FILTER(STRSTARTS(?title, "Head of"))
  BIND(STRAFTER(?title, "Head of ") AS ?region) # the region they lead
}
ORDER BY ?region`;
  await page.addInitScript(
    ([q]) => {
      localStorage.setItem(
        'sparkles.queryTabs',
        JSON.stringify({ tabs: [{ id: 't1', title: 'Heads of regions', query: q }], active: 't1' }),
      );
      localStorage.removeItem('sparkles.patternLayouts');
      localStorage.setItem('sparkles.patternPane', JSON.stringify({ open: true, w: 620 }));
      localStorage.setItem('sparkles.dataset', 'world');
    },
    [query],
  );
  await page.goto('/ui/query?ds=world');
  const pane = page.getByRole('region', { name: 'Pattern', exact: true });
  await expect(pane).toHaveAttribute('data-state', 'ok');
  // a taller editor, so the drawing has room
  const top = (await page.locator('.cm-editor').boundingBox())!.y;
  const split = (await page.getByRole('separator', { name: 'Resize editor' }).boundingBox())!;
  await page.mouse.move(split.x + split.width / 2, split.y + split.height / 2);
  await page.mouse.down();
  await page.mouse.move(split.x + split.width / 2, top + 470, { steps: 5 });
  await page.mouse.up();
  await page.getByRole('button', { name: /^Run/ }).click();
  await expect(page.getByRole('grid')).toBeVisible({ timeout: 30_000 });
  const canvas = pane.locator('.pcanvas');
  await expect
    .poll(async () => Number(await canvas.getAttribute('data-settled')))
    .toBeGreaterThan(0);
  // the strip's count of the pattern's matches
  await pane.getByRole('button', { name: 'Count matches' }).click();
  // the seven heads of regions, which the README's alt text names
  await expect(pane.getByTestId('pattern-count')).toContainText('7 matches');
  await pane.getByRole('button', { name: 'Fit to view' }).click();
  await shoot(page, 'pattern');
});

test('plan-pattern', async ({ page }) => {
  // the plan drawn on the pattern of the query that ran (U04 §11): estimated and actual
  // rows on each edge, ex:memberOf marked as a misestimate, the joins as numbered badges
  // and the filter's rows on its chip, with the plan tree beside it
  const query = `PREFIX ex: <http://example.org/ontology#>
PREFIX foaf: <http://xmlns.com/foaf/0.1/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>

SELECT ?name ?teamName WHERE {
  ?person a ex:Person ;
          foaf:name ?name ;
          ex:memberOf ?team .
  ?team rdfs:label ?teamName .
  FILTER(STRLEN(?name) > 3)
}`;
  await page.addInitScript(
    ([q]) => {
      localStorage.setItem(
        'sparkles.queryTabs',
        JSON.stringify({ tabs: [{ id: 't1', title: 'Teams', query: q }], active: 't1' }),
      );
      localStorage.removeItem('sparkles.patternLayouts');
      localStorage.setItem('sparkles.patternPane', JSON.stringify({ open: false }));
      localStorage.setItem('sparkles.planOnPattern', 'true');
    },
    [query],
  );
  await page.goto(`/ui/query?ds=${DATASET}`);
  await expect(page.locator('.cm-content')).toContainText('SELECT', { timeout: 30_000 });
  // a shorter editor, so the drawing and the tree have room
  const top = (await page.locator('.cm-editor').boundingBox())!.y;
  const split = (await page.getByRole('separator', { name: 'Resize editor' }).boundingBox())!;
  await page.mouse.move(split.x + split.width / 2, split.y + split.height / 2);
  await page.mouse.down();
  await page.mouse.move(split.x + split.width / 2, top + 250, { steps: 5 });
  await page.mouse.up();
  await page.getByRole('button', { name: /^Run/ }).click();
  const results = page.getByRole('region', { name: 'Results' });
  await results.getByRole('tab', { name: /Pattern/ }).click();
  const ran = results.getByRole('region', { name: 'Pattern of the query that ran' });
  const canvas = ran.locator('.pcanvas');
  await expect(canvas).toHaveAttribute('data-overlay', /memberOf/, { timeout: 30_000 });
  await expect
    .poll(async () => Number(await canvas.getAttribute('data-settled')))
    .toBeGreaterThan(0);
  await ran.getByRole('button', { name: 'Fit to view' }).click();
  await page.mouse.move(0, 0);
  await shoot(page, 'plan-pattern');
});

test('diff-graph', async ({ page, request }) => {
  // a commit of `world` that adds and removes triples, drawn as a graph of its own
  const commitMessage = 'Northgate Rail reorganises its terminals';
  const commitsRes = await request.get('/api/v1/datasets/world/commits?limit=5');
  const alreadyUpdated =
    commitsRes.ok() &&
    ((await commitsRes.json()) as { commits?: { message?: string }[] }).commits?.some(
      (c) => c.message === commitMessage,
    );
  if (!alreadyUpdated) {
    await update(
      request,
      'world',
      `PREFIX w: <${WORLD}>
DELETE DATA {
  w:marcus-hill w:jobTitle "Terminal manager"@en .
  w:olivia-chen w:livesIn w:vancouver .
  w:diego-alvarez w:knows w:sam-ortiz .
} ;
INSERT DATA {
  w:marcus-hill w:jobTitle "Head of terminals"@en .
  w:olivia-chen w:livesIn w:losangeles .
  w:nora-quinn a w:Person ; rdfs:label "Nora Quinn"@en ; w:jobTitle "Terminal manager"@en ;
    w:worksFor w:northgate ; w:livesIn w:toronto ; w:knows w:marcus-hill .
}`,
      commitMessage,
    );
  }
  await page.addInitScript(() => localStorage.setItem('sparkles.dataset', 'world'));
  await page.goto('/ui/explore?ds=world&diff=head');
  const view = page.locator('.dg');
  await expect(view.locator('.wrap[data-graph]')).toBeAttached({ timeout: 30_000 });
  await page.waitForTimeout(1500);
  await view.getByRole('button', { name: 'Fit to view' }).click();
  await shoot(page, 'diff-graph');
});

test('diff-lapse', async ({ page }) => {
  // a time-lapse over main's history, caught on a step that removes a triple
  await page.goto(`/ui/explore?ds=${DATASET}&diff=head&diffFrom=commit%3A0`);
  const view = page.locator('.dg');
  await expect(view.locator('.wrap[data-graph]')).toBeAttached({ timeout: 30_000 });
  await view.getByRole('checkbox', { name: 'Keep ghosts' }).check();
  await view.getByRole('combobox', { name: 'Steps a second' }).selectOption('2');
  await view.getByRole('button', { name: 'Play the time-lapse' }).click();
  await expect(view.getByRole('button', { name: 'Play the time-lapse' })).toBeVisible({
    timeout: 60_000,
  });
  await page.waitForTimeout(1000);
  await shoot(page, 'diff-lapse');
});

test('explore-lenses', async ({ page, request }) => {
  // the `foaf` dataset with OWL 2 RL materialized by the mock's reasoner: the symmetric
  // foaf:knows and the domains and ranges add edges, which the inferred-edge lens dashes
  const t = await request.post('/api/v1/datasets/foaf/reasoning', { form: { profile: 'owl-rl' } });
  expect(t.ok()).toBe(true);
  await expect
    .poll(
      async () => (await (await request.get('/api/v1/datasets/foaf/reasoning')).json()).profile,
      {
        timeout: 20_000,
      },
    )
    .toBe('owl-rl');
  const rows = await request.post('/foaf/sparql', {
    headers: {
      'Content-Type': 'application/sparql-query',
      Accept: 'application/sparql-results+json',
    },
    data: `PREFIX foaf: <http://xmlns.com/foaf/0.1/>
SELECT ?p (COUNT(?o) AS ?n) WHERE { ?p foaf:knows ?o FILTER(STRSTARTS(STR(?p), "http://example.org/resource/")) }
GROUP BY ?p ORDER BY DESC(?n) ?p LIMIT 1`,
  });
  const person = (await rows.json()).results.bindings[0].p.value as string;
  await page.addInitScript(() => localStorage.setItem('sparkles.dataset', 'foaf'));
  await page.goto(`/ui/explore?ds=foaf&iri=${encodeURIComponent(person)}`);
  await expect(page.locator('.wrap[data-graph]')).toBeVisible({ timeout: 30_000 });
  await page.getByRole('button', { name: /^Lenses/ }).click();
  const menu = page.getByRole('dialog', { name: 'Lenses' });
  await menu.getByRole('combobox', { name: 'Size' }).selectOption('degree-dataset');
  await menu.getByRole('combobox', { name: 'Colour' }).selectOption('class');
  await menu.getByRole('combobox', { name: 'Badges' }).selectOption('inferred');
  await expect(page.getByTestId('lens-status-colour')).toContainText('categor', {
    timeout: 30_000,
  });
  await expect(page.getByTestId('lens-status-edge')).toContainText('inferred');
  await page.keyboard.press('Escape');
  await page.getByRole('button', { name: 'Fit to view' }).click();
  await settle(page, page.locator('.wrap[data-graph]'));
  // the drawing fitted into the room right of the legend
  await page
    .locator('.wrap[data-graph] canvas')
    .first()
    .evaluate((canvas) => {
      type Box = { x1: number; y1: number; w: number; h: number };
      type Cy = {
        zoom(z: number): void;
        pan(p: { x: number; y: number }): void;
        nodes(): { boundingBox(o: object): Box };
        width(): number;
        height(): number;
      };
      let el: HTMLElement | null = canvas.parentElement;
      while (el && !('_cyreg' in el)) el = el.parentElement;
      const cy = (el as unknown as { _cyreg: { cy: Cy } })._cyreg.cy;
      const bb = cy.nodes().boundingBox({ includeLabels: false, includeOverlays: false });
      const left = 250;
      // room for the labels around the nodes
      const [w, h] = [cy.width() - left - 110, cy.height() - 90];
      const z = Math.min(w / bb.w, h / bb.h);
      cy.zoom(z);
      cy.pan({
        x: left + 50 + w / 2 - z * (bb.x1 + bb.w / 2),
        y: 45 + h / 2 - z * (bb.y1 + bb.h / 2),
      });
    });
  await shoot(page, 'explore-lenses');
});

test('explore-algo-lenses', async ({ page, request }) => {
  // algorithm lenses over the drawn graph: nodes sized by PageRank and coloured by Leiden
  // communities, with the menu's parameters and the legend's community sizes
  const rows = await request.post('/foaf/sparql', {
    headers: {
      'Content-Type': 'application/sparql-query',
      Accept: 'application/sparql-results+json',
    },
    data: `PREFIX foaf: <http://xmlns.com/foaf/0.1/>
SELECT ?p (COUNT(?o) AS ?n) WHERE { ?p foaf:knows ?o FILTER(STRSTARTS(STR(?p), "http://example.org/resource/")) }
GROUP BY ?p ORDER BY DESC(?n) ?p LIMIT 1`,
  });
  const person = (await rows.json()).results.bindings[0].p.value as string;
  await page.addInitScript(() => localStorage.setItem('sparkles.dataset', 'foaf'));
  await page.goto(`/ui/explore?ds=foaf&iri=${encodeURIComponent(person)}`);
  await expect(page.locator('.wrap[data-graph]')).toBeVisible({ timeout: 30_000 });
  await page.getByRole('button', { name: /^Lenses/ }).click();
  const menu = page.getByRole('dialog', { name: 'Lenses' });
  await menu.getByRole('combobox', { name: 'Size' }).selectOption('pageRank');
  await menu.getByRole('combobox', { name: 'Colour' }).selectOption('leiden');
  await expect(page.getByTestId('lens-status-size')).toContainText('iteration', {
    timeout: 30_000,
  });
  await expect(page.getByTestId('lens-status-colour')).toContainText('communit', {
    timeout: 30_000,
  });
  await page.getByRole('button', { name: 'Fit to view' }).click();
  await shoot(page, 'explore-algo-lenses');
});

test('explore-why', async ({ page, request }) => {
  // why is this inferred? the dashed edge's derivation tree beside the graph, with its
  // premises drawn and highlighted by Show on graph
  const ds = 'staff';
  const r = await request.post('/api/v1/datasets', { data: { dbName: ds, dbType: 'persistent' } });
  expect(r.ok() || r.status() === 409).toBe(true);
  if (r.ok()) {
    const u = await request.post(`/${ds}/update`, {
      headers: { 'Content-Type': 'application/sparql-update' },
      data: `PREFIX ex: <http://example.org/ontology#>
PREFIX res: <http://example.org/resource/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
INSERT DATA {
  ex:Manager rdfs:subClassOf ex:Employee . ex:Employee rdfs:subClassOf ex:Person .
  ex:manages rdfs:domain ex:Manager . ex:manages rdfs:range ex:Team .
  res:alice a ex:Manager ; ex:manages res:team7 ; ex:knows res:bob , res:carol ; rdfs:label "Alice Ng" .
  res:bob ex:memberOf res:team7 ; rdfs:label "Bob Diaz" . res:carol rdfs:label "Carol Ito" .
  res:team7 rdfs:label "Team 7" .
}`,
    });
    expect(u.ok()).toBe(true);
    const t = await request.post(`/api/v1/datasets/${ds}/reasoning`, { form: { profile: 'rdfs' } });
    expect(t.ok()).toBe(true);
    await expect
      .poll(
        async () => (await (await request.get(`/api/v1/datasets/${ds}/reasoning`)).json()).profile,
        {
          timeout: 20_000,
        },
      )
      .toBe('rdfs');
  }
  await page.addInitScript((d) => localStorage.setItem('sparkles.dataset', d), ds);
  await page.goto(
    `/ui/explore?ds=${ds}&iri=${encodeURIComponent('http://example.org/resource/alice')}`,
  );
  const graph = page.locator('.wrap[data-graph]');
  await expect(graph).toBeVisible({ timeout: 30_000 });
  await expect
    .poll(async () => {
      const g = JSON.parse((await graph.getAttribute('data-graph')) ?? '{"edges":[]}');
      return (g.edges as [string, string, string][]).some(([, , i]) => i === 'inferred');
    })
    .toBe(true);
  await expect
    .poll(async () => {
      const g = JSON.parse((await graph.getAttribute('data-graph')) ?? '{"nodes":[]}');
      return (g.nodes as [string][]).map(([l]) => l);
    })
    .toEqual(expect.arrayContaining(['Alice Ng', 'ex:Person']));
  // the dashed edge from alice to Person, two subclass steps above her asserted type
  const at = await page
    .locator('.wrap canvas')
    .first()
    .evaluate((canvas) => {
      type Node = { data(k: string): unknown };
      type Edge = { source(): Node; target(): Node; renderedMidpoint(): { x: number; y: number } };
      let el: HTMLElement | null = canvas.parentElement;
      while (el && !('_cyreg' in el)) el = el.parentElement;
      const cy = (el as unknown as { _cyreg: { cy: { edges(): Edge[] } } })._cyreg.cy;
      const e = [...cy.edges()].find(
        (x) =>
          x.source().data('id') === '<http://example.org/resource/alice>' &&
          x.target().data('id') === '<http://example.org/ontology#Person>',
      )!;
      const p = e.renderedMidpoint();
      const box = el!.getBoundingClientRect();
      return { x: box.left + p.x, y: box.top + p.y };
    });
  await page.mouse.click(at.x, at.y);
  const panel = page.getByTestId('why-panel');
  await expect(panel.getByRole('list', { name: 'Derivation' })).toBeVisible();
  await panel.getByRole('button', { name: 'Show on graph' }).click();
  await expect
    .poll(async () => Number(await page.locator('.wrap').first().getAttribute('data-whymarked')))
    .toBeGreaterThan(8);
  await page.getByRole('button', { name: 'Fit to view' }).click();
  await settle(page, graph);
  await shoot(page, 'explore-why');
});

test('explore-why-flow', async ({ page, request }) => {
  // Interactive SVG Proof Flow DAG for the inferred type derivation of Alice Ng, with
  // Tree | Flow switched to Flow, an asserted premise pinned to highlight its path, and
  // the Copy Mermaid action visible.
  const ds = 'staff';
  const r = await request.post('/api/v1/datasets', { data: { dbName: ds, dbType: 'persistent' } });
  expect(r.ok() || r.status() === 409).toBe(true);
  if (r.ok()) {
    const u = await request.post(`/${ds}/update`, {
      headers: { 'Content-Type': 'application/sparql-update' },
      data: `PREFIX ex: <http://example.org/ontology#>
PREFIX res: <http://example.org/resource/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
INSERT DATA {
  ex:Manager rdfs:subClassOf ex:Employee .
  ex:Employee rdfs:subClassOf ex:Person .
  res:alice a ex:Manager ; rdfs:label "Alice Ng" .
}`,
    });
    expect(u.ok()).toBe(true);
    const t = await request.post(`/api/v1/datasets/${ds}/reasoning`, { form: { profile: 'rdfs' } });
    expect(t.ok()).toBe(true);
    await expect
      .poll(
        async () => (await (await request.get(`/api/v1/datasets/${ds}/reasoning`)).json()).profile,
        { timeout: 20_000 },
      )
      .toBe('rdfs');
  }
  await page.addInitScript(seedLayout);
  await page.addInitScript((d) => localStorage.setItem('sparkles.dataset', d), ds);
  await page.goto(
    `/ui/explore?ds=${ds}&iri=${encodeURIComponent('http://example.org/resource/alice')}`,
  );
  const graph = page.locator('.wrap[data-graph]');
  await expect(graph).toBeVisible({ timeout: 30_000 });
  await expect
    .poll(async () => {
      const g = JSON.parse((await graph.getAttribute('data-graph')) ?? '{"edges":[]}');
      return (g.edges as [string, string, string][]).some(([, , i]) => i === 'inferred');
    })
    .toBe(true);
  await expect
    .poll(async () => {
      const g = JSON.parse((await graph.getAttribute('data-graph')) ?? '{"nodes":[]}');
      return (g.nodes as [string][]).map(([l]) => l);
    })
    .toEqual(expect.arrayContaining(['Alice Ng', 'ex:Person']));
  await settle(page, graph);
  const at = await page
    .locator('.wrap canvas')
    .first()
    .evaluate((canvas) => {
      type Node = { data(k: string): unknown };
      type Edge = { source(): Node; target(): Node; renderedMidpoint(): { x: number; y: number } };
      let el: HTMLElement | null = canvas.parentElement;
      while (el && !('_cyreg' in el)) el = el.parentElement;
      const cy = (el as unknown as { _cyreg: { cy: { edges(): Edge[] } } })._cyreg.cy;
      const e = [...cy.edges()].find(
        (x) =>
          x.source().data('id') === '<http://example.org/resource/alice>' &&
          x.target().data('id') === '<http://example.org/ontology#Person>',
      )!;
      const p = e.renderedMidpoint();
      const box = el!.getBoundingClientRect();
      return { x: box.left + p.x, y: box.top + p.y };
    });
  await page.mouse.click(at.x, at.y);
  const panel = page.getByTestId('why-panel');
  await expect(panel.getByRole('list', { name: 'Derivation' })).toBeVisible();
  await panel.getByTestId('proof-view-toggle').getByRole('button', { name: 'Flow' }).click();
  const flow = panel.getByTestId('proof-flow');
  await expect(flow).toBeVisible();
  await expect(flow.getByTestId('copy-mermaid')).toBeVisible();
  // Pin the first asserted premise node so the active inference path highlights across the DAG.
  const asserted = flow.locator('.flow-node[data-node-kind="asserted"]').first();
  await expect(asserted).toBeVisible();
  await asserted.click();
  await expect(asserted).toHaveAttribute('aria-pressed', 'true');
  await settle(page, panel);
  await shoot(page, 'explore-why-flow');
});

test('explore-why-stale', async ({ page, request }) => {
  // a derivation from stale inferences: the note above the tree, and Next on the second
  // of two derivations whose top rules differ
  const ds = 'staff-history';
  const r = await request.post('/api/v1/datasets', { data: { dbName: ds, dbType: 'persistent' } });
  expect(r.ok() || r.status() === 409).toBe(true);
  if (r.ok()) {
    const u = await request.post(`/${ds}/update`, {
      headers: { 'Content-Type': 'application/sparql-update' },
      data: `PREFIX ex: <http://example.org/ontology#>
PREFIX res: <http://example.org/resource/>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
INSERT DATA {
  ex:Manager rdfs:subClassOf ex:Employee . ex:reportsTo rdfs:range ex:Employee .
  res:alice a ex:Manager ; rdfs:label "Alice Ng" .
  res:bob ex:reportsTo res:alice ; rdfs:label "Bob Diaz" .
  res:carol ex:reportsTo res:alice ; rdfs:label "Carol Ito" .
}`,
    });
    expect(u.ok()).toBe(true);
    const t = await request.post(`/api/v1/datasets/${ds}/reasoning`, { form: { profile: 'rdfs' } });
    expect(t.ok()).toBe(true);
    await expect
      .poll(
        async () => (await (await request.get(`/api/v1/datasets/${ds}/reasoning`)).json()).profile,
        {
          timeout: 20_000,
        },
      )
      .toBe('rdfs');
    // two commits after the run leave the inferences stale
    for (const who of ['dan', 'erin']) {
      const w = await request.post(`/${ds}/update`, {
        headers: { 'Content-Type': 'application/sparql-update' },
        data: `INSERT DATA { <http://example.org/resource/${who}> <http://www.w3.org/2000/01/rdf-schema#label> "${who}" }`,
      });
      expect(w.ok()).toBe(true);
    }
  }
  await page.addInitScript((d) => localStorage.setItem('sparkles.dataset', d), ds);
  await page.goto(
    `/ui/explore?ds=${ds}&iri=${encodeURIComponent('http://example.org/resource/alice')}`,
  );
  const graph = page.locator('.wrap[data-graph]');
  await expect(graph).toBeVisible({ timeout: 30_000 });
  await expect
    .poll(async () => {
      const g = JSON.parse((await graph.getAttribute('data-graph')) ?? '{"nodes":[]}');
      return (g.nodes as [string][]).map(([l]) => l);
    })
    .toEqual(expect.arrayContaining(['Alice Ng', 'ex:Employee']));
  const why = page.getByRole('button', { name: /Why is rdf:type inferred\?/ }).first();
  await why.click();
  const panel = page.getByTestId('why-panel');
  await expect(panel.getByRole('list', { name: 'Derivation' })).toBeVisible();
  await expect(panel.getByRole('note')).toContainText('out of date');
  await panel.getByRole('button', { name: 'Next' }).click();
  await expect(panel).toContainText('2 of 2 derivations');
  await page.getByRole('button', { name: 'Fit to view' }).click();
  await settle(page, graph);
  await shoot(page, 'explore-why-stale');
});

test('pattern-edit', async ({ page }) => {
  // building on the canvas: + Edge from ?person, with the predicate picker ranked by the
  // profile of ex:Person, and a waiting class node beside the drawing
  const query = `PREFIX ex: <http://example.org/ontology#>
PREFIX foaf: <http://xmlns.com/foaf/0.1/>

SELECT ?person ?name WHERE {
  ?person a ex:Person ;
          foaf:name ?name .
}`;
  await page.addInitScript(
    ([q]) => {
      localStorage.setItem(
        'sparkles.queryTabs',
        JSON.stringify({ tabs: [{ id: 't1', title: 'People', query: q }], active: 't1' }),
      );
      localStorage.removeItem('sparkles.patternLayouts');
      localStorage.setItem('sparkles.patternPane', JSON.stringify({ open: true, w: 620 }));
    },
    [query],
  );
  await page.goto(`/ui/query?ds=${DATASET}`);
  const pane = page.getByRole('region', { name: 'Pattern', exact: true });
  await expect(pane).toHaveAttribute('data-state', 'ok');
  // a taller editor, so the drawing and the strip have room
  const top = (await page.locator('.cm-editor').boundingBox())!.y;
  const split = (await page.getByRole('separator', { name: 'Resize editor' }).boundingBox())!;
  await page.mouse.move(split.x + split.width / 2, split.y + split.height / 2);
  await page.mouse.down();
  await page.mouse.move(split.x + split.width / 2, top + 470, { steps: 5 });
  await page.mouse.up();
  const canvas = pane.locator('.pcanvas');
  await expect
    .poll(async () => Number(await canvas.getAttribute('data-settled')))
    .toBeGreaterThan(0);
  // a waiting class node, added with N
  await canvas.focus();
  await page.keyboard.press('n');
  await page.keyboard.type('ex:Team');
  await page.keyboard.press('Enter');
  await expect(pane.getByTestId('pattern-live')).toContainText('waiting for an edge');
  await pane.getByRole('button', { name: 'Fit to view' }).click();
  // Shift+E on ?person opens the predicate picker
  await canvas.focus();
  await expect(pane.getByTestId('pattern-focus')).toContainText('?person');
  await page.keyboard.press('Shift+E');
  await pane.getByLabel('To', { exact: true }).fill('?team');
  await pane.getByLabel('Predicate', { exact: true }).focus();
  await expect(pane.getByRole('option').first()).toContainText('used by the class');
  // the settling of `shoot` takes screenshots of the page, which closes the list: the
  // page is already still once the ranked options are drawn
  await page.mouse.move(0, 0);
  await page.evaluate(() => document.fonts.ready.then(() => undefined));
  await page.waitForTimeout(500);
  const theme: ShotTheme = await page.evaluate(() =>
    document.documentElement.dataset.theme === 'light' ? 'light' : 'dark',
  );
  await page.screenshot({ path: shotPath('pattern-edit', theme), animations: 'disabled' });
});

// the validation overlay (docs/specs/U07-data-quality-and-schema-diagram.md §11): a team
// whose SHACL guard wants a name for every person and a valid email address
const Q = 'http://example.org/quality/';

test('validation-overlay', async ({ page, request }) => {
  await page.addInitScript(seedLayout);
  const made = await request.post('/api/v1/datasets', { data: { dbName: 'team', dbType: 'mem' } });
  expect(made.ok() || made.status() === 409).toBe(true);
  const u = await request.post('/team/update', {
    headers: { 'Content-Type': 'application/sparql-update' },
    data: `PREFIX q: <${Q}> PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> INSERT DATA {
      q:acme a q:Organization ; rdfs:label "Acme Robotics" .
      q:lea a q:Person ; q:name "Léa Martin" ; q:email "lea@acme.example" ; q:worksFor q:acme .
      q:omar a q:Person ; q:name "Omar Haddad" ; q:email "omar@acme" ; q:worksFor q:acme .
      q:p17 a q:Person ; q:email "p17@acme.example" ; q:worksFor q:acme .
      q:p18 a q:Person ; q:worksFor q:acme .
      q:sara a q:Person ; q:name "Sara Lind" ; q:email "sara@acme.example" ; q:worksFor q:acme . }`,
  });
  expect(u.ok()).toBe(true);
  const shapes = `@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix q: <${Q}> .
q:PersonShape a sh:NodeShape ; sh:targetClass q:Person ;
  sh:property [ sh:path q:name ; sh:minCount 1 ] ;
  sh:property [ sh:path q:email ; sh:pattern "^[^@]+@[^@]+[.][^@]+$" ; sh:message "not an email address" ] .`;
  const g = await request.put('/api/v1/datasets/team/settings/validation', {
    data: { mode: 'warn', shapes: { inline: shapes } },
  });
  expect(g.ok()).toBe(true);
  await page.goto(`/ui/explore?ds=team&iri=${encodeURIComponent(`${Q}acme`)}`);
  await expect(page.getByRole('button', { name: /p17, 1 violation/ })).toBeVisible({
    timeout: 30_000,
  });
  await page.getByRole('button', { name: /omar, 1 violation/i }).click();
  const panel = page.getByRole('dialog', { name: /Validation results of/ });
  await panel.getByRole('button', { name: 'Show triples' }).click();
  await page.getByRole('button', { name: /p17, 1 violation/ }).click({ force: true });
  await panel.getByRole('button', { name: 'Suggest fix' }).click();
  const editor = panel.getByRole('textbox', { name: 'Suggested update' });
  await editor.fill((await editor.inputValue()).replace('?value .', '"Priya Shah" .'));
  await panel.getByRole('button', { name: 'Preview' }).click();
  await expect(panel).toContainText('The guard would resolve this result.');
  await shoot(page, 'validation-overlay');
});

test('forms', async ({ page }) => {
  // the editing form of a person of `world` in the explorer's panel, generated from the
  // shapes (mock/forms.mjs): a mistyped email that the browser checks at once, and a
  // previewed move to a city in Works for, which the server's check reports under the field
  await page.goto(`/ui/explore?ds=world&iri=${encodeURIComponent(`${WORLD}priya-nair`)}`);
  const edit = page.getByRole('button', { name: 'Edit', exact: true });
  await expect(edit).toBeVisible({ timeout: 30_000 });
  await edit.click();
  const form = page.getByRole('region', { name: /^Edit Priya Nair/ });
  await form.getByLabel('Email', { exact: true }).fill('priya.nair@meridian');
  await form.getByRole('button', { name: 'Clear Lives in' }).click();
  await form.getByRole('combobox', { name: 'Lives in' }).fill(`<${WORLD}delhi>`);
  await page.getByRole('option', { name: /Use/ }).click();
  await form.getByRole('button', { name: 'Clear Works for' }).click();
  await form.getByRole('combobox', { name: 'Works for' }).fill(`<${WORLD}mumbai>`);
  await page.getByRole('option', { name: /Use/ }).click();
  await form.getByRole('button', { name: 'Preview' }).click();
  await expect(form.locator(`[data-field="<${WORLD}worksFor>"]`)).toContainText('server check');
  await form
    .locator(`[data-field="<${WORLD}worksFor>"]`)
    .evaluate((e) => e.scrollIntoView({ block: 'center' }));
  await shoot(page, 'forms');
});

test('forms-branch', async ({ page, request }) => {
  // the form on its own page after a save while main is protected: the save went to the
  // editor's session branch, which the banner links to the merge page
  const p = await request.patch('/api/v1/datasets/world/branches/main', {
    data: { protected: true },
  });
  expect(p.ok()).toBe(true);
  await page.addInitScript(() => localStorage.setItem('sparkles.dataset', 'world'));
  try {
    await page.goto(`/ui/datasets/world/edit?iri=${encodeURIComponent(`${WORLD}wei-lin-tan`)}`);
    const form = page.getByRole('region', { name: /^Edit / });
    await expect(form.getByRole('note').filter({ hasText: /main is protected/ })).toBeVisible({
      timeout: 30_000,
    });
    await form.getByLabel('Email', { exact: true }).fill('weilin.tan@meridian.example');
    await form.getByRole('radio', { name: 'Active' }).check();
    await form
      .getByLabel('Message', { exact: true })
      .fill('Add the email and status of Wei Lin Tan');
    await form.getByRole('button', { name: 'Save', exact: true }).click();
    await expect(form.getByRole('status').filter({ hasText: 'Editing on branch' })).toBeVisible();
    await form.getByLabel('Age', { exact: true }).fill('17');
    // the save's toast goes before the picture
    await expect(page.getByText(/^Saved commit/)).toHaveCount(0, { timeout: 15_000 });
    await shoot(page, 'forms-branch');
  } finally {
    await request.patch('/api/v1/datasets/world/branches/main', { data: { protected: false } });
  }
});

const THESAURUS = 'thesaurus';
const TH = 'http://example.org/thesaurus/';

/** A thesaurus of the mock's SKOS shapes (mock/forms.mjs), made once. */
async function thesaurus(request: APIRequestContext) {
  const r = await request.post('/api/v1/datasets', {
    data: { dbName: THESAURUS, dbType: 'persistent' },
  });
  if (r.status() === 409) return;
  expect(r.ok()).toBe(true);
  const u = await request.post(`/${THESAURUS}/update`, {
    headers: { 'Content-Type': 'application/sparql-update' },
    data: `PREFIX ex: <${TH}> PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
      PREFIX skosxl: <http://www.w3.org/2008/05/skos-xl#>
      INSERT DATA {
        ex:animals a skos:Concept ; skos:prefLabel "Animals"@en , "Animaux"@fr ;
          skosxl:prefLabel [ skosxl:literalForm "Animals"@en ] .
        ex:mammals a skos:Concept ; skos:prefLabel "Mammals"@en ; skos:broader ex:animals .
        ex:birds a skos:Concept ; skos:prefLabel "Birds"@en ; skos:broader ex:animals .
        ex:fish a skos:Concept ; skos:prefLabel "Fish"@en ; skos:broader ex:animals .
        ex:pets a skos:Collection ; skos:prefLabel "Pets"@en ; skos:member ex:mammals ;
          skos:memberList ( ex:mammals ex:birds ex:fish ) .
      }`,
  });
  expect(u.ok()).toBe(true);
}

async function thesaurusForm(page: Page, local: string, heading: RegExp) {
  await page.addInitScript((ds) => localStorage.setItem('sparkles.dataset', ds), THESAURUS);
  await page.goto(`/ui/datasets/${THESAURUS}/edit?iri=${encodeURIComponent(TH + local)}`);
  const form = page.getByRole('region', { name: heading });
  await expect(form.locator('.ff').first()).toBeVisible({ timeout: 30_000 });
  return form;
}

test('forms-nested', async ({ page, request }) => {
  // a SKOS concept's SKOS-XL labels as nested forms: the stored label edited and a new
  // label added from the template, both saved in one commit
  await thesaurus(request);
  const form = await thesaurusForm(page, 'animals', /^Edit Anima/);
  const labels = form.locator('[data-field$="skos-xl#prefLabel>"]');
  await labels.getByLabel('Literal form', { exact: true }).fill('All animals');
  await labels.getByRole('button', { name: '+ Add XL labels' }).click();
  await labels.getByLabel('Literal form', { exact: true }).nth(1).fill('Tous les animaux');
  await labels.getByLabel('Language of Literal form').nth(1).fill('fr');
  await form.getByRole('button', { name: 'Preview' }).click();
  await expect(form.getByRole('region', { name: 'Preview' })).toContainText(
    'The save would commit.',
  );
  await labels.evaluate((e) => e.scrollIntoView({ block: 'center' }));
  await shoot(page, 'forms-nested');
});

test('forms-list', async ({ page, request }) => {
  // an ordered collection: its members chosen among the alternatives of `sh:or`, and its
  // `skos:memberList` reordered with the list editor
  await thesaurus(request);
  const form = await thesaurusForm(page, 'pets', /^Edit .*pets/);
  const list = form.getByRole('list', { name: 'Ordered members members' });
  await list.getByRole('button', { name: 'Move Ordered members member 3 up' }).click();
  await list.evaluate((e) => e.scrollIntoView({ block: 'center' }));
  await shoot(page, 'forms-list');
});

/** The server page's model configuration form, scrolled to the row of `field`. */
async function modelsForm(page: Page, request: APIRequestContext, field: string) {
  await request.delete('/api/v1/server/settings/models');
  await page.goto('/ui/admin/server');
  const panel = page.getByTestId('settings-model-configuration');
  const row = (f: string) => panel.locator(`[data-field="${f}"]`);
  await expect(row(field)).toBeVisible();
  return { panel, row };
}

test('models-settings', async ({ page, request }) => {
  // claude's allowed models as a list, and its per-model options as cards, one open with
  // its typed fields and one being added from a suggestion
  const { row } = await modelsForm(page, request, 'providers.claude.allowedModels');
  const allowed = row('providers.claude.allowedModels');
  await allowed.getByPlaceholder('Add a model').fill('claude-opus-5-5');
  await allowed.getByPlaceholder('Add a model').press('Enter');
  const models = row('providers.claude.models');
  await models.locator('[data-entry="claude-haiku-5-5"] summary').click();
  await models.getByPlaceholder('Add options for a model').fill('claude-sonnet-5-5');
  await models.getByRole('button', { name: 'Add model' }).click();
  const sonnet = models.locator('[data-entry="claude-sonnet-5-5"]');
  await sonnet.getByLabel('Context tokens').fill('200000');
  await sonnet.getByLabel('Output tokens').fill('8192');
  await allowed.evaluate((e) => e.scrollIntoView({ block: 'start' }));
  await page.evaluate(() => document.querySelector('main')?.scrollBy(0, -40));
  await shoot(page, 'models-settings');
});

test('notifications-settings', async ({ page, request }) => {
  // the declared channels with their secrets and routes, a test just sent to ops, and the
  // recent deliveries below
  await request.delete('/api/v1/server/settings/notifications');
  await page.goto('/ui/admin/server');
  const section = page.getByTestId('notifications-section');
  const ops = section.locator('[data-channel=ops]');
  await expect(ops).toBeVisible();
  await section.getByRole('button', { name: 'Send a test to ops' }).click();
  await expect(ops.getByRole('status')).toContainText('Delivered');
  // the toast that confirms the test would cover the deliveries
  await page.getByRole('button', { name: 'Dismiss' }).click();
  await page.waitForTimeout(400);
  await section.evaluate((e) => e.scrollIntoView({ block: 'start' }));
  await page.evaluate(() => document.querySelector('main')?.scrollBy(0, -16));
  await shoot(page, 'notifications-settings');
});

test('models-settings-errors', async ({ page, request }) => {
  // errors beside the fields as they are typed: a per-model option out of range, text in
  // a token field, and a role entry whose model the provider's allowed models leave out
  const { panel, row } = await modelsForm(page, request, 'providers.local.models');
  const models = row('providers.local.models');
  await models.getByPlaceholder('Add options for a model').fill('llama3.3:70b');
  await models.getByRole('button', { name: 'Add model' }).click();
  const card = models.locator('[data-entry="llama3.3:70b"]');
  await card.getByLabel('Temperature').fill('2.5');
  await card.getByLabel('Context tokens').fill('128k');
  await card.getByLabel('Request timeout').fill('120');
  await expect(card.getByText('Temperature is at most 2')).toBeVisible();
  await expect(panel.getByText('1 field needs a fix')).toBeVisible();
  await row('providers.local.allowedModels').evaluate((e) => e.scrollIntoView({ block: 'start' }));
  await page.evaluate(() => document.querySelector('main')?.scrollBy(0, -40));
  await shoot(page, 'models-settings-errors');
});

test('explore-why-not', async ({ page, request }) => {
  const ds = 'staff-why-not';
  const created = await request.post('/api/v1/datasets', {
    data: { dbName: ds, dbType: 'persistent' },
  });
  expect(created.ok() || created.status() === 409).toBe(true);
  if (created.ok()) {
    const updated = await request.post(`/${ds}/update`, {
      headers: { 'Content-Type': 'application/sparql-update' },
      data: `${PREFIXES} INSERT DATA {
        ex:Manager rdfs:subClassOf ex:Employee .
        ex:manages rdfs:domain ex:Manager .
        res:alice a ex:Manager ; ex:manages res:team7 ; rdfs:label "Alice Ng" .
        res:team7 rdfs:label "Team 7" .
      }`,
    });
    expect(updated.ok()).toBe(true);
    await request.post(`/api/v1/datasets/${ds}/reasoning`, { form: { profile: 'rdfs' } });
  }
  await page.goto(
    `/ui/explore?ds=${ds}&iri=${encodeURIComponent('http://example.org/resource/alice')}`,
  );
  const panel = page.getByRole('region', { name: 'Why not?', exact: true });
  await expect(panel).toBeVisible();
  await panel.getByText('Why not…?', { exact: true }).click();
  await panel.getByLabel('Why not value').fill('ex:Director');
  await panel.getByRole('button', { name: 'Find missing facts' }).click();
  await panel.getByText('Possibility 1: add 1 fact', { exact: true }).click();
  await panel.getByText('Verified derivation', { exact: true }).first().click();
  await panel.scrollIntoViewIfNeeded();
  await shoot(page, 'explore-why-not');
});

// The support-removal workflow uses the same bounded API fixtures as its browser
// regression. The capture keeps the repository's dark theme, scale and settle helper.
test('reasoning-support-preview', async ({ page }) => {
  const uri = (value: string) => ({ type: 'uri' as const, value });
  const rdfType = uri('http://www.w3.org/1999/02/22-rdf-syntax-ns#type');
  const cat = uri('urn:Cat');
  const dog = uri('urn:Dog');
  const focus = { type: 'bnode' as const, value: 'b0' };
  const finding = {
    check: 'disjoint-classes',
    rule: 'cax-dw',
    severity: 'inconsistency',
    focus,
    evidence: { classes: [cat, dog] },
    basis: 'asserted',
    message: 'The individual belongs to two disjoint classes.',
    justification: {
      facts: [
        {
          triple: [cat, uri('http://www.w3.org/2002/07/owl#disjointWith'), dog],
          graph: 'default',
          role: 'schema',
        },
        { triple: [focus, rdfType, cat], graph: 'default', role: 'assertion' },
        { triple: [focus, rdfType, dog], graph: 'default', role: 'assertion' },
      ],
    },
    justificationComplete: true,
  };
  await page.route(`**/api/v1/datasets/${DATASET}/reasoning/diagnostics**`, (route) =>
    route.fulfill({
      json: {
        diagnosticsFormat: 1,
        dataset: DATASET,
        commit: 7,
        computedAt: '2026-10-25T00:00:00Z',
        scope: { graph: 'default', inferences: { included: false }, closure: 'subclass' },
        status: 'violations-found',
        note: 'Checks selected consistency rules.',
        checks: [
          {
            id: finding.check,
            rules: ['cax-dw'],
            severity: 'inconsistency',
            status: 'violations',
            findings: 1,
            millis: 1,
          },
        ],
        findings: [finding],
      },
    }),
  );
  const id = '9d0c41e2-0000-4000-8000-000000000000';
  await page.route(`**/api/v1/datasets/${DATASET}/branches`, (route) => {
    if (route.request().method() !== 'POST') return route.fallback();
    return route.fulfill({
      status: 201,
      json: {
        name: route.request().postDataJSON().name,
        id,
        head: 42,
        from: { branch: 'main', seq: 7, branchId: 'original' },
      },
    });
  });
  await page.route(/\/org(?:%40|@)support-[^/]+\/patch\?/, (route) =>
    route.fulfill({
      json: {
        dryRun: true,
        wouldCommit: true,
        outcome: 'commit',
        head: 42,
        changes: { total: 1, limit: 1, truncated: false, quads: [] },
        entailments: {
          entailmentDiffFormat: 1,
          from: { selector: 'before', commit: 42 },
          to: { selector: 'after', commit: 43 },
          added: 0,
          removed: 1,
          sample: { added: [], removed: [[uri('urn:alice'), rdfType, uri('urn:Employee')]] },
          byPredicate: { [rdfType.value]: { added: 0, removed: 1 } },
          byClass: { 'urn:Employee': { added: 0, removed: 1 } },
          newFindings: [],
          sampleTruncated: false,
          findingsComplete: true,
          warnings: [],
        },
      },
    }),
  );
  await page.goto(`/ui/datasets/${DATASET}?tab=views`);
  await page.getByRole('checkbox', { name: 'Find minimal supports' }).check();
  await page.getByRole('button', { name: 'Run checks', exact: true }).click();
  await page.getByText('Minimal asserted supports', { exact: true }).first().click();
  await page.getByRole('button', { name: 'Remove on a branch', exact: true }).nth(1).click();
  const modal = page.getByRole('dialog', { name: 'Remove a support fact on a branch' });
  await modal.getByRole('combobox', { name: 'Program', exact: true }).selectOption('owl-rl');
  await modal.getByRole('button', { name: 'Create branch and preview' }).click();
  await expect(modal).toContainText('1 changed quad');
  await expect(modal).toContainText('1 removed');
  await shoot(page, 'reasoning-support-preview');
});

// The ontology editor on the mock's `uni` dataset (mock/ontology.mjs): the class tree with
// the frame of Professor, the asserted and inferred class trees side by side, a DL query
// with its answers, and the preview of a new subclass, which is cancelled so the mock
// keeps its ontology.
const UNI = 'http://example.org/uni#';

async function openTree(page: Page, kind: string, entity: string) {
  // The university has no IRI policies. Its mock server predates policy discovery.
  await page.route('**/api/v1/datasets/uni/ontology/iri-policy?*', (route) =>
    route.fulfill({ json: { policies: [] } }),
  );
  await page.goto(ontologyUrl({ ds: 'uni', kind, iri: UNI + entity }));
}

test('ontology-editor', async ({ page }) => {
  await openTree(page, 'Class', 'Professor');
  const classes = page.getByRole('tree', { name: 'Classes (asserted)' });
  await expect(classes.getByRole('button', { name: 'Agent', exact: true })).toBeVisible({
    timeout: 30_000,
  });
  // the selection opens Professor's ancestors, and the shot opens two more branches
  await expect(classes.getByRole('treeitem', { name: 'Professor' })).toBeVisible();
  for (const n of ['Organization', 'Student'])
    await classes.getByRole('button', { name: `Expand ${n}` }).click();
  await expect(page.locator('.frame [data-section="sub"]')).toContainText('teaches some Course');
  await shoot(page, 'ontology-editor');
});

test('ontology-properties', async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 886 });
  await openTree(page, 'ObjectProperty', 'headOf');
  const properties = page.getByRole('tree', { name: 'Object properties (asserted)' });
  await expect(properties.getByRole('treeitem', { name: 'head of' })).toBeVisible({
    timeout: 30_000,
  });
  await expect(page.locator('.frame [data-section="superProperties"]')).toContainText('works for');
  await shoot(page, 'ontology-properties');
});

test('ontology-individuals', async ({ page }) => {
  await openTree(page, 'NamedIndividual', 'ada');
  const individuals = page.getByRole('tree', { name: 'Individuals (asserted)' });
  await expect(individuals.getByRole('button', { name: 'Ada Lovelace', exact: true })).toBeVisible({
    timeout: 30_000,
  });
  for (const n of ['Course', 'Department', 'Graduate student', 'University'])
    await individuals.getByRole('button', { name: `Expand ${n}` }).click();
  await expect(page.locator('.frame [data-section="objectAssertions"]')).toContainText('Logic 101');
  await shoot(page, 'ontology-individuals');
});

test('ontology-inferred', async ({ page, request }) => {
  // Fixture preparation is explicit. The newly loaded page reads kept levels through GET,
  // and the dataset keeps a classification of the terminology alone.
  const classified = await request.post('/api/v1/datasets/uni/ontology/classify', {
    data: { imports: 'dataset', mode: 'lenient', assertions: false },
  });
  expect(classified.ok(), await classified.text()).toBe(true);
  await page.goto(
    `/ui/workbench/ontology?ds=uni&inferred=1&iri=${encodeURIComponent(`${UNI}Teacher`)}`,
  );
  const asserted = page.getByRole('tree', { name: 'Classes (asserted)' });
  const inferred = page.getByRole('tree', { name: 'Classes (kept inferred)', exact: true });
  await expect(inferred).toBeVisible({ timeout: 30_000 });
  for (const n of ['Agent', 'Person', 'Employee'])
    await asserted.getByRole('button', { name: `Expand ${n}` }).click();
  await inferred.getByRole('button', { name: 'Expand Teacher' }).click();
  await expect(inferred.getByRole('button', { name: 'Professor', exact: true })).toBeVisible();
  await shoot(page, 'ontology-inferred');
});

test('ontology-diff', async ({ page, request }) => {
  const classified = await request.post('/api/v1/datasets/uni/ontology/classify', {
    data: { imports: 'dataset', mode: 'lenient', assertions: false },
  });
  expect(classified.ok(), await classified.text()).toBe(true);
  await openTree(page, 'Class', 'Professor');
  const hierarchyMode = page.getByRole('group', { name: 'Hierarchy mode' });
  await expect(hierarchyMode.getByRole('button', { name: 'Diff', exact: true })).toBeVisible({
    timeout: 30_000,
  });
  await hierarchyMode.getByRole('button', { name: 'Diff', exact: true }).click();
  await expect(page.getByRole('heading', { name: /Asserted vs\. Inferred Diff/ })).toBeVisible({
    timeout: 30_000,
  });
  const classifyBtn = page.getByRole('button', { name: 'Classify tree', exact: true });
  if (await classifyBtn.isVisible()) await classifyBtn.click();
  const diffTree = page.locator('.diff-pane').getByRole('tree');
  await expect(diffTree).toBeVisible({ timeout: 30_000 });
  for (const n of ['Agent', 'Person', 'Employee', 'Teacher']) {
    const expand = diffTree.getByRole('button', { name: `Expand ${n}` });
    if (await expand.isVisible()) await expand.click();
  }
  await expect(
    diffTree.getByRole('button', { name: 'Professor', exact: true }).first(),
  ).toBeVisible();
  await expect(page.locator('.frame [data-section="sub"]')).toContainText('teaches some Course');
  await shoot(page, 'ontology-diff');
});

test('ontology-dl-query', async ({ page }) => {
  // the DL Query tab with the answers of a definition-shaped expression, the reasoning
  // label, and the frame of the instance the answers link to
  const q = 'Person and (teaches some Course)';
  await page.goto(
    `/ui/workbench/ontology?ds=uni&tab=dlquery&dl=${encodeURIComponent(q)}&iri=${encodeURIComponent(`${UNI}Professor`)}`,
  );
  const answers = page.getByRole('region', { name: 'DL query answers' });
  await expect(answers.getByRole('region', { name: 'Equivalent classes' })).toContainText(
    'Teacher',
    { timeout: 30_000 },
  );
  await expect(page.locator('.frame [data-section="sub"]')).toContainText('teaches some Course');
  await shoot(page, 'ontology-dl-query');
});

test('ontology-preview', async ({ page }) => {
  await page.route('**/api/v1/datasets/uni/ontology/iri-policy*', (route) =>
    route.fulfill({ json: { policies: [] } }),
  );
  await page.goto(`/ui/workbench/ontology?ds=uni&iri=${encodeURIComponent(`${UNI}Employee`)}`);
  await expect(page.locator('.frame')).toBeVisible({ timeout: 30_000 });
  await page.getByRole('button', { name: 'New', exact: true }).click();
  const create = page.getByRole('dialog', { name: 'New class' });
  await create.getByRole('textbox', { name: 'Label', exact: true }).fill('teaching assistant');
  await create.getByRole('button', { name: 'Preview' }).click();
  const preview = page.getByRole('dialog');
  await expect(preview.locator('[data-outcome]')).toHaveAttribute('data-outcome', 'commit');
  await shoot(page, 'ontology-preview');
  await preview.getByRole('button', { name: 'Cancel' }).click();
});

// The thesaurus editor on the mock's `thes` dataset (mock/skos.mjs): the concept tree with
// the polyhierarchy of Whales and its multilingual labels, the checks of the built-in SKOS
// shapes, and the preview of a drag that moves Bats under Flying animals, which is
// cancelled so the mock keeps its thesaurus.
const THES = 'http://example.org/thesaurus/';
const thesTree = (page: Page) => page.getByRole('tree', { name: 'Concepts' });

test('thesaurus-editor', async ({ page }) => {
  await page.goto(`/ui/workbench/thesaurus?ds=thes&iri=${encodeURIComponent(`${THES}whales`)}`);
  const tree = thesTree(page);
  await expect(page.getByRole('heading', { name: 'Whales' })).toBeVisible({ timeout: 30_000 });
  await expect(tree.getByRole('button', { name: 'Collapse Vertebrates' })).toBeVisible();
  const marine = tree.getByRole('button', { name: 'Expand Marine animals' });
  if (await marine.count()) await marine.first().click();
  await expect(tree.getByRole('button', { name: 'Whales', exact: true })).toHaveCount(2);
  await expect(
    page.getByRole('region', { name: 'Labels' }).locator('tr[data-lang="fr"]'),
  ).toContainText('Baleines');
  await shoot(page, 'thesaurus-editor');
});

test('thesaurus-checks', async ({ page }) => {
  await page.goto('/ui/workbench/thesaurus?ds=thes');
  await expect(
    thesTree(page).getByRole('button', { name: 'Vertebrates', exact: true }),
  ).toBeVisible({ timeout: 30_000 });
  await page.getByRole('tab', { name: 'Validation' }).click();
  await expect(page.getByRole('list', { name: 'Check results' })).toContainText('S13');
  await shoot(page, 'thesaurus-checks');
});

test('thesaurus-move', async ({ page }) => {
  await page.goto(`/ui/workbench/thesaurus?ds=thes&iri=${encodeURIComponent(`${THES}bats`)}`);
  const tree = thesTree(page);
  await expect(page.getByRole('heading', { name: 'Bats' })).toBeVisible({ timeout: 30_000 });
  const node = (name: string) => tree.getByRole('button', { name, exact: true }).first();
  await node('Bats').dragTo(node('Flying animals'));
  const preview = page.getByRole('dialog');
  await expect(preview).toContainText('Move Bats under Flying animals');
  await expect(preview.locator('[data-outcome]')).toHaveAttribute('data-outcome', 'commit');
  await shoot(page, 'thesaurus-move');
  await preview.getByRole('button', { name: 'Cancel' }).click();
});

// The visual SHACL shape editor on a small shapes graph: the shape tree with a node shape
// and its property shapes, and the form of the name property with its path and
// constraints, after a count edit that the editor holds as a draft.
const SHAPES = 'shapes';
const SG = 'http://example.org/shapes/';
const SHG = `${SG}graph`;

test('shape-editor', async ({ page, request }) => {
  const r = await request.post('/api/v1/datasets', {
    data: { dbName: SHAPES, dbType: 'persistent' },
  });
  expect([200, 201, 409]).toContain(r.status());
  if (r.status() !== 409) {
    const u = await request.post(`/${SHAPES}/update`, {
      headers: { 'Content-Type': 'application/sparql-update' },
      data: `PREFIX sh: <http://www.w3.org/ns/shacl#> PREFIX ex: <${SG}>
        PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
        INSERT DATA { GRAPH <${SHG}> {
          ex:PersonShape a sh:NodeShape ; sh:name "Person" ; sh:targetClass ex:Person ;
            sh:property ex:NameShape , ex:EmailShape , ex:EmployerShape .
          ex:NameShape a sh:PropertyShape ; sh:name "Name" ; sh:path ex:name ;
            sh:minCount 1 ; sh:maxCount 1 ; sh:datatype xsd:string .
          ex:EmailShape a sh:PropertyShape ; sh:name "Email" ; sh:path ex:email ;
            sh:pattern "^[^@]+@[^@]+$" ; sh:severity sh:Warning .
          ex:EmployerShape a sh:PropertyShape ; sh:name "Employer" ;
            sh:path ( ex:worksFor ex:organization ) ; sh:class ex:Company .
          ex:CompanyShape a sh:NodeShape ; sh:name "Company" ; sh:targetClass ex:Company .
        } }`,
    });
    expect(u.ok(), await u.text()).toBe(true);
  }
  await page.goto(`/ui/workbench/shapes?${new URLSearchParams({ ds: SHAPES, graph: SHG })}`);
  const tree = page.getByRole('tree', { name: 'SHACL shapes' });
  await expect(tree).toBeVisible({ timeout: 30_000 });
  const expand = tree.getByRole('button', { name: 'Expand Person', exact: true });
  if (await expand.count()) await expand.click();
  await tree.getByRole('button', { name: 'Employer', exact: true }).first().click();
  await expect(page.locator('.definition h2')).toBeVisible();
  // end the frame where the Description section starts, above the sticky draft footer, so
  // the form shows whole sections only
  await page.evaluate(() => window.scrollTo(0, 0));
  const height = await page.evaluate(() => {
    const next = document.querySelector('.definition section[aria-label="Description"]');
    const footer = document.querySelector('.draft-actions');
    if (!next || !footer) return null;
    return Math.ceil(next.getBoundingClientRect().top + footer.getBoundingClientRect().height);
  });
  expect(height).not.toBeNull();
  await page.setViewportSize({ width: 1440, height: Math.min(height!, 1400) });
  await shoot(page, 'shape-editor');
  await page.setViewportSize({ width: 1440, height: 900 });
});

test('shape-editor-preview', async ({ page }) => {
  // the preview of a draft that raises the name's minimum count, cancelled so the
  // mock keeps its shapes
  await page.goto(`/ui/workbench/shapes?${new URLSearchParams({ ds: SHAPES, graph: SHG })}`);
  const tree = page.getByRole('tree', { name: 'SHACL shapes' });
  await expect(tree).toBeVisible({ timeout: 30_000 });
  const expand = tree.getByRole('button', { name: 'Expand Person', exact: true });
  if (await expand.count()) await expand.click();
  await tree.getByRole('button', { name: 'Name', exact: true }).first().click();
  await page.getByRole('textbox', { name: 'minCount value 1', exact: true }).fill('2');
  await page.getByRole('button', { name: 'Apply minCount', exact: true }).click();
  await page.getByRole('button', { name: 'Preview commit', exact: true }).click();
  const preview = page.getByRole('dialog');
  await expect(preview.locator('[data-outcome]')).toHaveAttribute('data-outcome', 'commit');
  // the raw patch stays collapsed below the rendered change set
  await expect(preview.locator('details.raw')).not.toHaveAttribute('open', '');
  await shoot(page, 'shape-editor-preview');
  await preview.getByRole('button', { name: 'Cancel', exact: true }).click();
});

test('entity-history', async ({ page, request }) => {
  // the history of Professor on a branch with three small commits, one of them opened
  const branch = 'entity-history-shot';
  const uni = 'http://example.org/uni#';
  await request.post('/api/v1/datasets/uni/branches', { data: { name: branch } });
  for (const [message, body] of [
    ['Comment on Professor', `uni:Professor rdfs:comment "Teaches at least one course."@en`],
    ['Lecturer under Professor', 'uni:Lecturer rdfs:subClassOf uni:Professor'],
    ['German label for Professor', 'uni:Professor rdfs:label "Professorin"@de'],
  ]) {
    const u = await request.post(`/uni@${branch}/update`, {
      headers: { 'Content-Type': 'application/sparql-update', 'Sparkles-Commit-Message': message },
      data: `PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> PREFIX uni: <${uni}>
        INSERT DATA { ${body} }`,
    });
    expect(u.ok(), await u.text()).toBe(true);
  }
  await page.goto(
    `/ui/workbench/ontology?${new URLSearchParams({ ds: 'uni', branch, iri: `${uni}Professor`, view: 'history' })}`,
  );
  const commits = page.getByRole('list', { name: 'Commits that changed the entity' });
  await commits.getByRole('button', { name: /Comment on Professor/ }).click({ timeout: 30_000 });
  await expect(page.getByRole('list', { name: /Axioms commit \d+ changed/ })).toBeVisible();
  await shoot(page, 'entity-history');
  await request.delete(`/api/v1/datasets/uni/branches/${branch}?force=true`);
});

test('watches', async ({ page, request }) => {
  // the Watches page with a subtree watch on Professor and an entity watch on Student on a
  // branch, after three commits, with Professor's matched commits opened
  const branch = 'watches-shot';
  const uni = 'http://example.org/uni#';
  await request.delete('/api/v1/server/watches');
  await request.post('/api/v1/datasets/uni/branches', { data: { name: branch } });
  for (const data of [
    { dataset: 'uni', branch, entity: `${uni}Professor`, scope: 'subtree' },
    { dataset: 'uni', branch, entity: `${uni}Student` },
  ]) {
    const w = await request.post('/api/v1/server/watches', { data });
    expect(w.ok(), await w.text()).toBe(true);
  }
  for (const [message, body] of [
    ['Lecturer under Professor', 'uni:Lecturer rdfs:subClassOf uni:Professor'],
    ['Label for Lecturer', 'uni:Lecturer rdfs:label "Lecturer"@en'],
    ['Comment on Student', `uni:Student rdfs:comment "Enrolled in at least one course."@en`],
  ]) {
    const u = await request.post(`/uni@${branch}/update`, {
      headers: { 'Content-Type': 'application/sparql-update', 'Sparkles-Commit-Message': message },
      data: `PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> PREFIX uni: <${uni}>
        INSERT DATA { ${body} }`,
    });
    expect(u.ok(), await u.text()).toBe(true);
  }
  await page.goto('/ui/watches');
  await page.getByRole('button', { name: `${uni}Professor` }).click({ timeout: 30_000 });
  await expect(
    page.getByRole('list', { name: 'Matched commits' }).getByRole('listitem'),
  ).toHaveCount(2);
  await shoot(page, 'watches');
  await request.delete('/api/v1/server/watches');
  await request.delete(`/api/v1/datasets/uni/branches/${branch}?force=true`);
});

test('ontology-discussions', async ({ page, request }) => {
  // Professor's Discussion view with a thread that mentions a colleague and has a reply,
  // a thread on one of its axioms and a resolved one, written as the editor writes them
  const branch = 'discussions-shot';
  const uni = 'http://example.org/uni#';
  const oa = 'http://www.w3.org/ns/oa#';
  await request.post('/api/v1/datasets/uni/branches', { data: { name: branch } });
  const ago = (h: number) => new Date(Date.now() - h * 3_600_000).toISOString();
  const note = (id: string, who: string, h: number, text: string, more: string) =>
    `<urn:uuid:${id}> a oa:Annotation ; oa:hasBody <urn:uuid:${id}#body> ;
       dcterms:creator <urn:x-sparkles:user:${who}> ;
       dcterms:created "${ago(h)}"^^xsd:dateTime ; ${more} .
     <urn:uuid:${id}#body> a oa:TextualBody ; rdf:value ${JSON.stringify(text)} .`;
  const triples = [
    note(
      't1',
      'ana',
      26,
      'Should a professor always teach? @bo, the restriction below says so.',
      `oa:motivatedBy oa:commenting ; oa:hasTarget uni:Professor ; disc:resolved false ;
       schema:mentions <urn:x-sparkles:user:bo>`,
    ),
    note(
      'r1',
      'bo',
      20,
      'Emeritus professors do not. Let us move it to a subclass.',
      'oa:motivatedBy oa:replying ; oa:hasTarget <urn:uuid:t1>',
    ),
    note(
      't2',
      'bo',
      3,
      'Is Employee the right parent, or should this be Person?',
      `oa:motivatedBy oa:commenting ; oa:hasTarget <urn:uuid:t2#target> ; disc:resolved false .
       <urn:uuid:t2#target> a oa:SpecificResource ; oa:hasSource uni:Professor ;
         oa:hasSelector <urn:uuid:t2#sel> .
       <urn:uuid:t2#sel> a oa:TextQuoteSelector ;
         oa:exact "SubClassOf(uni:Professor uni:Employee)"`,
    ),
    note(
      't3',
      'ana',
      50,
      'Add a German label.',
      `oa:motivatedBy oa:commenting ; oa:hasTarget uni:Professor ; disc:resolved true ;
       disc:resolvedBy <urn:x-sparkles:user:bo>`,
    ),
  ];
  const u = await request.post(`/uni@${branch}/update`, {
    headers: {
      'Content-Type': 'application/sparql-update',
      'Sparkles-Commit-Message': 'Discuss Professor',
    },
    data: `PREFIX oa: <${oa}> PREFIX dcterms: <http://purl.org/dc/terms/>
      PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
      PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> PREFIX schema: <https://schema.org/>
      PREFIX disc: <urn:x-sparkles:discussion#> PREFIX uni: <${uni}>
      INSERT DATA { GRAPH <urn:x-sparkles:discussions:default> { ${triples.join('\n')} } }`,
  });
  expect(u.ok(), await u.text()).toBe(true);
  await page.goto(
    `/ui/workbench/ontology?${new URLSearchParams({ ds: 'uni', branch, iri: `${uni}Professor`, view: 'discussion' })}`,
  );
  const threads = page.getByRole('list', { name: 'Threads on the entity' });
  await expect(threads.getByRole('article')).toHaveCount(2, { timeout: 30_000 });
  await page
    .getByRole('textbox', { name: 'Comment' })
    .fill('@ana, I drafted the subclass on the session branch.');
  await shoot(page, 'ontology-discussions');
  await request.delete(`/api/v1/datasets/uni/branches/${branch}?force=true`);
});

test('ontology-bulk', async ({ page, request }) => {
  // the Bulk edits tab with a find and replace in the English labels and its listed changes
  const branch = 'bulk-shot';
  await request.post('/api/v1/datasets/uni/branches', { data: { name: branch } });
  await page.goto(
    `/ui/workbench/ontology?${new URLSearchParams({ ds: 'uni', branch, tab: 'bulk' })}`,
  );
  const form = page.getByRole('form', { name: 'Find and replace' });
  await expect(form).toBeVisible({ timeout: 30_000 });
  await form.getByRole('textbox', { name: 'Find' }).fill('student');
  await form.getByRole('textbox', { name: 'Replace with' }).fill('learner');
  await form.getByRole('combobox', { name: 'Language' }).selectOption('tag');
  await form.getByRole('textbox', { name: 'Tag' }).fill('en');
  await form.getByRole('button', { name: 'Find' }).click();
  await expect(page.getByRole('region', { name: 'Changes' }).locator('tbody tr')).toHaveCount(2);
  await shoot(page, 'ontology-bulk');
  await request.delete(`/api/v1/datasets/uni/branches/${branch}?force=true`);
});

test('ontology-imports', async ({ page, request }) => {
  // the Imports tab with a cycle between two library graphs, an unresolved import, an import
  // resolved through the import map and one fetched into a graph
  const branch = 'imports-shot';
  const owl = 'http://www.w3.org/2002/07/owl#';
  await request.post('/api/v1/datasets/uni/branches', { data: { name: branch } });
  const u = await request.post(`/uni@${branch}/update`, {
    headers: { 'Content-Type': 'application/sparql-update' },
    data: `INSERT DATA {
      <http://example.org/uni> <${owl}imports> <http://example.org/core>, <http://example.org/people>,
        <http://imports.mock/units.ttl>, <http://purl.example.org/geo> .
      GRAPH <http://example.org/core> { <http://example.org/core> <${owl}imports> <http://example.org/terms> }
      GRAPH <http://example.org/terms> { <http://example.org/terms> <${owl}imports> <http://example.org/core> }
      GRAPH <http://example.org/people-v2> { <http://example.org/people-v2> a <${owl}Ontology> }
    }`,
  });
  expect(u.ok(), await u.text()).toBe(true);
  const etag = async () =>
    (await request.get('/api/v1/datasets/uni/ontology/imports')).headers()['etag'] ?? '';
  const m = await request.patch('/api/v1/datasets/uni/ontology/imports', {
    headers: { 'If-Match': await etag() },
    data: { set: { 'http://example.org/people': 'http://example.org/people-v2' } },
  });
  expect(m.ok(), await m.text()).toBe(true);
  const f = await request.post(`/api/v1/datasets/uni/ontology/imports/fetch?branch=${branch}`, {
    data: { iri: 'http://imports.mock/units.ttl' },
  });
  expect(f.ok(), await f.text()).toBe(true);
  await page.goto(
    `/ui/workbench/ontology?${new URLSearchParams({ ds: 'uni', branch, tab: 'imports' })}`,
  );
  await expect(page.getByRole('table', { name: 'Import map' })).toBeVisible({ timeout: 30_000 });
  await expect(page.getByLabel('Imports closure').getByText('cycle')).toHaveCount(2);
  await shoot(page, 'ontology-imports');
  await request.patch('/api/v1/datasets/uni/ontology/imports', {
    headers: { 'If-Match': await etag() },
    data: { remove: ['http://example.org/people', 'http://imports.mock/units.ttl'] },
  });
  await request.delete(`/api/v1/datasets/uni/branches/${branch}?force=true`);
});
