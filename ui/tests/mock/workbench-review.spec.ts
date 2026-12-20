import { test, expect } from '@playwright/test';

test('document conversion, semantic verdicts, DL results and checked support', async ({ page }) => {
  let commit = 0;
  await page.route('**/$/ontology/uni?*', async (route) => {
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
  await page.route('**/$/schema/uni/profiles?*', (route) => {
    expect(new URL(route.request().url()).searchParams.get('at')).toBe('commit:' + commit);
    return route.fulfill({
      json: { snapshot: { commit }, classes: [{ class: 'urn:A', instances: 37 }] },
    });
  });
  await page.route('**/$/ontology/uni/parse', (route) => {
    expect(route.request().postDataJSON()).toEqual({ as: 'document', text: 'Class: <urn:A>' });
    return route.fulfill({
      json: {
        manchester: 'Class: <urn:A>',
        ofn: 'Ontology(Declaration(Class(<urn:A>)))',
        axioms: [],
      },
    });
  });
  await page.route('**/$/ontology/uni/diff?*', (route) => {
    expect(new URL(route.request().url()).searchParams.get('semantic')).toBe('true');
    const side = { edges: [], truncated: false };
    return route.fulfill({
      json: {
        from: 0,
        to: commit,
        added: [{ manchester: 'A SubClassOf B', effect: 'ineffectual' }],
        removed: [],
        hierarchy: { added: side, removed: side, complete: true },
      },
    });
  });
  await page.route('**/$/ontology/uni/classify?*', (route) => {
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
  await page.route('**/$/ontology/uni?*', async (route) => {
    const response = await route.fetch();
    commit = (await response.json()).commit;
    await route.fulfill({ response });
  });
  const calls: { tag: string; body: unknown }[] = [];
  await page.route('**/$/ontology/uni/axioms?*', (route) => {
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
  expect((await request.post('/$/branches/uni', { data: { name } })).ok()).toBe(true);
  try {
    await page.route(/\/\$\/whoami(\?|$)/, (route) => {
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
    await page.route('**/$/ontology/uni/iri-policy?*', (route) => {
      expect(new URL(route.request().url()).searchParams.get('branch')).toBe(name);
      return route.fulfill({
        json: {
          policies: [
            { resource: 'terms', policy: { namespace: 'urn:ex:', rule: { kind: 'sequence' } } },
          ],
        },
      });
    });
    await page.route('**/$/resources/terms/mint/uni', (route) => {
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
    await dialog.getByLabel('Label', { exact: true }).fill('New entity');
    await expect(dialog.getByText('Preview')).toBeDisabled();
    await dialog.getByText('Reserve IRI').click();
    await expect(dialog.getByText('urn:ex:0001')).toBeVisible();
    await expect(dialog.getByText('Preview')).toBeEnabled();
  } finally {
    await request.delete('/$/branches/uni/' + name + '?force=true');
  }
});

test('history checks the axiom diff even when no changed triple names the entity', async ({
  page,
}) => {
  const iri = 'http://example.org/uni#Department';
  await page.route('**/$/commits/uni?*', (route) => {
    if (new URL(route.request().url()).searchParams.get('limit') !== '10') return route.continue();
    return route.fulfill({
      json: { commits: [{ seq: 1, message: 'Changed a restriction' }], next: false },
    });
  });
  await page.route('**/$/ontology/uni/diff?*', (route) => {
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
