// The scrubber of the dataset page's History panel: the class hierarchy, the entailments and
// the shape violations of the commit under the handle, and the marks of the commits that
// changed meaning. The dataset is built commit by commit:
//
//   1  data      ada is a Person
//   2  ontology  Person ⊑ Agent
//   3  data      bob is a Person, ada has a name
//   4  shapes    a shape for Person
//   5  data      bob has a name
//   6  reason    the inferences are materialized

import { expect, test, type APIRequestContext, type Page } from '@playwright/test';
import { follow, hold, offline } from '../helpers/held';

test.describe.configure({ mode: 'serial', timeout: 120_000 });

const PREFIXES = `PREFIX ex: <http://example.org/scrub#>
PREFIX owl: <http://www.w3.org/2002/07/owl#>
PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
PREFIX sh: <http://www.w3.org/ns/shacl#>`;
const SHAPE = `@prefix ex: <http://example.org/scrub#> . @prefix sh: <http://www.w3.org/ns/shacl#> .
ex:PersonShape a sh:NodeShape ; sh:targetClass ex:Person ;
  sh:property [ sh:path ex:name ; sh:minCount 1 ] .`;

async function build(request: APIRequestContext) {
  const made = await request.post('/api/v1/datasets', {
    data: { dbName: 'scrubbed', dbType: 'persistent' },
  });
  if (made.status() === 409) return;
  expect(made.ok()).toBe(true);
  for (const insert of [
    'ex:ada a ex:Person',
    'ex:Person a owl:Class ; rdfs:subClassOf ex:Agent . ex:Agent a owl:Class',
    'ex:bob a ex:Person . ex:ada ex:name "Ada"',
    'ex:PersonShape a sh:NodeShape ; sh:targetClass ex:Person',
    'ex:bob ex:name "Bob"',
  ]) {
    const r = await request.post('/scrubbed/update', {
      headers: { 'Content-Type': 'application/sparql-update' },
      data: `${PREFIXES} INSERT DATA { ${insert} }`,
    });
    expect(r.ok(), insert).toBe(true);
  }
  const guard = await request.put('/api/v1/datasets/scrubbed/settings/validation', {
    data: { mode: 'warn', shapes: { inline: SHAPE } },
  });
  expect(guard.ok()).toBe(true);
  expect((await request.post('/api/v1/datasets/scrubbed/reasoning?profile=rdfs')).ok()).toBe(true);
  await expect
    .poll(
      async () => (await (await request.get('/api/v1/datasets/scrubbed/commits')).json()).head,
      {
        timeout: 60_000,
      },
    )
    .toBe(6);
}

test.beforeAll(async ({ request }) => build(request));

const slider = (page: Page) => page.getByRole('region', { name: 'Meaning time slider' });
const handle = (page: Page) => slider(page).getByRole('slider', { name: 'Commit' });
const card = (page: Page, name: string) => page.getByRole('region', { name, exact: true });
const hierarchy = (page: Page) => card(page, 'Class hierarchy');
const state = (page: Page, name: string, value: string) =>
  expect(card(page, name)).toHaveAttribute('data-state', value);

async function open(page: Page, ds = 'scrubbed') {
  await page.goto(`/ui/datasets/${ds}`);
  await page.getByRole('button', { name: 'Scrub', exact: true }).click();
  await expect(handle(page)).toBeVisible({ timeout: 30_000 });
}

/** Step to commit `seq` with the arrow keys and wait for its deltas. */
async function stepTo(page: Page, seq: number) {
  const now = Number(await handle(page).getAttribute('aria-valuenow'));
  for (let i = 0; i < Math.abs(now - seq); i++)
    await handle(page).press(seq < now ? 'ArrowLeft' : 'ArrowRight');
  await expect(handle(page)).toHaveAttribute('aria-valuenow', String(seq));
  await expect(hierarchy(page)).toContainText(`commit ${seq - 1} → commit ${seq}`);
  await state(page, 'Class hierarchy', 'ready');
}

/** The reads of a commit under the handle, from now on. */
function positionReads(page: Page): URL[] {
  const asked: URL[] = [];
  page.on('request', (r) => {
    const u = new URL(r.url());
    if (/^\/api\/v1\/datasets\/scrubbed\/commits\/commit:/.test(decodeURIComponent(u.pathname)))
      asked.push(u);
  });
  return asked;
}

