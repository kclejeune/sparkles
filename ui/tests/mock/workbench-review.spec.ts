import { test, expect } from '@playwright/test';

test('document conversion, semantic verdicts, DL results and checked support', async ({ page }) => {
  let commit = 0;
  await page.route('**/api/v1/datasets/uni/ontology?*', async (route) => {
    const url = new URL(route.request().url());
    if (url.searchParams.get('view') === 'diagram') {
      expect(url.searchParams.get('at')).toBe('commit:' + commit);
      return route.fulfill({
        json: { commit, nodes: [{ iri: 'urn:A', kinds: ['Class'] }], edges: [], truncated: true },
      });
    }
    const response = await route.fetch();
    commit = (await response.json()).commit;
    await route.fulfill({ response });
  });
  await page.route('**/api/v1/datasets/uni/schema/profiles?*', (route) => {
    expect(new URL(route.request().url()).searchParams.get('at')).toBe('commit:' + commit);
    return route.fulfill({
      json: { snapshot: { commit }, classes: [{ class: 'urn:A', instances: 37 }] },
    });
  });
  await page.route('**/api/v1/datasets/uni/ontology/parse', (route) => {
    expect(route.request().postDataJSON()).toEqual({ as: 'document', text: 'Class: <urn:A>' });
    return route.fulfill({
      json: {
        manchester: 'Class: <urn:A>',
        ofn: 'Ontology(Declaration(Class(<urn:A>)))',
        axioms: [],
      },
    });
  });
  await page.route('**/api/v1/datasets/uni/branches', (route) =>
    route.fulfill({
      json: {
        branches: [
          { name: 'main', head: commit },
          { name: 'comparison', head: commit + 10 },
        ],
      },
    }),
  );
  await page.route('**/api/v1/datasets/uni/ontology/diff?*', (route) => {
    const params = new URL(route.request().url()).searchParams;
    expect(params.get('fromBranch')).toBe('comparison');
    expect(params.get('toBranch')).toBe('main');
    expect(params.get('from')).toBe(String(commit + 10));
    expect(new URL(route.request().url()).searchParams.get('semantic')).toBe('true');
    const side = { edges: [], truncated: false };
    return route.fulfill({
      json: {
        fromBranch: 'comparison',
        toBranch: 'main',
        from: commit + 10,
        to: commit,
        added: [{ manchester: 'A SubClassOf B', effect: 'ineffectual' }],
        removed: [],
        hierarchy: { added: side, removed: side, complete: true },
      },
    });
  });
  await page.route('**/api/v1/datasets/uni/ontology/classify?*', (route) => {
    const action = route.request().postDataJSON();
    if (action.justify) {
      expect(action.justify).toBe('SubClassOf(<urn:A> <urn:B>)');
      return route.fulfill({ json: { commit, support: [{ manchester: 'A SubClassOf B' }] } });
    }
    expect(action.engine).toBe('external');
    return route.fulfill({
      json: { commit, consistent: true, axioms: ['SubClassOf(<urn:A> <urn:B>)'] },
    });
  });
  await page.goto('/ui/workbench/ontology?ds=uni&tab=review');
  const tool = page.getByLabel('Review tool');
  await page.getByLabel('Manchester document', { exact: true }).fill('Class: <urn:A>');
  await page.getByRole('button', { name: 'Convert document' }).click();
  await expect(page.getByText('Canonical Manchester')).toBeVisible();
  await tool.selectOption('Semantic diff');
  await page.getByLabel('From branch').selectOption('comparison');
  await page.getByText('Compare commits').click();
  await expect(page.getByText('ineffectual', { exact: true })).toBeVisible();
  await tool.selectOption('Classification');
  await page.getByLabel('Reasoner').selectOption('external');
  await page.getByRole('button', { name: 'Classify', exact: true }).click();
  await expect(page.getByText('Classification · consistent')).toBeVisible();
  await tool.selectOption('Justification');
  await page.getByLabel('Axiom in functional syntax or JSON').fill('SubClassOf(<urn:A> <urn:B>)');
  await page.getByText('Find support').click();
  await expect(page.getByText('A SubClassOf B')).toBeVisible();
  await tool.selectOption('Schema diagram');
  await page.getByText('Draw schema').click();
  await expect(page.getByText(/server truncated this diagram/)).toBeVisible();
  await page.getByText('Entities and observed counts').click();
  await expect(page.getByText(/37 instances/)).toBeVisible();
});

