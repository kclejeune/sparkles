// The memory browser against the mock (C18 §8.7): the Memory tab of a resource on the
// Explore page, with citations, status badges, conflicts and history, and the Memory
// page's sections. The mock's `org` dataset has agent notes with C17 reifiers.

import { expect, test } from '@playwright/test';
import { expectNoSidewaysScroll, phone } from '../phone';

const ANA = 'http://example.org/resource/ana';

test('the Memory tab lists facts with citations, badges and history', async ({ page }) => {
  await page.goto(`/ui/explore?ds=org&iri=${encodeURIComponent(ANA)}&view=memory`);
  await expect(
    page.getByRole('group', { name: 'Resource views' }).getByRole('button', { name: 'Memory' }),
  ).toHaveAttribute('aria-pressed', 'true');
  const memory = page.getByLabel('Memory', { exact: true });
  const facts = memory.getByRole('region', { name: /Facts about/ });
  await expect(facts).toContainText('member of');
  await expect(facts).toContainText('res:payments');
  await expect(facts).toContainText('ana@example.org');
  await expect(facts.getByText('unreviewed').first()).toBeVisible();
  await expect(facts.getByText('reviewed', { exact: true }).first()).toBeVisible();
  // a conflict shows both values with their citations
  const conflict = facts.getByRole('note').filter({ hasText: 'Conflict' });
  await expect(conflict).toContainText('Nov 14, 2025');
  await expect(conflict).toContainText('Nov 17, 2025');

  // a citation expands to its graph, source, quote, time, principal and confidence
  const row = facts.getByRole('article', { name: 'ex:memberOf' });
  // the card shows its provenance without a click: who wrote it, from which source
  await expect(row).toContainText('agent-7');
  await expect(row).toContainText('Ana moved to the payments team this week.');
  await expect(row).toContainText('confidence 0.90');
  // the reifier waits behind its disclosure
  await expect(row).not.toContainText('rdf:reifies');
  await row.getByText('Inspect RDF & provenance').click();
  await expect(row).toContainText('rdf:reifies <<( res:ana ex:memberOf res:payments )>>');
  await row.getByRole('button', { name: /^\[\d+\]$/ }).click();
  const citation = memory.getByRole('definition').filter({ hasText: 'quote' });
  await expect(citation).toContainText('https://example.org/notes/2026-10-08');
  await expect(citation).toContainText('Ana moved to the payments team this week.');
  await expect(citation).toContainText('2026-10-08T09:14:03Z');
  await expect(citation).toContainText('agent-7');
  await expect(citation).toContainText('0.90');

  // the history shows the superseded team and what replaced it
  const history = memory.getByRole('list', { name: 'History' });
  await expect(history).toContainText('res:platform');
  await expect(history).toContainText(/superseded on 2026-10-08 by \[\d+\]/);
  // a timeline pairs the old value with the one that replaced it
  await expect(history.getByRole('listitem').first()).toContainText('res:payments');
  await memory.getByRole('checkbox', { name: 'Show superseded' }).check();
  await expect(facts.getByText('superseded')).toBeVisible();

  // a graph filter keeps that graph's facts
  await memory.getByRole('listbox', { name: 'Graphs' }).selectOption('https://example.org/hr');
  await expect(facts).not.toContainText('res:payments');
  await expect(facts).toContainText('ana@example.org');
});

test('the Memory page shows agents, sources, activity, branches and settings', async ({ page }) => {
  await page.goto('/ui/memory?ds=org');
  await expect(page.getByRole('link', { name: 'Memory' })).toHaveAttribute('aria-current', 'page');
  const agents = page.getByRole('region', { name: 'Agents' });
  await expect(agents).toContainText('agent-7');
  await expect(agents).toContainText('agent-9');
  await expect(agents).toContainText('https://example.org/notes/');
  await expect(agents.getByRole('row', { name: /agent-7/ })).toContainText('3');
  await expect(page.getByRole('region', { name: 'Sources' })).toContainText(
    'https://example.org/notes/2026-10-08',
  );
  const activity = page.getByRole('region', { name: 'Recent activity' });
  await expect(activity.getByRole('listitem').first()).toContainText(
    'Stand-up notes of 2026-10-08',
  );
  await expect(page.getByRole('region', { name: 'Review branches' })).toContainText('scratch-s2');
  await expect(page.getByRole('region', { name: 'Memory settings' })).toContainText(
    'https://example.org/notes/*',
  );

  await page
    .getByRole('search', { name: 'Search memory' })
    .getByRole('searchbox', { name: 'Search memory' })
    .fill('payments team');
  await page.keyboard.press('Enter');
  const search = page.getByRole('region', { name: 'Memory search results' });
  await expect(search).toContainText('Payments team');
  await expect(search.getByRole('region', { name: /Facts about/ }).first()).toBeVisible();
});