test('the arrow keys move all three deltas from commit to commit', async ({ page }) => {
  await open(page);
  await expect(handle(page)).toHaveAttribute('aria-valuenow', '6');
  await stepTo(page, 2);
  await expect(hierarchy(page)).toContainText('classes +2 −0, links +1 −0');
  await expect(card(page, 'Entailments')).toContainText('+1 −0');
  await expect(card(page, 'Shape violations')).toContainText('1 → 1 results');
  await stepTo(page, 3);
  await expect(hierarchy(page)).toContainText('classes no change, links no change');
  await expect(card(page, 'Shape violations')).toContainText('Introduced · 1');
  await expect(card(page, 'Shape violations')).toContainText('Resolved · 1');
  await stepTo(page, 5);
  await expect(card(page, 'Shape violations')).toContainText('1 → 0 results');
  await expect(slider(page).getByRole('status')).toContainText('Shape violations: 1 → 0 results');
});

test('commits that changed meaning are marked apart from data commits', async ({ page }) => {
  await open(page);
  const marks = slider(page).locator('[data-mark="meaning"]');
  await expect(marks).toHaveCount(2);
  await expect(marks.nth(0)).toHaveAttribute('data-commits', '2-2');
  await expect(marks.nth(1)).toHaveAttribute('data-commits', '4-4');
  await expect(page.getByText('2 commits changed meaning, some not classified')).toBeVisible();
  // the log starts at commit 1, so nothing is claimed about the creation of the dataset
  await expect(slider(page).locator('[data-mark="unknown"]')).toHaveAttribute(
    'data-commits',
    '0-0',
  );
  await stepTo(page, 4);
  await expect(handle(page)).toHaveAttribute('aria-valuetext', /Changed shapes/);
  await stepTo(page, 3);
  await expect(handle(page)).toHaveAttribute('aria-valuetext', /Data only/);
  await expect(page.getByRole('row').filter({ hasText: 'ontology' })).toHaveCount(1);
});

test('a refused change log leaves the commits unmarked and says so', async ({ page }) => {
  await page.route('**/api/v1/datasets/scrubbed/changes?*', offline);
  await open(page);
  await expect(page.getByText('Commits are not marked.')).toContainText('offline');
  await expect(slider(page).locator('[data-mark]')).toHaveCount(0);
  await stepTo(page, 5);
  await expect(handle(page)).not.toHaveAttribute('aria-valuetext', /Data only/);
});

test('a late reply of an earlier position never replaces the current one', async ({ page }) => {
  await open(page);
  await stepTo(page, 3);
  const late = await hold(
    page,
    (u) =>
      u.pathname === '/api/v1/datasets/scrubbed/ontology/diff' && u.searchParams.get('to') === '2',
    (r) => r.fallback(),
  );
  await handle(page).press('ArrowLeft');
  await late.asked;
  // what is on screen is of the commit before, and says so
  await state(page, 'Class hierarchy', 'stale');
  await expect(hierarchy(page)).toContainText('commit 2 → commit 3');
  await stepTo(page, 5);
  await late.release();
  await state(page, 'Class hierarchy', 'ready');
  await expect(hierarchy(page)).toContainText('commit 4 → commit 5');
  await expect(hierarchy(page)).not.toContainText('+2');
});

test('a held arrow key reads only the commit it stops on', async ({ page }) => {
  await open(page);
  await stepTo(page, 6);
  const asked: string[] = [];
  page.on('request', (r) => {
    const u = new URL(r.url());
    if (u.pathname === '/api/v1/datasets/scrubbed/ontology/diff')
      asked.push(u.searchParams.get('to')!);
  });
  await handle(page).evaluate((el) => {
    for (let i = 0; i < 4; i++)
      el.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft', bubbles: true }));
  });
  await expect(hierarchy(page)).toContainText('commit 1 → commit 2');
  expect(asked).toEqual(['2']);
});