test('a refactoring applies the previewed body and commit tag', async ({ page }) => {
  let commit = 0;
  await page.route('**/api/v1/datasets/uni/ontology?*', async (route) => {
    const response = await route.fetch();
    commit = (await response.json()).commit;
    await route.fulfill({ response });
  });
  const calls: { tag: string; body: unknown }[] = [];
  await page.route('**/api/v1/datasets/uni/ontology/axioms?*', (route) => {
    const req = route.request();
    if (req.method() !== 'POST') return route.continue();
    calls.push({ tag: req.headers()['if-match'], body: req.postDataJSON() });
    if (new URL(req.url()).searchParams.has('dryRun'))
      return route.fulfill({
        json: {
          dryRun: true,
          head: commit,
          wouldCommit: true,
          outcome: 'commit',
          commit: { inserted: 3, deleted: 3 },
        },
      });
    return route.fulfill({ json: { committed: true, commit: { seq: commit + 1 } } });
  });
  await page.goto('/ui/workbench/ontology?ds=uni&tab=review&iri=urn:A');
  await page.getByLabel('Review tool').selectOption('Refactor');
  await page.getByRole('combobox', { name: 'Operation', exact: true }).selectOption('merge');
  await page.getByLabel('Replacement IRI').fill('urn:B');
  await page.getByText('Preview refactoring').click();
  await expect(page.getByLabel('Replacement IRI')).toBeDisabled();
  await page.getByText('Apply refactoring').click();
  await expect.poll(() => calls.length).toBe(2);
  expect(calls[0].tag).toBeTruthy();
  expect(calls[0].body).toMatchObject({
    graph: 'default',
    refactor: { op: 'merge', iri: 'urn:A', replacement: 'urn:B' },
  });
  expect(calls[1]).toEqual(calls[0]);
});

test('branch grants control editing and a sequence reservation always targets main', async ({
  page,
  request,
}) => {
  const name = 'dev-f4-test';
  expect((await request.post('/api/v1/datasets/uni/branches', { data: { name } })).ok()).toBe(true);
  try {
    await page.route(/\/api\/v1\/auth\/me(\?|$)/, (route) => {
      const branch = new URL(route.request().url()).searchParams.get('branch') ?? 'main';
      return route.fulfill({
        json: {
          branch,
          authEnabled: true,
          principal: { kind: 'token', name: 'curator' },
          method: 'bearer',
          server: [],
          datasets: { uni: branch === name ? 'write' : 'read' },
        },
      });
    });
    await page.route('**/api/v1/datasets/uni/ontology/iri-policy?*', (route) => {
      expect(new URL(route.request().url()).searchParams.get('branch')).toBe(name);
      return route.fulfill({
        json: {
          policies: [
            { resource: 'terms', policy: { namespace: 'urn:ex:', rule: { kind: 'sequence' } } },
          ],
        },
      });
    });
    let reservations = 0;
    let failRefresh = false;
    await page.route('**/api/v1/datasets/uni/ontology?*', (route) => {
      if (!failRefresh) return route.continue();
      failRefresh = false;
      return route.fulfill({ status: 503, json: { error: 'Head temporarily unavailable' } });
    });
    await page.route('**/api/v1/datasets/uni/catalog/resources/terms/mint', (route) => {
      reservations++;
      if (reservations === 1) return route.fulfill({ status: 403, json: { error: 'Forbidden' } });
      failRefresh = true;
      expect(route.request().postDataJSON()).toEqual({});
      return route.fulfill({ json: { iri: 'urn:ex:0001', receipt: {} } });
    });
    await page.goto('/ui/workbench/ontology?ds=uni');
    await expect(page.getByRole('tree', { name: 'Classes (asserted)' })).toBeVisible();
    const create = page.getByRole('button', { name: 'New', exact: true });
    await expect(create).toHaveCount(0);
    await page.goto('/ui/workbench/ontology?ds=uni&branch=' + name);
    await create.click();
    const dialog = page.getByRole('dialog', { name: 'New class' });
    await expect(dialog.getByLabel('Label', { exact: true })).toHaveValue('');
    await expect(dialog.getByText('Reserve IRI')).toBeEnabled();
    const refreshed = page.waitForResponse('**/api/v1/auth/me?branch=' + name);
    await page.evaluate(
      async (path) => (await import(/* @vite-ignore */ path)).auth.load(),
      '/ui/src/lib/auth.svelte.ts',
    );
    await (await refreshed).finished();
    await expect(dialog).toBeVisible();
    await dialog.getByText('Reserve IRI').click();
    await expect(dialog.getByRole('alert')).toContainText(
      'on main requires Query access to the entire dataset and Update access',
    );
    await expect(dialog.getByText('Preview', { exact: true })).toBeDisabled();
    await dialog.getByText('Reserve IRI').click();
    await expect(dialog.getByText('urn:ex:0001')).toBeVisible();
    await expect(dialog.getByText('Retry graph refresh')).toBeVisible();
    await expect(dialog.getByText('Preview', { exact: true })).toBeDisabled();
    await dialog.getByText('Retry graph refresh').click();
    await expect(dialog.getByText('Preview', { exact: true })).toBeEnabled();
    expect(reservations).toBe(2);
  } finally {
    await request.delete(`/api/v1/datasets/uni/branches/${name}?force=true`);
  }
});