// A phone keeps every card at its content height. The page is a scroll container as tall as
// the content area, and its rows once shrank to fit that height, which squeezed the Search
// memory card to a sliver and let the cards below overlap it. `foaf` has no agent facts (the
// empty cards), `org` has them.
test.describe('on a phone', () => {
  test.use({ ...phone, viewport: { width: 390, height: 844 } });

  for (const ds of ['foaf', 'org']) {
    test(`the Memory page's cards keep their height and do not overlap (${ds})`, async ({
      page,
    }) => {
      await page.goto(`/ui/memory?ds=${ds}`);
      await expect(page.getByRole('search', { name: 'Search memory' })).toBeVisible();
      await expect(page.getByRole('region', { name: 'Agents' })).toBeVisible();
      await expect(page.locator('main .spinner')).toHaveCount(0);

      const boxes = await page.evaluate(() =>
        [...document.querySelectorAll('.page :is(.tabs, section.panel)')].map((e) => {
          const r = e.getBoundingClientRect();
          return {
            name: e.getAttribute('aria-label'),
            top: r.top,
            bottom: r.bottom,
            // the full height of the content, whatever the box was squeezed to
            content: e.scrollHeight,
            height: r.height,
          };
        }),
      );
      expect(boxes.length).toBeGreaterThan(5);
      for (const [i, b] of boxes.entries()) {
        expect(b.height, `${b.name} is clipped`).toBeGreaterThanOrEqual(b.content - 1);
        // one column at this width: a card starts below the bottom of the one before it
        if (i > 0)
          expect(b.top, `${b.name} overlaps ${boxes[i - 1].name}`).toBeGreaterThanOrEqual(
            boxes[i - 1].bottom - 1,
          );
      }
      // the search card sits fully above the Agents card
      const [search, agents] = [
        await page.getByRole('search', { name: 'Search memory' }).boundingBox(),
        await page.getByRole('region', { name: 'Agents' }).boundingBox(),
      ];
      expect(search!.y + search!.height).toBeLessThanOrEqual(agents!.y + 1);
      await expectNoSidewaysScroll(page, `the Memory page of ${ds}`);
    });
  }
});

test('disagreement, per-citation confidence and missing withdrawal history stay scoped', async ({
  page,
}) => {
  await page.route('**/api/v1/datasets/org/memory/recall', (r) => {
    const fact = { s: '<' + ANA + '>', p: '<urn:team>', o: '"red"', citation: 1 };
    const other = { ...fact, o: '"blue"', citation: 2 };
    return r.fulfill({
      json: {
        dataset: 'org',
        commit: 42,
        prefixes: {},
        truncated: false,
        entities: [
          { iri: fact.s, types: [], hop: 0, facts: [fact, other, { ...fact, citation: 3 }] },
        ],
        conflicts: [{ s: fact.s, p: fact.p, values: [fact, other] }],
        citations: [
          {
            id: 1,
            source: '<urn:a>',
            graph: 'g',
            recordedBy: 'alice',
            scope: 'work',
            confidence: '0.25',
            validFrom: '2024',
            observedAt: '2025',
            reviewedAt: '2026',
          },
          {
            id: 2,
            source: '<urn:b>',
            graph: 'g',
            recordedBy: 'bob',
            scope: 'home',
            confidence: 0.65,
          },
          {
            id: 3,
            source: '<urn:c>',
            graph: 'g',
            recordedBy: 'bob',
            scope: 'work',
            confidence: 0.95,
          },
        ],
        superseded: [{ ...fact, o: '"withdrawn"', graph: 'g', reifier: 'r' }],
      },
    });
  });
  await page.goto('/ui/explore?ds=org&iri=' + encodeURIComponent(ANA) + '&view=memory');
  const m = page.getByLabel('Memory', { exact: true });
  await expect(m).toContainText('Incomplete history');
  await expect(m).toContainText('Conflict');
  await expect(m).toContainText('confidence 0.25');
  await expect(m).toContainText('confidence 0.95');
  await m.getByTitle('Show citation 1').first().click();
  const citation = m.getByRole('definition');
  for (const text of ['2024', '2025', '42', '2026']) await expect(citation).toContainText(text);
  await m.getByLabel('Scope', { exact: true }).selectOption('work');
  await expect(m).not.toContainText('blue');
  await expect(m).not.toContainText('Conflict');
  await m.getByLabel('Recorded by', { exact: true }).selectOption('bob');
  await expect(citation).toHaveCount(0);
  await expect(m).not.toContainText('confidence 0.25');
  await m.getByLabel('Source', { exact: true }).selectOption('<urn:c>');
  await expect(m).toContainText('confidence 0.95');
  await expect(m).not.toContainText('withdrawn');
});
test('the live inbox shows effective memory settings and saved tool parameters', async ({
  page,
}) => {
  await page.route('**/api/v1/datasets/org/stored-queries', (r) =>
    r.fulfill({
      json: {
        queries: [
          {
            name: 'read_team',
            mcp: true,
            version: { version: 2 },
            parameters: { member: { type: 'iri', required: true } },
          },
          { name: 'hidden', mcp: false },
        ],
      },
    }),
  );
  await page.goto('/ui/memory?ds=org&tab=inbox');
  await page.getByText('Effective memory policy and saved tool schemas').click();
  await expect(page.getByText(/Unreviewed graphs ·/)).toContainText('https://example.org/notes/*');
  await page.getByText('read_team · v2').click();
  await expect(page.locator('details pre')).toContainText('member');
  await expect(page.locator('details')).not.toHaveCount(0);
  await expect(page.getByText('hidden', { exact: true })).toHaveCount(0);
});