test('a drag updates the deltas while the button is still down', async ({ page }) => {
  await open(page);
  await state(page, 'Class hierarchy', 'ready');
  await handle(page).scrollIntoViewIfNeeded();
  const read = await hold(
    page,
    (u) =>
      u.pathname === '/api/v1/datasets/scrubbed/ontology/diff' && u.searchParams.get('to') === '2',
    (r) => r.fallback(),
  );
  const box = (await handle(page).boundingBox())!;
  const y = box.y + box.height / 2;
  await page.mouse.move(box.x + box.width / 2, y);
  await page.mouse.down();
  const track = (await slider(page).locator('.track').boundingBox())!;
  // commits 0 to 6 are evenly spaced between the ends of the track
  await page.mouse.move(track.x + 14 + ((track.width - 28) * 2) / 6, y, { steps: 4 });
  await expect(handle(page)).toHaveAttribute('aria-valuenow', '2');
  await read.asked;
  await state(page, 'Class hierarchy', 'stale');
  await expect(hierarchy(page)).toContainText('commit 5 → commit 6');
  await read.release();
  await expect(hierarchy(page)).toContainText('classes +2 −0');
  await state(page, 'Class hierarchy', 'ready');
  await page.mouse.up();
  await expect(hierarchy(page)).toContainText('commit 1 → commit 2');
});

test('a failed read is unavailable, not a commit without changes, and recovers', async ({
  page,
}) => {
  await open(page);
  await stepTo(page, 3);
  let down = true;
  await page.route('**/api/v1/datasets/scrubbed/ontology/diff?*', (r) =>
    down ? offline(r) : r.fallback(),
  );
  await handle(page).press('ArrowLeft');
  await state(page, 'Class hierarchy', 'unavailable');
  await expect(hierarchy(page)).toContainText('offline');
  await expect(hierarchy(page)).not.toContainText('no change');
  // the other two deltas do not go down with it
  await state(page, 'Entailments', 'ready');
  await state(page, 'Shape violations', 'ready');
  down = false;
  await hierarchy(page).getByRole('button', { name: 'Retry' }).click();
  await expect(hierarchy(page)).toContainText('classes +2 −0, links +1 −0');
});

test('the recorded meaning is unsupported and the current meaning comes back', async ({ page }) => {
  await open(page);
  await stepTo(page, 2);
  await page.getByRole('button', { name: 'Recorded meaning' }).click();
  await state(page, 'Entailments', 'unsupported');
  await state(page, 'Shape violations', 'unsupported');
  await expect(card(page, 'Entailments')).toContainText('does not report which rules and shapes');
  await expect(hierarchy(page)).toContainText('classes +2 −0');
  await page.getByRole('button', { name: 'Current meaning' }).click();
  await expect(card(page, 'Entailments')).toContainText('+1 −0');
});

test('a dataset without a program or shapes says so', async ({ page }) => {
  await open(page, 'cells');
  await state(page, 'Entailments', 'unsupported');
  await expect(card(page, 'Entailments')).toContainText('no reasoning program');
  await state(page, 'Shape violations', 'unsupported');
  await expect(card(page, 'Shape violations')).toContainText('no write-time validation');
});

test('the first deltas are of the commit the slider shows, whatever head is by then', async ({
  page,
}) => {
  const asked: string[] = [];
  page.on('request', (r) => {
    const path = new URL(r.url()).pathname;
    if (/^\/api\/v1\/datasets\/scrubbed\/commits\/./.test(path))
      asked.push(decodeURIComponent(path));
  });
  const catalog = await hold(
    page,
    (u) =>
      u.pathname === '/api/v1/datasets/scrubbed/commits' && u.searchParams.get('limit') === '500',
    // the catalog was read before a write that made commit 6
    async (r) => {
      const answer = await r.fetch();
      const body = await answer.json();
      const commits = body.commits.filter((c: { seq: number }) => c.seq <= 5);
      await r.fulfill({ response: answer, json: { ...body, head: 5, commits } });
    },
  );
  await page.goto('/ui/datasets/scrubbed');
  await page.getByRole('button', { name: 'Scrub', exact: true }).click();
  await catalog.asked;
  await state(page, 'Class hierarchy', 'loading');
  await catalog.release();
  await expect(handle(page)).toHaveAttribute('aria-valuenow', '5');
  await expect(hierarchy(page)).toContainText('commit 4 → commit 5');
  expect(new Set(asked)).toEqual(new Set(['/api/v1/datasets/scrubbed/commits/commit:5']));
});

test('a catalog that cannot be read leaves the deltas unavailable, and Retry reads it', async ({
  page,
}) => {
  let down = true;
  await page.route('**/api/v1/datasets/scrubbed/commits?limit=500*', (r) =>
    down ? offline(r) : r.fallback(),
  );
  await page.goto('/ui/datasets/scrubbed');
  await page.getByRole('button', { name: 'Scrub', exact: true }).click();
  await state(page, 'Class hierarchy', 'unavailable');
  await state(page, 'Entailments', 'unavailable');
  down = false;
  await hierarchy(page).getByRole('button', { name: 'Retry' }).click();
  await expect(handle(page)).toHaveAttribute('aria-valuenow', '6');
  await expect(hierarchy(page)).toContainText('commit 5 → commit 6');
});