test('history checks the axiom diff even when no changed triple names the entity', async ({
  page,
}) => {
  const iri = 'http://example.org/uni#Department';
  await page.route('**/api/v1/datasets/uni/commits?*', (route) => {
    if (new URL(route.request().url()).searchParams.get('limit') !== '10') return route.continue();
    return route.fulfill({
      json: { commits: [{ seq: 1, message: 'Changed a restriction' }], next: false },
    });
  });
  await page.route('**/api/v1/datasets/uni/ontology/diff?*', (route) => {
    const p = new URL(route.request().url()).searchParams;
    expect([p.get('entity'), p.get('from'), p.get('to')]).toEqual([iri, '0', '1']);
    return route.fulfill({
      json: {
        addedCount: 1,
        removedCount: 0,
        added: [
          { ofn: 'SubClassOf(uni:Department ObjectSomeValuesFrom(uni:member uni:Professor))' },
        ],
        removed: [],
        truncated: false,
      },
    });
  });
  await page.goto('/ui/workbench/ontology?ds=uni&view=history&iri=' + encodeURIComponent(iri));
  await page.getByText('Compare axiom history including blank nodes').click();
  await page.getByText('Commit 1 · Changed a restriction').click();
  await expect(page.getByText(/ObjectSomeValuesFrom\(uni:member/)).toBeVisible();
});

for (const { kind, evidence, restricted, infer } of [
  { kind: 'Class', evidence: { included: true, stale: false }, restricted: false, infer: true },
  {
    kind: 'AnnotationProperty',
    evidence: { included: true, stale: false },
    restricted: false,
    infer: false,
  },
  { kind: 'DataProperty', evidence: { included: false }, restricted: false, infer: false },
  {
    kind: 'ObjectProperty',
    evidence: { included: true, stale: false },
    restricted: true,
    infer: false,
  },
]) {
  test(
    'inferred filter retains valid ' + kind + ' hits when another path fails',
    async ({ page }) => {
      const ok = 'urn:match',
        fail = 'urn:missing';
      const calls: URL[] = [];
      if (restricted)
        await page.route('**/api/v1/auth/me', (route) =>
          route.fulfill({
            json: {
              authEnabled: true,
              principal: { kind: 'token', name: 'reader' },
              method: 'bearer',
              server: [],
              datasets: { uni: 'read' },
              restricted: { uni: { graphs: true } },
            },
          }),
        );
      await page.route('**/api/v1/datasets/uni/ontology/search?*', (route) =>
        route.fulfill({
          json: {
            commit: 17,
            inferences: evidence,
            results: [{ iri: fail }, { iri: ok }],
          },
        }),
      );
      await page.route('**/api/v1/datasets/uni/ontology/hierarchy?*', (route) => {
        const u = new URL(route.request().url());
        if (![ok, fail].includes(u.searchParams.get('iri') ?? '')) return route.continue();
        calls.push(u);
        if (u.searchParams.get('iri') === fail || u.searchParams.has('inferences'))
          return route.fulfill({ status: 422, json: { error: 'Unsupported path' } });
        return route.fulfill({
          json: {
            commit: 17,
            node: { iri: ok, label: 'Resolved match', children: 0, parents: 0 },
            children: [],
            total: 0,
          },
        });
      });
      await page.goto('/ui/workbench/ontology?ds=uni&kind=' + kind + '&inferences=true');
      await page.getByRole('searchbox', { name: 'Filter', exact: true }).fill('match');
      await expect(page.getByRole('button', { name: 'Resolved match', exact: true })).toBeVisible({
        timeout: 4000,
      });
      expect(calls.some((u) => u.searchParams.has('inferences'))).toBe(infer);
      expect(calls.every((u) => u.searchParams.get('at') === 'commit:17')).toBe(true);
    },
  );
}

test('refused previews retain their evidence and never allow apply', async ({ page }) => {
  await page.route('**/api/v1/datasets/uni/ontology/axioms?*', (route) => {
    if (route.request().method() !== 'POST') return route.continue();
    return route.fulfill({
      status: 422,
      json: {
        dryRun: true,
        head: 77,
        outcome: 'rejected',
        wouldCommit: false,
        error: 'Blocked by guard',
        validation: {
          status: 'rejected',
          blocking: 1,
          results: [{ message: 'Missing preferred label' }],
        },
        commit: { inserted: 2, deleted: 1 },
      },
    });
  });
  await page.goto('/ui/workbench/ontology?ds=uni&tab=review&iri=urn:A');
  await page.getByLabel('Review tool').selectOption('Refactor');
  await page.getByLabel('Replacement IRI').fill('urn:B');
  await page.getByText('Preview refactoring').click();
  await expect(page.getByText('Blocked by guard')).toBeVisible();
  await expect(page.getByText(/rejected · \+2 −1/)).toBeVisible();
  await page.getByText(/Write validation · rejected/).click();
  await expect(page.getByText(/Missing preferred label/)).toBeVisible();
  await expect(page.getByText('Apply refactoring')).toBeDisabled();
});

test('a live head update keeps both semantic diff revisions selected', async ({ page }) => {
  let head = 20;
  await page.route('**/api/v1/datasets/uni/ontology?*', async (route) => {
    const response = await route.fetch();
    await route.fulfill({ response, json: { ...(await response.json()), commit: head } });
  });
  await page.route('**/api/v1/datasets/uni/branches', (route) =>
    route.fulfill({
      json: {
        branches: [
          { name: 'main', head },
          { name: 'comparison', head: 42 },
        ],
      },
    }),
  );
  let advance!: () => void;
  const updated = new Promise<void>((resolve) => {
    advance = resolve;
  });
  await page.route('**/api/v1/datasets/uni/change-feed?*', async (route) => {
    await updated;
    await route.fulfill({
      contentType: 'text/event-stream',
      body: 'event: commit\ndata: {"seq":21}\n\n',
    });
  });
  await page.goto('/ui/workbench/ontology?ds=uni&tab=review');
  await page.getByLabel('Review tool').selectOption('Semantic diff');
  await page.getByLabel('From branch').selectOption('comparison');
  await page.getByLabel('From commit').fill('17');
  await page.getByLabel('To commit').fill('12');
  head = 21;
  advance();
  await expect(page.getByLabel('To commit')).toHaveAttribute('max', '21');
  await expect(page.getByLabel('From branch')).toHaveValue('comparison');
  await expect(page.getByLabel('From commit')).toHaveValue('17');
  await expect(page.getByLabel('To branch')).toHaveValue('main');
  await expect(page.getByLabel('To commit')).toHaveValue('12');
});