test('memory provenance listings and recall use the same named graph and revision', async ({
  page,
}) => {
  const requests: string[] = [];
  await page.route('**/org/sparql*', async (route) => {
    if (route.request().postData()?.includes('GRAPH ?g')) {
      const params = new URL(route.request().url()).searchParams;
      requests.push([params.get('named-graph-uri'), params.get('at')].join(' '));
    }
    await route.continue();
  });
  await page.goto('/ui/memory?ds=org&graph=urn:g&at=commit:1');
  await expect.poll(() => requests.length).toBe(3);
  expect(requests).toEqual(Array(3).fill('urn:g commit:1'));
  const search = page.getByRole('searchbox', { name: 'Search memory' });
  await search.fill('team');
  const sent = page.waitForRequest('**/api/v1/datasets/org/memory/recall');
  await search.press('Enter');
  expect((await sent).postDataJSON()).toMatchObject({
    query: 'team',
    graphs: ['urn:g'],
    at: 'commit:1',
  });
});

test('production citations keep agent attribution separate from unavailable metadata', async ({
  page,
}) => {
  const subject = '<' + ANA + '>';
  await page.route('**/api/v1/datasets/org/memory/recall', (r) =>
    r.fulfill({
      json: {
        dataset: 'org',
        commit: 3,
        prefixes: {},
        conflicts: [],
        truncated: false,
        entities: [
          {
            iri: subject,
            types: [],
            hop: 0,
            facts: [{ s: subject, p: '<urn:team>', o: '"red"', citation: 1 }],
          },
        ],
        citations: [
          {
            id: 1,
            graph: 'urn:notes',
            reifier: '<urn:r>',
            by: '<urn:x-sparkles:principal:agent-7>',
            at: '2026-10-08T09:14:03Z',
            confidence: '0.80',
            status: 'unreviewed',
          },
        ],
      },
    }),
  );
  await page.goto('/ui/explore?ds=org&iri=' + encodeURIComponent(ANA) + '&view=memory');
  const m = page.getByLabel('Memory', { exact: true });
  await m.getByTitle('Show citation 1').first().click();
  const citation = m.getByRole('definition');
  await expect(citation).toContainText('agent-7');
  await expect(citation).toContainText('2026-10-08T09:14:03Z');
  await expect(citation).toContainText('0.80');
  await expect(citation).toContainText('unreviewed');
  for (const field of ['Recorded by', 'Scope', 'Validity', 'Observation', 'Review']) {
    await expect(
      citation.locator('.kv').filter({ has: page.getByText(field, { exact: true }) }),
    ).toContainText('unknown');
  }
  await expect(m.getByLabel('Recorded by', { exact: true })).toHaveCount(0);
  await expect(m.getByLabel('Scope', { exact: true })).toHaveCount(0);
});

test('recall in Similar, Memory and Explore reads the selected branch and not main', async ({
  page,
}) => {
  const calls: string[] = [];
  page.on('request', (req) => {
    const { pathname, search } = new URL(req.url());
    if (pathname.endsWith('/recall')) calls.push(pathname + search);
  });
  const read = async () => {
    await expect.poll(() => calls.length).toBeGreaterThan(0);
    expect(new Set(calls)).toEqual(
      new Set(['/api/v1/datasets/org/memory/recall?branch=scratch-s2']),
    );
    calls.length = 0;
  };
  await page.goto('/ui/similar?ds=org&branch=scratch-s2&mode=recall&q=team');
  await page.getByRole('button', { name: 'Search', exact: true }).click();
  await read();
  await page.goto('/ui/memory?ds=org&branch=scratch-s2');
  const search = page.getByRole('searchbox', { name: 'Search memory' });
  await search.fill('team');
  await search.press('Enter');
  await read();
  await page.goto(
    '/ui/explore?ds=org&branch=scratch-s2&iri=' + encodeURIComponent(ANA) + '&view=memory',
  );
  await read();
});