test('a refresh that cannot read the catalog does not bring the old deltas back', async ({
  page,
}) => {
  await open(page);
  await state(page, 'Class hierarchy', 'ready');
  let down = true;
  await page.route('**/api/v1/datasets/scrubbed/commits?limit=500*', (r) =>
    down ? offline(r) : r.fallback(),
  );
  const asked = positionReads(page);
  const refresh = slider(page).getByRole('button', { name: 'Refresh', exact: true });
  await refresh.click();
  await state(page, 'Class hierarchy', 'unavailable');
  // longer than a handle has to rest before its commit is read
  await page.waitForTimeout(500);
  for (const name of ['Class hierarchy', 'Entailments', 'Shape violations'])
    await state(page, name, 'unavailable');
  expect(asked).toEqual([]);
  down = false;
  await refresh.click();
  await state(page, 'Class hierarchy', 'ready');
  await expect(hierarchy(page)).toContainText('commit 5 → commit 6');
});

for (const [how, leave] of [
  [
    'closing the scrubber',
    (page: Page) => page.getByRole('button', { name: 'Scrub', exact: true }).click(),
  ],
  ['switching the branch', (page: Page) => follow(page, '/ui/datasets/scrubbed?branch=later')],
] as const) {
  test(`${how} while the catalog is read starts no read of its commits`, async ({
    page,
    request,
  }) => {
    const made = await request.post('/api/v1/datasets/scrubbed/branches', {
      data: { name: 'later' },
    });
    expect([200, 201, 409]).toContain(made.status());
    const asked = positionReads(page);
    const catalog = await hold(
      page,
      (u) =>
        u.pathname === '/api/v1/datasets/scrubbed/commits' &&
        u.searchParams.get('limit') === '500' &&
        !u.searchParams.has('branch'),
      (r) => r.fallback(),
    );
    await page.goto('/ui/datasets/scrubbed');
    await page.getByRole('button', { name: 'Scrub', exact: true }).click();
    await catalog.asked;
    await leave(page);
    if (how === 'closing the scrubber') await expect(slider(page)).toHaveCount(0);
    else await expect(page.getByRole('button', { name: 'Scrub', exact: true })).toBeVisible();
    await catalog.release();
    await page.waitForTimeout(500);
    expect(asked.filter((u) => !u.searchParams.has('branch')).map(String)).toEqual([]);
  });
}

test('entailments follow the program of the branch on screen', async ({ page, request }) => {
  const post = async (path: string, options: Parameters<typeof request.post>[1] = {}) => {
    const r = await request.post(path, options);
    expect(r.ok(), path).toBe(true);
  };
  const update = (target: string, insert: string) =>
    post(`/${target}/update`, {
      headers: { 'Content-Type': 'application/sparql-update' },
      data: `${PREFIXES} INSERT DATA { ${insert} }`,
    });
  const recorded = (profile: string, query = '') =>
    expect
      .poll(
        async () =>
          (await (await request.get(`/api/v1/datasets/programs/reasoning${query}`)).json()).profile,
        {
          timeout: 60_000,
        },
      )
      .toBe(profile);
  await post('/api/v1/datasets', { data: { dbName: 'programs', dbType: 'persistent' } });
  await update('programs', 'ex:knows a owl:SymmetricProperty');
  await post('/api/v1/datasets/programs/reasoning?profile=rdfs');
  await recorded('rdfs');
  await post('/api/v1/datasets/programs/branches', { data: { name: 'dev' } });
  await post('/api/v1/datasets/programs/reasoning?profile=owl-rl&branch=dev');
  await recorded('owl-rl', '?branch=dev');
  await update('programs', 'ex:ada ex:knows ex:bob');
  await update('programs@dev', 'ex:ada ex:knows ex:bob');

  // the same change: only the program of `dev` derives the other direction
  await open(page, 'programs');
  await expect(card(page, 'Entailments')).toContainText('no change');
  await page.goto('/ui/datasets/programs?branch=dev');
  await state(page, 'Entailments', 'ready');
  await expect(card(page, 'Entailments')).toContainText('+1 −0');
});
