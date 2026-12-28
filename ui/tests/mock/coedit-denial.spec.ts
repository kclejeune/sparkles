import { expect, test, type Page } from '@playwright/test';
import { emit, holdStreams, snapshot } from './coedit-stream';

const peer = { sessionId: 'other', displayName: 'Visible peer', mode: 'viewing' };
const denied = { status: 403, json: { code: 'graph-forbidden', error: 'Graph denied' } };
const badges = '[data-coedit-presence]';
const status = '[data-coedit-status]';

async function branchReader(page: Page, branch: string, mainWrite = false) {
  expect(
    (await page.request.post('/api/v1/datasets/uni/branches', { data: { name: branch } })).ok(),
  ).toBe(true);
  let session = 'original';
  await page.clock.install();
  await holdStreams(page);
  await page.route('**/api/v1/auth/config', (route) =>
    route.fulfill({ json: { enabled: true, methods: ['password'] } }),
  );
  await page.route('**/api/v1/auth/me', (route) =>
    route.fulfill({
      json: {
        authEnabled: true,
        principal: { kind: 'user', name: 'sam' },
        method: 'session',
        csrfToken: session,
        server: [],
        datasets: mainWrite ? { uni: 'write' } : {},
        canMintTokens: false,
        logout: true,
      },
    }),
  );
  const streams: string[] = [];
  const joins: string[] = [];
  page.on('request', (req) => {
    const url = new URL(req.url());
    if (url.pathname.endsWith('/coedit/stream')) streams.push(url.searchParams.get('sessionId')!);
    if (url.pathname.endsWith('/coedit/presence') && req.method() === 'POST')
      joins.push(req.postDataJSON().sessionId);
  });
  async function open(graph = '') {
    const params = new URLSearchParams({
      ds: 'uni',
      branch,
      iri: 'http://example.org/uni#Missing',
    });
    if (graph) params.set('graph', graph);
    const head = page.waitForResponse(
      (r) => r.url().includes('/api/v1/datasets/uni/ontology?') && r.url().includes('view=head'),
    );
    await page.goto('/ui/workbench/ontology?' + params);
    expect((await head).status()).toBe(200);
    await expect(page.getByText('The ontology neither declares nor uses this IRI.')).toBeVisible();
  }
  async function refresh(token: string) {
    session = token;
    await page.evaluate(async (path) => {
      const { auth } = await import(/* @vite-ignore */ path);
      await auth.load();
    }, '/ui/src/lib/auth.svelte.ts');
  }
  return { open, refresh, joins, streams };
}

for (const code of [403, 404]) {
  test(`a masked branch head cannot start heartbeats after a ${code} stream refusal`, async ({
    page,
  }) => {
    const r = await branchReader(page, 'masked-' + code);
    await page.route('**/api/v1/datasets/uni/ontology?*view=head*', async (route) => {
      const response = await route.fetch();
      const head = await response.json();
      await route.fulfill({
        response,
        json: {
          ...head,
          entities: {},
          header: { iri: null, versionIri: null, imports: [], annotations: [] },
        },
      });
    });
    await page.route('**/coedit/stream*', (route) => route.fulfill({ ...denied, status: code }));
    await page.route('**/coedit/presence*', (route) => route.fulfill(denied));
    await r.open();
    await expect(page.locator(status)).toBeVisible();
    await page.clock.runFor(45_000);
    expect(r.streams).toHaveLength(1);
    expect(r.joins).toEqual([]);
    await expect(page.locator(badges)).toHaveCount(0);
  });
}

test('an empty readable graph joins only after its stream admits the missing entity', async ({
  page,
}) => {
  const r = await branchReader(page, 'readable-empty');
  const admit = Promise.withResolvers<void>();
  await page.route('**/coedit/stream*', async (route) => {
    const params = new URL(route.request().url()).searchParams;
    expect(params.get('graph')).toBe('urn:open');
    expect(params.get('branch')).toBe('readable-empty');
    await admit.promise;
    return route.fulfill(snapshot);
  });
  await page.route('**/coedit/presence*', (route) => {
    if (route.request().method() === 'DELETE') return route.fulfill({ status: 204 });
    expect(route.request().postDataJSON()).toMatchObject({ graph: 'urn:open', mode: 'viewing' });
    return route.fulfill({ json: { editors: [peer] } });
  });
  try {
    await r.open('urn:open');
    await expect.poll(() => r.streams.length).toBe(1);
    await page.clock.runFor(41_000);
    expect(r.joins).toEqual([]);
    admit.resolve();
    await expect(page.locator(badges)).toContainText(peer.displayName);
    await page.clock.runFor(21_000);
    await expect.poll(() => r.joins).toEqual([r.streams[0], r.streams[0]]);
  } finally {
    admit.resolve();
  }
});

for (const source of ['heartbeat 403', 'heartbeat 404', 'access-changed']) {
  test(`a terminal ${source} denial clears peers until a new session is admitted`, async ({
    page,
  }) => {
    const r = await branchReader(page, 'revoked-' + source.replace(' ', '-'));
    await page.route('**/coedit/stream*', (route) =>
      route.fulfill({
        ...snapshot,
        body:
          'event: presence\ndata: ' +
          JSON.stringify({ action: 'snapshot', editors: [peer] }) +
          '\n\n',
      }),
    );
    await page.route('**/coedit/presence*', (route) => {
      if (route.request().method() === 'DELETE') return route.fulfill({ status: 204 });
      if (source !== 'access-changed' && r.joins.length > 1 && r.streams.length === 1)
        return route.fulfill({ ...denied, status: source === 'heartbeat 404' ? 404 : 403 });
      return route.fulfill({ json: { editors: [peer] } });
    });
    await r.open('urn:open');
    await expect(page.locator(badges)).toContainText(peer.displayName);
    await expect.poll(() => r.joins.length).toBe(1);
    const first = r.streams[0];
    if (source !== 'access-changed') await page.clock.runFor(21_000);
    else await emit(page, first, 'error', { code: 'access-changed', error: 'Access changed' });
    await expect(page.locator(status)).toBeVisible();
    await expect(page.locator(badges)).toHaveCount(0);
    const count = r.joins.length;
    await emit(page, first, 'presence', { action: 'snapshot', editors: [peer] });
    await r.refresh('original');
    await page.clock.runFor(45_000);
    await expect(page.locator(badges)).toHaveCount(0);
    expect(r.joins).toHaveLength(count);
    expect(r.streams).toEqual([first]);
    await r.refresh('replacement');
    await expect(page.locator(badges)).toContainText(peer.displayName);
    await expect(page.locator(status)).toHaveCount(0);
    expect(r.streams).toHaveLength(2);
    expect(r.streams[1]).not.toBe(first);
    await expect.poll(() => r.joins.at(-1)).toBe(r.streams[1]);
  });
}

test('a writer on main keeps viewing a read-only branch after an editing refusal', async ({
  page,
}) => {
  const branch = 'view-after-edit';
  const r = await branchReader(page, branch, true);
  const modes: string[] = [];
  const leaves: string[] = [];
  await page.route('**/coedit/stream*', (route) => route.fulfill(snapshot));
  await page.route('**/coedit/presence*', (route) => {
    const req = route.request();
    if (req.method() === 'DELETE') {
      leaves.push(req.url());
      return route.fulfill({ status: 204 });
    }
    const { mode } = req.postDataJSON();
    modes.push(mode);
    if (mode === 'editing') return route.fulfill(denied);
    const displayName = 'Viewing reply ' + modes.length;
    return route.fulfill({ json: { editors: [{ ...peer, displayName }] } });
  });
  const params = new URLSearchParams({
    ds: 'uni',
    branch,
    iri: 'http://example.org/uni#Professor',
  });
  await page.goto('/ui/workbench/ontology?' + params);
  await expect(page.locator(badges)).toContainText('Viewing reply 1');
  const first = r.streams[0];
  const frame = page.locator('.frame[data-iri]');
  await frame.getByRole('button', { name: 'Add annotation', exact: true }).first().click();
  await frame.getByRole('textbox', { name: 'Value', exact: true }).fill('Draft');
  await expect.poll(() => modes).toEqual(['viewing', 'editing', 'viewing']);
  await expect(page.locator(badges)).toContainText('Viewing reply 3');
  await r.refresh('original');
  for (const reply of [4, 5]) {
    await page.clock.runFor(20_000);
    await expect(page.locator(badges)).toContainText('Viewing reply ' + reply);
  }
  await expect.poll(() => modes).toEqual(['viewing', 'editing', 'viewing', 'viewing', 'viewing']);
  expect(r.streams).toEqual([first]);
  expect(new Set(r.joins)).toEqual(new Set([first]));
  expect(leaves).toEqual([]);
  await expect(page.locator(status)).toHaveCount(0);
  await emit(page, first, 'presence', {
    action: 'join',
    editors: [{ ...peer, displayName: 'Later peer' }],
  });
  await expect(page.locator(badges)).toContainText('Later peer');
});
