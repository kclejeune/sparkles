// Phase 4 UI/UX Overhaul DOM tests:
// - P1-3: Dataset Overview shadcn-svelte Tabs, URL ?tab= persistence, #hash deep-linking,
//         and at most 1 filled primary button per tab/region.
// - P1-6: OntoFrame header: label on row 1, prefixed/middle-truncated IRI + copy on row 2,
//         Rename visible, Delete moved into DropdownMenu "More", co-editing status only when
//         available or failed.
// - P1-7: Ontology 4 primary tabs + Tools DropdownMenu + mobile bottom Sheet authoring;
//         Shapes mobile bottom Sheet authoring & collapsed mobile chrome;
//         Thesaurus single-row height-aligned toolbar, New DropdownMenu (Concept/Scheme),
//         and "Scheme details" label.

import { flushSync, mount, tick, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { app, toasts } from './app.svelte';
import { auth } from './auth.svelte';
import { middleTruncateIri, shouldShowCoeditStatus } from './components/OntoFrameHeader.svelte';
import OntoFrame from './components/OntoFrame.svelte';
import DatasetPageHost from './phase4-dataset-host.test-fixture.svelte';
import OntologyPage from '../routes/workbench/ontology/+page.svelte';
import ShapesPage from '../routes/workbench/shapes/+page.svelte';
import ThesaurusPage from '../routes/workbench/thesaurus/+page.svelte';

const navState = $state({
  url: new URL('http://localhost/ui/datasets/foaf'),
  params: { name: 'foaf' } as Record<string, string>,
});

const gotoMock = vi.fn(async (href: string | URL) => {
  navState.url = new URL(String(href), 'http://localhost');
  flushSync();
});

vi.mock('$app/navigation', () => ({
  goto: (href: string | URL) => gotoMock(href),
  beforeNavigate: vi.fn(),
}));
vi.mock('$app/paths', () => ({
  resolve: (p: string, params?: Record<string, string>) => {
    let out = p;
    if (params) {
      for (const [k, v] of Object.entries(params)) {
        out = out.replace(`[${k}]`, encodeURIComponent(v));
      }
    }
    return `/ui${out === '/' ? '' : out}`;
  },
}));
vi.mock('$app/state', () => ({
  page: {
    get url() {
      return navState.url;
    },
    get params() {
      return navState.params;
    },
  },
}));

const mounted: ReturnType<typeof mount>[] = [];

function mountComp<T extends Record<string, any>>(Comp: any, props: T = {} as T) {
  const host = document.createElement('div');
  document.body.appendChild(host);
  const inst = mount(Comp, { target: host, props });
  mounted.push(inst);
  flushSync();
  return host;
}

async function settle(ms = 35) {
  flushSync();
  await tick();
  await new Promise((r) => setTimeout(r, ms));
  flushSync();
  await tick();
}

function pressKey(target: EventTarget, key: string) {
  target.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }));
  target.dispatchEvent(new KeyboardEvent('keyup', { key, bubbles: true, cancelable: true }));
}

function jsonResponse(body: unknown, status = 200, headers: Record<string, string> = {}) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json', ...headers },
  });
}

let mockTasks: Array<Record<string, unknown>> = [];

function installMockFetch() {
  const stats = {
    quads: 1200,
    terms: 340,
    baseQuads: 1100,
    deltaInserts: 100,
    deltaDeletes: 0,
    diskBytes: 40960,
    commit: 7,
    cache: { entries: 12, bytes: 8192, hits: 90, misses: 10 },
    resultCache: { enabled: true, entries: 4, bytes: 2048, hits: 20, misses: 5 },
    graphs: [
      { name: null, quads: 800 },
      { name: 'http://example.org/graph/people', quads: 400 },
    ],
    predicates: [
      {
        iri: 'http://xmlns.com/foaf/0.1/name',
        count: 500,
        distinctSubjects: 250,
        distinctObjects: 240,
      },
    ],
    classes: [{ iri: 'http://xmlns.com/foaf/0.1/Person', instances: 250 }],
  };

  const ontologyHead = {
    commit: 4,
    etag: '"4"',
    header: {
      iri: 'http://example.org/uni',
      versionIri: null,
      imports: [],
      annotations: [],
    },
    entities: {
      Class: 2,
      ObjectProperty: 1,
      DataProperty: 0,
      AnnotationProperty: 0,
      NamedIndividual: 0,
      Datatype: 0,
    },
    graphs: ['default'],
    closure: [],
  };

  const branchesBody = {
    datasetId: 'ds-id-1',
    branches: [
      { name: 'main', id: 'br-main-1', head: 7, modified: '2026-01-01T00:00:00Z' },
      { name: 'dev', id: 'br-dev-1', head: 5, modified: '2026-01-01T00:00:00Z' },
    ],
  };

  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const urlStr =
      typeof input === 'string' ? input : input instanceof URL ? input.href : input.url;
    const u = new URL(urlStr, 'http://localhost');
    const path = u.pathname;
    const method = (init?.method ?? 'GET').toUpperCase();

    if (path.endsWith('/api/v1/auth/me')) {
      return jsonResponse({
        authEnabled: false,
        principal: { kind: 'user', name: 'admin', displayName: 'Admin' },
        server: ['admin'],
        datasets: { foaf: 'admin', uni: 'admin', thes: 'admin' },
      });
    }
    if (path.endsWith('/api/v1/server/info') || path.endsWith('/$/server')) {
      return jsonResponse({ version: '1.0', readOnly: false });
    }
    if (path.endsWith('/api/v1/datasets')) {
      return jsonResponse({
        datasets: [
          { name: 'foaf', type: 'disk', head: 7, quads: 1200 },
          { name: 'uni', type: 'disk', head: 4, quads: 200 },
          { name: 'thes', type: 'disk', head: 3, quads: 100 },
        ],
      });
    }
    if (path.includes('/branches')) return jsonResponse(branchesBody);
    if (path.includes('/stats')) {
      const at = u.searchParams.get('at');
      if (at) {
        const commit = at.startsWith('commit:') ? Number(at.slice(7)) : stats.commit;
        return jsonResponse({ ...stats, at, commit });
      }
      return jsonResponse(stats);
    }
    if (path.includes('/prefixes')) {
      return jsonResponse({
        foaf: 'http://xmlns.com/foaf/0.1/',
        uni: 'http://example.org/uni#',
        skos: 'http://www.w3.org/2004/02/skos/core#',
        th: 'http://example.org/thes#',
      });
    }
    if (path.includes('/ontology') && u.searchParams.get('view') === 'head') {
      return jsonResponse(ontologyHead, 200, { ETag: '"4"' });
    }
    if (path.includes('/ontology/hierarchy')) {
      return jsonResponse({ roots: ['http://example.org/uni#Person'], children: {}, labels: {} });
    }
    if (path.includes('/ontology')) {
      return jsonResponse(ontologyHead, 200, { ETag: '"4"' });
    }
    if (method === 'HEAD') {
      const commit = path.includes('/thes') ? '3' : '7';
      return new Response(null, {
        status: 200,
        headers: { ETag: `"${commit}"`, 'Sparkles-Commit': commit },
      });
    }
    if (path.includes('/sparql')) {
      const bodyStr = typeof init?.body === 'string' ? init.body : '';
      const queryText = u.searchParams.get('query') ?? bodyStr;
      // Shapes graph query reads stored default graph (`urn:x-arq:DefaultGraph`)
      if (queryText.includes('urn:x-arq:DefaultGraph') || queryText.includes('sh:NodeShape')) {
        return jsonResponse({
          queryType: 'SELECT',
          vars: ['s', 'p', 'o'],
          rows: [
            [
              { type: 'uri', value: 'http://example.org/shapes#PersonShape' },
              { type: 'uri', value: 'http://www.w3.org/1999/02/22-rdf-syntax-ns#type' },
              { type: 'uri', value: 'http://www.w3.org/ns/shacl#NodeShape' },
            ],
          ],
          meta: { datasetId: 'br-main-1', commit: 7, totalRows: 1, sentRows: 1 },
        });
      }
      // SKOS ConceptScheme query
      if (
        bodyStr.includes('ConceptScheme') ||
        u.searchParams.get('query')?.includes('ConceptScheme')
      ) {
        return jsonResponse({
          head: { vars: ['s'] },
          results: {
            bindings: [{ s: { type: 'uri', value: 'http://example.org/thes#animals' } }],
          },
          meta: { commit: 3 },
        });
      }
      // SKOS languages query
      if (bodyStr.includes('LANG(') || u.searchParams.get('query')?.includes('LANG(')) {
        return jsonResponse({
          head: { vars: ['lang'] },
          results: {
            bindings: [
              { lang: { type: 'literal', value: 'en' } },
              { lang: { type: 'literal', value: 'fr' } },
            ],
          },
          meta: { commit: 3 },
        });
      }
      // SKOS label / concept queries
      return jsonResponse({
        head: { vars: ['s', 'p', 'o', 'g'] },
        results: { bindings: [] },
        meta: { datasetId: 'br-main-1', commit: 7 },
      });
    }
    if (path.includes('/commits') || path.includes('/history')) {
      return jsonResponse({ commits: [] });
    }
    if (path.includes('/snapshots')) return jsonResponse({ snapshots: [] });
    if (path.includes('/tasks')) return jsonResponse({ tasks: mockTasks });
    if (path.includes('/backups')) return jsonResponse({ backups: [] });
    if (path.includes('/repositories')) return jsonResponse({ repositories: [] });
    if (path.includes('/reasoning'))
      return jsonResponse({ enabled: false, auto: { enabled: false } });
    if (path.includes('/describe')) return jsonResponse({ mode: 'cbd' });
    if (path.includes('/text')) return jsonResponse({ enabled: false });
    if (path.includes('/geo')) return jsonResponse({ enabled: false });
    if (path.includes('/vector')) return jsonResponse({ indexes: [] });
    if (path.includes('/validation')) return jsonResponse({ enabled: false, runs: [] });
    if (path.includes('/ingest')) return jsonResponse({ enabled: false, tasks: [] });
    if (path.includes('/changes') || path.includes('/events')) {
      return new Response('', { status: 200, headers: { 'content-type': 'text/event-stream' } });
    }
    return jsonResponse({});
  });

  vi.stubGlobal('fetch', fetchMock);
  return fetchMock;
}

beforeEach(() => {
  document.body.innerHTML = '';
  localStorage.clear();
  sessionStorage.clear();
  mockTasks = [];
  gotoMock.mockClear();
  installMockFetch();
  app.datasets = [
    { name: 'foaf', type: 'disk', head: 7, quads: 1200, endpoints: {}, reasoning: null },
    { name: 'uni', type: 'disk', head: 4, quads: 200, endpoints: {}, reasoning: null },
    { name: 'thes', type: 'disk', head: 3, quads: 100, endpoints: {}, reasoning: null },
  ] as unknown as typeof app.datasets;
  app.current = 'foaf';
  auth.loaded = true;
  auth.error = null;
  auth.who = {
    authEnabled: false,
    principal: { kind: 'user', name: 'admin', displayName: 'Admin' },
    method: 'none',
    server: [],
    datasets: { foaf: 'admin', uni: 'admin', thes: 'admin' },
    canMintTokens: false,
    logout: false,
  } as unknown as typeof auth.who;
});

afterEach(() => {
  while (mounted.length) {
    unmount(mounted.pop()!);
  }
  document.body.innerHTML = '';
  vi.unstubAllGlobals();
});

describe('P1-3: Dataset Overview shadcn-svelte Tabs, URL persistence, and primary budget', () => {
  it('renders clean tabs, persists ?tab= in URL, and enforces at most 1 primary button per region', async () => {
    navState.url = new URL('http://localhost/ui/datasets/foaf');
    navState.params = { name: 'foaf' };

    const host = mountComp(DatasetPageHost);
    await settle(60);

    const tabs = [...host.querySelectorAll<HTMLElement>('[role="tab"]')].map((t) =>
      t.textContent?.trim(),
    );
    expect(tabs).toEqual([
      'Overview',
      'Data & Branches',
      'Schema & Validation',
      'Reasoning & Views',
      'Governance & Operations',
      'Communities',
      'Settings',
    ]);

    // Overview is selected by default; header has at most 1 filled primary button.
    const overviewTab = host.querySelector<HTMLElement>('#ds-tab-overview')!;
    expect(overviewTab.getAttribute('aria-selected')).toBe('true');
    const headPrimaries = host.querySelectorAll('header.page-head .btn.primary');
    expect(headPrimaries.length).toBeLessThanOrEqual(1);

    // Overview shows Top predicates & Storage, NOT Upload data or Validate.
    expect(host.querySelector('#ds-panel-overview')?.textContent).toContain('Top predicates');
    expect(host.querySelector('#ds-panel-overview')?.textContent).toContain('Storage');
    expect(host.querySelector('#upload')).toBeNull();
    expect(host.querySelector('#validate')).toBeNull();
    expect(host.querySelectorAll('#ds-panel-overview .btn.primary').length).toBeLessThanOrEqual(1);

    // Switching to Data & Branches persists ?tab=data and mounts Upload + Graphs with <=1 primary.
    host.querySelector<HTMLButtonElement>('#ds-tab-data')!.click();
    await settle(60);
    expect(gotoMock).toHaveBeenCalledWith(expect.stringContaining('tab=data'));
    expect(navState.url.searchParams.get('tab')).toBe('data');
    expect(host.querySelector('#ds-tab-data')?.getAttribute('aria-selected')).toBe('true');
    expect(host.querySelector('#ds-panel-data')?.textContent).toContain('Graphs');
    expect(host.querySelectorAll('#ds-panel-data .btn.primary').length).toBeLessThanOrEqual(1);

    // Switching to Schema & Validation persists ?tab=schema and has <=1 primary button.
    host.querySelector<HTMLButtonElement>('#ds-tab-schema')!.click();
    await settle(60);
    expect(navState.url.searchParams.get('tab')).toBe('schema');
    expect(host.querySelector('#validate')).toBeTruthy();
    expect(host.querySelectorAll('#ds-panel-schema .btn.primary').length).toBeLessThanOrEqual(1);

    // Switching to Reasoning & Views persists ?tab=views and enforces <=1 primary button.
    host.querySelector<HTMLButtonElement>('#ds-tab-views')!.click();
    await settle(60);
    expect(navState.url.searchParams.get('tab')).toBe('views');
    expect(host.querySelectorAll('#ds-panel-views .btn.primary').length).toBeLessThanOrEqual(1);

    // Switching to Governance & Operations persists ?tab=ops.
    host.querySelector<HTMLButtonElement>('#ds-tab-ops')!.click();
    await settle(60);
    expect(navState.url.searchParams.get('tab')).toBe('ops');
    expect(host.querySelector('#ds-panel-ops')?.textContent).toContain('Tasks');
  });

  it('deep-links anchors with priority over ?tab=, preserves URL state, and resolves ?task=/#tasks to ops', async () => {
    const scrollSpy = vi.fn();
    const origScroll = HTMLElement.prototype.scrollIntoView;
    HTMLElement.prototype.scrollIntoView = scrollSpy;
    try {
      // Recognized anchors win over ?tab=
      navState.url = new URL('http://localhost/ui/datasets/foaf?tab=overview#validate');
      navState.params = { name: 'foaf' };
      const host = mountComp(DatasetPageHost);
      await settle(60);
      expect(host.querySelector('#ds-tab-schema')?.getAttribute('aria-selected')).toBe('true');

      navState.url = new URL('http://localhost/ui/datasets/foaf?tab=settings#upload');
      await settle(40);
      expect(host.querySelector('#ds-tab-data')?.getAttribute('aria-selected')).toBe('true');

      // Switching branches from #upload preserves the hash and Data tab
      const branchSelect = host.querySelector<HTMLSelectElement>('select.select.mono')!;
      branchSelect.value = 'dev';
      branchSelect.dispatchEvent(new Event('change', { bubbles: true }));
      await settle(40);
      expect(navState.url.searchParams.get('branch')).toBe('dev');
      expect(navState.url.hash).toBe('#upload');
      expect(host.querySelector('#ds-tab-data')?.getAttribute('aria-selected')).toBe('true');

      // #history scrolls into view once mounted and switching from ?commit=7#history to Overview clears commit
      scrollSpy.mockClear();
      navState.url = new URL('http://localhost/ui/datasets/foaf?commit=7#history');
      await settle(60);
      expect(host.querySelector('#ds-tab-data')?.getAttribute('aria-selected')).toBe('true');
      expect(scrollSpy).toHaveBeenCalled();

      host.querySelector<HTMLButtonElement>('#ds-tab-overview')!.click();
      await settle(40);
      expect(navState.url.searchParams.get('commit')).toBeNull();
      expect(navState.url.hash).toBe('');
      expect(host.querySelector('#ds-tab-overview')?.getAttribute('aria-selected')).toBe('true');

      // Historical `at` is preserved across statistics tabs and cleared on non-stats tabs
      navState.url = new URL('http://localhost/ui/datasets/foaf?at=commit:7');
      await settle(60);
      host.querySelector<HTMLButtonElement>('#ds-tab-data')!.click();
      await settle(40);
      expect(navState.url.searchParams.get('at')).toBe('commit:7');
      expect(navState.url.searchParams.get('tab')).toBe('data');
      host.querySelector<HTMLButtonElement>('#ds-tab-settings')!.click();
      await settle(40);
      expect(navState.url.searchParams.get('at')).toBeNull();

      // ?task=... and #tasks resolve to Governance & Operations (ops)
      navState.url = new URL('http://localhost/ui/datasets/foaf?task=job-42');
      await settle(40);
      expect(host.querySelector('#ds-tab-ops')?.getAttribute('aria-selected')).toBe('true');

      navState.url = new URL('http://localhost/ui/datasets/foaf?tab=overview#tasks');
      await settle(40);
      expect(host.querySelector('#ds-tab-ops')?.getAttribute('aria-selected')).toBe('true');
    } finally {
      HTMLElement.prototype.scrollIntoView = origScroll;
    }
  });

  it('keeps at most one primary button on Data tab even when branch/snapshot create forms open', async () => {
    navState.url = new URL('http://localhost/ui/datasets/foaf?tab=data');
    navState.params = { name: 'foaf' };
    const host = mountComp(DatasetPageHost);
    await settle(60);

    const panel = host.querySelector('#ds-panel-data')!;
    const newBranchBtn = [...panel.querySelectorAll('button')].find((b) =>
      b.textContent?.includes('New branch'),
    );
    const newSnapshotBtn = [...panel.querySelectorAll('button')].find((b) =>
      b.textContent?.includes('New snapshot'),
    );
    newBranchBtn?.click();
    newSnapshotBtn?.click();
    await settle(30);

    expect(panel.querySelectorAll('.btn.primary').length).toBeLessThanOrEqual(1);
  });

  it('delivers page-scoped task completion banners on Overview without opening the ops tab', async () => {
    const { taskFeed } = await import('./tasks.svelte');
    mockTasks = [
      {
        id: 'clone-1',
        kind: 'clone',
        dataset: 'foaf',
        target: 'foaf-copy',
        state: 'running',
        startedAt: '2026-01-01T00:00:00Z',
      },
    ];
    navState.url = new URL('http://localhost/ui/datasets/foaf');
    navState.params = { name: 'foaf' };
    const host = mountComp(DatasetPageHost);
    await settle(60);
    expect(host.querySelector('#ds-tab-overview')?.getAttribute('aria-selected')).toBe('true');

    mockTasks = [
      {
        id: 'clone-1',
        kind: 'clone',
        dataset: 'foaf',
        target: 'foaf-copy',
        state: 'done',
        startedAt: '2026-01-01T00:00:00Z',
        finishedAt: '2026-01-01T00:00:05Z',
        message: 'Done',
      },
    ];
    await taskFeed.refresh();
    await settle(60);

    expect(host.querySelector('.cloned')?.textContent).toContain('Cloned into /foaf-copy');
  });

  it('matches bare dataset task completions and TaskList entries while viewing a named branch', async () => {
    const { taskFeed } = await import('./tasks.svelte');
    const fetchMock = vi.mocked(fetch);
    mockTasks = [
      {
        id: 'clone-branch-1',
        kind: 'clone',
        dataset: 'foaf',
        target: 'foaf-dev-copy',
        state: 'running',
        startedAt: '2026-01-01T00:00:00Z',
      },
      {
        id: 'compact-branch-1',
        kind: 'compact',
        dataset: 'foaf@dev',
        state: 'done',
        startedAt: '2026-01-01T00:00:01Z',
        finishedAt: '2026-01-01T00:00:02Z',
        message: 'Compacted dev',
      },
      {
        id: 'compact-other-branch',
        kind: 'compact',
        dataset: 'foaf@staging',
        state: 'done',
        startedAt: '2026-01-01T00:00:03Z',
        finishedAt: '2026-01-01T00:00:04Z',
        message: 'Compacted staging',
      },
    ];
    navState.url = new URL('http://localhost/ui/datasets/foaf?branch=dev');
    navState.params = { name: 'foaf' };
    const host = mountComp(DatasetPageHost);
    await settle(60);
    expect(host.querySelector('#ds-tab-overview')?.getAttribute('aria-selected')).toBe('true');

    const statsCallsBefore = fetchMock.mock.calls.filter(([input]) =>
      String(input).includes('/stats'),
    ).length;

    mockTasks = [
      {
        id: 'clone-branch-1',
        kind: 'clone',
        dataset: 'foaf',
        target: 'foaf-dev-copy',
        state: 'done',
        startedAt: '2026-01-01T00:00:00Z',
        finishedAt: '2026-01-01T00:00:05Z',
        message: 'Done',
      },
      ...mockTasks.slice(1),
    ];
    await taskFeed.refresh();
    await settle(60);

    expect(host.querySelector('.cloned')?.textContent).toContain('Cloned into /foaf-dev-copy');
    const statsCallsAfter = fetchMock.mock.calls.filter(([input]) =>
      String(input).includes('/stats'),
    ).length;
    expect(statsCallsAfter).toBeGreaterThan(statsCallsBefore);

    // Switching to Governance & Operations shows both bare-dataset and `foaf@dev` tasks,
    // without leaking tasks from another branch (`foaf@staging`).
    host.querySelector<HTMLButtonElement>('#ds-tab-ops')!.click();
    await settle(60);
    const opsText = host.querySelector('#ds-panel-ops')?.textContent ?? '';
    expect(opsText).toContain('clone');
    expect(opsText).toContain('Compacted dev');
    expect(opsText).not.toContain('Compacted staging');
  });

  it('filters bare-dataset tasks by detail.branch on named branches without leaking sibling loads', async () => {
    const { taskFeed } = await import('./tasks.svelte');
    const fetchMock = vi.mocked(fetch);
    const toastSpy = vi.spyOn(toasts, 'push');
    try {
      mockTasks = [
        {
          id: 'load-staging',
          kind: 'load',
          dataset: 'foaf',
          state: 'running',
          startedAt: '2026-01-01T00:00:00Z',
          message: 'Loading staging',
          detail: { branch: 'staging', branchId: 'br-staging-1' },
        },
        {
          id: 'load-main',
          kind: 'load',
          dataset: 'foaf',
          state: 'done',
          startedAt: '2026-01-01T00:00:01Z',
          finishedAt: '2026-01-01T00:00:02Z',
          message: 'Loaded main',
          detail: { branch: 'main', branchId: 'br-main-1' },
        },
        {
          id: 'load-dev',
          kind: 'load',
          dataset: 'foaf',
          state: 'running',
          startedAt: '2026-01-01T00:00:03Z',
          message: 'Loading dev',
          detail: { branch: 'dev', branchId: 'br-dev-1' },
        },
        {
          id: 'index-bare',
          kind: 'text-rebuild',
          dataset: 'foaf',
          state: 'done',
          startedAt: '2026-01-01T00:00:04Z',
          finishedAt: '2026-01-01T00:00:05Z',
          message: 'Indexed bare task',
        },
      ];
      navState.url = new URL('http://localhost/ui/datasets/foaf?branch=dev');
      navState.params = { name: 'foaf' };
      const host = mountComp(DatasetPageHost);
      await settle(60);

      toastSpy.mockClear();
      const statsBeforeSibling = fetchMock.mock.calls.filter(([input]) =>
        String(input).includes('/stats'),
      ).length;

      // Sibling-branch load finishes: must NOT notify or refresh on `foaf@dev`.
      mockTasks = [
        {
          ...mockTasks[0],
          state: 'done',
          finishedAt: '2026-01-01T00:00:06Z',
          message: 'Loaded staging',
        },
        ...mockTasks.slice(1),
      ];
      await taskFeed.refresh();
      await settle(60);

      expect(toastSpy).not.toHaveBeenCalled();
      const statsAfterSibling = fetchMock.mock.calls.filter(([input]) =>
        String(input).includes('/stats'),
      ).length;
      expect(statsAfterSibling).toBe(statsBeforeSibling);

      // Same-branch load finishes: MUST notify and refresh on `foaf@dev`.
      mockTasks = [
        mockTasks[0],
        mockTasks[1],
        {
          ...mockTasks[2],
          state: 'done',
          finishedAt: '2026-01-01T00:00:07Z',
          message: 'Loaded dev',
        },
        mockTasks[3],
      ];
      await taskFeed.refresh();
      await settle(60);

      expect(toastSpy).toHaveBeenCalledWith('success', 'load finished', 'Loaded dev');
      const statsAfterDev = fetchMock.mock.calls.filter(([input]) =>
        String(input).includes('/stats'),
      ).length;
      expect(statsAfterDev).toBeGreaterThan(statsAfterSibling);

      // Governance & Operations TaskList shows same-branch load and bare fallback, but not staging or main loads.
      host.querySelector<HTMLButtonElement>('#ds-tab-ops')!.click();
      await settle(60);
      const opsText = host.querySelector('#ds-panel-ops')?.textContent ?? '';
      expect(opsText).toContain('Loaded dev');
      expect(opsText).toContain('Indexed bare task');
      expect(opsText).not.toContain('Loaded staging');
      expect(opsText).not.toContain('Loaded main');
    } finally {
      toastSpy.mockRestore();
    }
  });

  it('rejects non-main detail.branch loads on the default branch while keeping main and bare tasks', async () => {
    const { taskFeed } = await import('./tasks.svelte');
    const fetchMock = vi.mocked(fetch);
    const toastSpy = vi.spyOn(toasts, 'push');
    try {
      mockTasks = [
        {
          id: 'load-staging',
          kind: 'load',
          dataset: 'foaf',
          state: 'running',
          startedAt: '2026-01-01T00:00:00Z',
          message: 'Loading staging',
          detail: { branch: 'staging', branchId: 'br-staging-1' },
        },
        {
          id: 'load-main',
          kind: 'load',
          dataset: 'foaf',
          state: 'running',
          startedAt: '2026-01-01T00:00:01Z',
          message: 'Loading main',
          detail: { branch: 'main', branchId: 'br-main-1' },
        },
        {
          id: 'index-bare',
          kind: 'text-rebuild',
          dataset: 'foaf',
          state: 'done',
          startedAt: '2026-01-01T00:00:02Z',
          finishedAt: '2026-01-01T00:00:03Z',
          message: 'Indexed bare task',
        },
      ];
      navState.url = new URL('http://localhost/ui/datasets/foaf');
      navState.params = { name: 'foaf' };
      const host = mountComp(DatasetPageHost);
      await settle(60);

      toastSpy.mockClear();
      const statsBeforeSibling = fetchMock.mock.calls.filter(([input]) =>
        String(input).includes('/stats'),
      ).length;

      // Staging load finishes: must NOT notify or refresh on default branch `foaf`.
      mockTasks = [
        {
          ...mockTasks[0],
          state: 'done',
          finishedAt: '2026-01-01T00:00:04Z',
          message: 'Loaded staging',
        },
        ...mockTasks.slice(1),
      ];
      await taskFeed.refresh();
      await settle(60);

      expect(toastSpy).not.toHaveBeenCalled();
      const statsAfterSibling = fetchMock.mock.calls.filter(([input]) =>
        String(input).includes('/stats'),
      ).length;
      expect(statsAfterSibling).toBe(statsBeforeSibling);

      // Main load finishes: MUST notify and refresh on default branch `foaf`.
      mockTasks = [
        mockTasks[0],
        {
          ...mockTasks[1],
          state: 'done',
          finishedAt: '2026-01-01T00:00:05Z',
          message: 'Loaded main',
        },
        mockTasks[2],
      ];
      await taskFeed.refresh();
      await settle(60);

      expect(toastSpy).toHaveBeenCalledWith('success', 'load finished', 'Loaded main');
      const statsAfterMain = fetchMock.mock.calls.filter(([input]) =>
        String(input).includes('/stats'),
      ).length;
      expect(statsAfterMain).toBeGreaterThan(statsAfterSibling);

      // TaskList on default branch shows main load and bare task, excluding staging load.
      host.querySelector<HTMLButtonElement>('#ds-tab-ops')!.click();
      await settle(60);
      const opsText = host.querySelector('#ds-panel-ops')?.textContent ?? '';
      expect(opsText).toContain('Loaded main');
      expect(opsText).toContain('Indexed bare task');
      expect(opsText).not.toContain('Loaded staging');
    } finally {
      toastSpy.mockRestore();
    }
  });

  it('preserves active #history hash when changing statistics revision and returning to head', async () => {
    navState.url = new URL('http://localhost/ui/datasets/foaf#history');
    navState.params = { name: 'foaf' };
    const host = mountComp(DatasetPageHost);
    await settle(60);
    expect(host.querySelector('#ds-tab-data')?.getAttribute('aria-selected')).toBe('true');

    const form = host.querySelector<HTMLFormElement>('form.stats-at')!;
    const input = form.querySelector<HTMLInputElement>('input')!;
    input.value = 'commit:3';
    input.dispatchEvent(new Event('input', { bubbles: true }));
    form.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
    await settle(60);

    expect(navState.url.searchParams.get('at')).toBe('commit:3');
    expect(navState.url.hash).toBe('#history');
    expect(host.querySelector('#ds-tab-data')?.getAttribute('aria-selected')).toBe('true');

    const backToHead = [...form.querySelectorAll<HTMLButtonElement>('button')].find(
      (b) => b.textContent?.trim() === 'Back to head',
    )!;
    expect(backToHead).toBeTruthy();
    backToHead.click();
    await settle(60);

    expect(navState.url.searchParams.get('at')).toBeNull();
    expect(navState.url.hash).toBe('#history');
    expect(host.querySelector('#ds-tab-data')?.getAttribute('aria-selected')).toBe('true');
  });
});

describe('P1-6: OntoFrame header, non-broken IRI, co-editing visibility, and Delete in More menu', () => {
  it('truncates long unprefixed IRIs in the middle and filters unavailable co-edit status', () => {
    const longIri =
      'http://example.org/ontology/academic/departments/humanities/AncientHistoryProfessor';
    const truncated = middleTruncateIri(longIri, 48);
    expect(truncated.length).toBeLessThanOrEqual(48);
    expect(truncated).toContain('…');
    expect(truncated).toContain('AncientHistoryProfessor');

    expect(shouldShowCoeditStatus(null)).toBe(false);
    expect(shouldShowCoeditStatus('Live co-editing unavailable for this ontology.')).toBe(false);
    expect(shouldShowCoeditStatus('Live co-editing stopped because presence is unavailable.')).toBe(
      true,
    );
    expect(shouldShowCoeditStatus('Live co-editing stopped: read access denied.')).toBe(true);
    expect(shouldShowCoeditStatus('Live co-editing connected')).toBe(true);
  });

  it('keeps Rename visible, moves Delete into the More DropdownMenu, and shows non-broken prefixed IRI', async () => {
    const onrename = vi.fn();
    const ondelete = vi.fn();
    const oncopy = vi.fn();
    const iri = 'http://example.org/uni#AssociateProfessorOfPhilosophy';

    const host = mountComp(OntoFrame, {
      kind: 'Class',
      iri,
      items: [],
      name: () => 'Associate Professor of Philosophy',
      prefixes: { uni: 'http://example.org/uni#' },
      options: () => [],
      annotationProperties: [],
      source: 'uni|default|1',
      commit: 1,
      names: () => [],
      parse: async () => ({ ok: false, problem: { error: 'n/a', candidates: [] } }),
      onedit: () => true,
      onopen: () => {},
      showHeader: true,
      coeditStatus: 'Live co-editing unavailable for this ontology.',
      onrename,
      ondelete,
      oncopy,
    });
    await settle();

    const header = host.querySelector<HTMLElement>('[data-testid="onto-frame-header"]')!;
    expect(header).toBeTruthy();
    // Row 1: label
    expect(header.querySelector('h2')?.textContent?.trim()).toBe(
      'Associate Professor of Philosophy',
    );
    // Row 2: prefixed name, non-wrapping, full IRI preserved in title/data attribute, copy button beside it
    const iriEl = header.querySelector<HTMLElement>('[data-testid="onto-frame-iri"]')!;
    expect(iriEl.textContent?.trim()).toBe('uni:AssociateProfessorOfPhilosophy');
    expect(iriEl.getAttribute('title')).toBe(iri);
    expect(iriEl.dataset.fullIri).toBe(iri);
    expect(iriEl.className).toContain('tw:whitespace-nowrap');

    header.querySelector<HTMLButtonElement>('[data-testid="onto-copy-iri-btn"]')!.click();
    expect(oncopy).toHaveBeenCalledWith(iri);

    // Co-editing "unavailable" message is hidden
    expect(header.querySelector('[data-coedit-status]')).toBeNull();

    // Rename is visible; Delete is NOT beside Rename
    const renameBtn = header.querySelector<HTMLButtonElement>('[data-testid="onto-rename-btn"]')!;
    expect(renameBtn).toBeTruthy();
    renameBtn.click();
    expect(onrename).toHaveBeenCalledWith(iri);
    expect(document.querySelector('[data-testid="onto-delete-item"]')).toBeNull();
    const directDeleteButtons = [...header.querySelectorAll('button')].filter(
      (b) => b.textContent?.trim() === 'Delete',
    );
    expect(directDeleteButtons).toHaveLength(0);

    // Open More DropdownMenu -> Delete is present as destructive menuitem
    const moreTrigger = header.querySelector<HTMLButtonElement>(
      '[data-testid="onto-more-trigger"]',
    )!;
    moreTrigger.click();
    await settle();

    const deleteItem = document.querySelector<HTMLElement>('[data-testid="onto-delete-item"]')!;
    expect(deleteItem).toBeTruthy();
    expect(deleteItem.getAttribute('role')).toBe('menuitem');
    expect(deleteItem.dataset.variant).toBe('destructive');
    deleteItem.click();
    await settle();
    expect(ondelete).toHaveBeenCalledWith(iri);
  });

  it('shows co-editing status when live co-editing fails', async () => {
    const host = mountComp(OntoFrame, {
      kind: 'Class',
      iri: 'http://example.org/uni#Student',
      items: [],
      name: () => 'Student',
      prefixes: {},
      options: () => [],
      annotationProperties: [],
      source: 'uni|default|1',
      commit: 1,
      names: () => [],
      parse: async () => ({ ok: false, problem: { error: 'n/a', candidates: [] } }),
      onedit: () => true,
      onopen: () => {},
      showHeader: true,
      coeditStatus: 'Live co-editing stopped: read access denied.',
    });
    await settle();

    const statusEl = host.querySelector<HTMLElement>('[data-coedit-status]')!;
    expect(statusEl).toBeTruthy();
    expect(statusEl.textContent).toContain('read access denied');
  });

  it('shows the complete untruncated IRI inside the tooltip and keeps presence-unavailable failures visible', async () => {
    const veryLongIri =
      'http://example.org/ontologies/2026/department/humanities/subdivision/classical-languages/VeryLongUnprefixedEntityIdentifierExceedingNinetySixCharacters';
    expect(veryLongIri.length).toBeGreaterThan(96);

    const host = mountComp(OntoFrame, {
      kind: 'Class',
      iri: veryLongIri,
      items: [],
      name: () => 'Long Entity',
      prefixes: {},
      options: () => [],
      annotationProperties: [],
      source: 'uni|default|1',
      commit: 1,
      names: () => [],
      parse: async () => ({ ok: false, problem: { error: 'n/a', candidates: [] } }),
      onedit: () => true,
      onopen: () => {},
      showHeader: true,
      coeditStatus: 'Live co-editing stopped because presence is unavailable.',
    });
    await settle();

    // Presence-unavailable failure is NOT suppressed
    const statusEl = host.querySelector<HTMLElement>('[data-coedit-status]')!;
    expect(statusEl).toBeTruthy();
    expect(statusEl.textContent).toContain('presence is unavailable');

    // Inline row is middle-truncated, while tooltip displays full untruncated IRI
    const iriBtn = host.querySelector<HTMLButtonElement>('[data-testid="onto-frame-iri"]')!;
    expect(iriBtn.textContent?.trim()).toContain('…');
    iriBtn.focus();
    await settle(200);
    const tooltip = document.querySelector<HTMLElement>('[data-slot="tooltip-content"]');
    expect(tooltip?.textContent?.trim()).toBe(veryLongIri);
  });
});

describe('P1-7: Ontology 4 primary views + Tools menu + mobile bottom Sheet authoring', () => {
  it('collapses 9 tabs into 4 primary views + Tools DropdownMenu and opens/closes mobile bottom Sheet', async () => {
    app.current = 'uni';
    navState.url = new URL('http://localhost/ui/workbench/ontology?ds=uni');
    navState.params = {};

    const host = mountComp(OntologyPage);
    await settle(60);

    const primaryTabs = [
      ...host.querySelectorAll<HTMLElement>('[data-testid="onto-primary-tabs"] [role="tab"]'),
    ].map((t) => t.textContent?.trim());
    expect(primaryTabs).toEqual(['Entities', 'Axioms', 'Review', 'Discussions']);

    // Tools DropdownMenu holds Imports, Patterns, Bulk edits, DL query (plus History)
    const toolsTrigger = host.querySelector<HTMLButtonElement>(
      '[data-testid="onto-tools-trigger"]',
    )!;
    expect(toolsTrigger).toBeTruthy();
    toolsTrigger.click();
    await settle();

    const toolsMenu = document.querySelector<HTMLElement>('[data-testid="onto-tools-menu"]')!;
    expect(toolsMenu).toBeTruthy();
    const menuLabels = [...toolsMenu.querySelectorAll<HTMLElement>('[role="menuitem"]')].map((el) =>
      el.textContent?.trim(),
    );
    expect(menuLabels).toEqual(['Imports', 'Patterns', 'Bulk edits', 'DL query', 'History']);

    // Close menu with Escape
    pressKey(toolsMenu, 'Escape');
    await settle();

    // Open mobile bottom Sheet drawer
    const sheetTrigger = host.querySelector<HTMLButtonElement>(
      '[data-testid="onto-mobile-sheet-trigger"]',
    )!;
    expect(sheetTrigger).toBeTruthy();
    sheetTrigger.click();
    await settle();

    const sheet = document.querySelector<HTMLElement>('[data-testid="onto-mobile-sheet"]')!;
    expect(sheet).toBeTruthy();
    expect(sheet.dataset.side).toBe('bottom');
    expect(sheet.textContent).toContain('Authoring & tools');

    // Escape closes the bottom Sheet
    pressKey(document.activeElement ?? sheet, 'Escape');
    await settle();
    expect(document.querySelector('[data-testid="onto-mobile-sheet"]')).toBeNull();
  });

  it('resolves ?tab=dl as an alias for DL query and preserves mobile search context', async () => {
    app.current = 'uni';
    navState.url = new URL('http://localhost/ui/workbench/ontology?ds=uni&tab=dl&at=commit:2');
    navState.params = {};

    const host = mountComp(OntologyPage);
    await settle(60);

    expect(host.querySelector('[data-testid="onto-tools-trigger"]')?.textContent).toContain(
      'DL query',
    );

    const sheetTrigger = host.querySelector<HTMLButtonElement>(
      '[data-testid="onto-mobile-sheet-trigger"]',
    )!;
    sheetTrigger.click();
    await settle();

    const sheet = document.querySelector<HTMLElement>('[data-testid="onto-mobile-sheet"]')!;
    expect(sheet.textContent).toContain('Searching commit:2. Editor frames show the branch head.');
  });

  it('closes the mobile Sheet before opening the native undo preview dialog', async () => {
    app.current = 'uni';
    sessionStorage.setItem(
      'sparkles.onto.undo.uni|',
      JSON.stringify({ done: [{ commit: 4, label: 'Edit class' }], undone: [] }),
    );
    navState.url = new URL('http://localhost/ui/workbench/ontology?ds=uni');
    navState.params = {};

    const host = mountComp(OntologyPage);
    await settle(60);

    host.querySelector<HTMLButtonElement>('[data-testid="onto-mobile-sheet-trigger"]')!.click();
    await settle();

    const sheet = document.querySelector<HTMLElement>('[data-testid="onto-mobile-sheet"]')!;
    const undoBtn = [...sheet.querySelectorAll<HTMLButtonElement>('button')].find((b) =>
      b.textContent?.startsWith('Undo'),
    )!;
    expect(undoBtn).toBeTruthy();
    expect(undoBtn.disabled).toBe(false);
    undoBtn.click();
    await settle(60);

    expect(document.querySelector('[data-testid="onto-mobile-sheet"]')).toBeNull();
    expect(host.querySelector('dialog[open]')).toBeTruthy();
  });
});

describe('P1-7: Shapes mobile bottom Sheet authoring drawer', () => {
  it('hides bulky desktop control bars on phone, loads shapes cleanly, and opens/closes bottom Sheet authoring controls', async () => {
    app.current = 'foaf';
    navState.url = new URL('http://localhost/ui/workbench/shapes?ds=foaf');
    navState.params = {};

    const host = mountComp(ShapesPage);
    await settle(60);

    expect(host.querySelector('.error-box')).toBeNull();

    const sourceControls = host.querySelector<HTMLElement>('.source-controls')!;
    expect(sourceControls.className).toContain('tw:hidden');
    expect(sourceControls.className).toContain('tw:md:flex');

    const sheetTrigger = host.querySelector<HTMLButtonElement>(
      '[data-testid="shapes-mobile-sheet-trigger"]',
    )!;
    expect(sheetTrigger).toBeTruthy();
    sheetTrigger.click();
    await settle();

    const sheet = document.querySelector<HTMLElement>('[data-testid="shapes-mobile-sheet"]')!;
    expect(sheet).toBeTruthy();
    expect(sheet.dataset.side).toBe('bottom');
    expect(sheet.textContent).toContain('Author & validate');
    expect(sheet.textContent).toContain('Shapes graph');
    expect(sheet.textContent).toContain('Authoring');
    expect(sheet.textContent).toContain('New node shape');
    expect(sheet.textContent).toContain('Undo commit');
    expect(sheet.textContent).toContain('Sample validation');

    pressKey(document.activeElement ?? sheet, 'Escape');
    await settle();
    expect(document.querySelector('[data-testid="shapes-mobile-sheet"]')).toBeNull();
  });

  it('closes the mobile Sheet before opening the native commit undo preview dialog', async () => {
    app.current = 'foaf';
    sessionStorage.setItem(
      JSON.stringify(['foaf', null]),
      JSON.stringify({ done: [{ commit: 7, label: 'Edit SHACL shapes' }], undone: [] }),
    );
    navState.url = new URL('http://localhost/ui/workbench/shapes?ds=foaf');
    navState.params = {};

    const host = mountComp(ShapesPage);
    await settle(60);

    host.querySelector<HTMLButtonElement>('[data-testid="shapes-mobile-sheet-trigger"]')!.click();
    await settle();

    const sheet = document.querySelector<HTMLElement>('[data-testid="shapes-mobile-sheet"]')!;
    const undoCommitBtn = [...sheet.querySelectorAll<HTMLButtonElement>('button')].find(
      (b) => b.textContent?.trim() === 'Undo commit',
    )!;
    expect(undoCommitBtn).toBeTruthy();
    expect(undoCommitBtn.disabled).toBe(false);
    undoCommitBtn.click();
    await settle(60);

    expect(document.querySelector('[data-testid="shapes-mobile-sheet"]')).toBeNull();
    expect(host.querySelector('dialog[open]')).toBeTruthy();
  });
});

describe('P1-7: Thesaurus single-row toolbar, New DropdownMenu, and Scheme details label', () => {
  it('renders a single height-aligned toolbar row with search, language, New menu, and Scheme details', async () => {
    app.current = 'thes';
    navState.url = new URL(
      'http://localhost/ui/workbench/thesaurus?ds=thes&scheme=' +
        encodeURIComponent('http://example.org/thes#animals'),
    );
    navState.params = {};

    const host = mountComp(ThesaurusPage);
    await settle(80);

    // "Scheme" renamed to "Scheme details"
    const schemeDetailsBtn = host.querySelector<HTMLButtonElement>(
      '[data-testid="thesaurus-scheme-details-btn"]',
    )!;
    expect(schemeDetailsBtn).toBeTruthy();
    expect(schemeDetailsBtn.textContent?.trim()).toBe('Scheme details');

    // Single height-aligned toolbar row
    const toolbar = host.querySelector<HTMLElement>('[data-testid="thesaurus-toolbar"]')!;
    expect(toolbar).toBeTruthy();
    const searchInput = toolbar.querySelector<HTMLInputElement>('input[type="search"]')!;
    const langSelect = toolbar.querySelector<HTMLSelectElement>(
      'select[aria-label="Search language"]',
    )!;
    const newTrigger = toolbar.querySelector<HTMLButtonElement>(
      '[data-testid="thesaurus-new-trigger"]',
    )!;
    expect(searchInput).toBeTruthy();
    expect(langSelect).toBeTruthy();
    expect(newTrigger).toBeTruthy();
    expect(searchInput.className).toContain('tw:h-ctl-sm');
    expect(langSelect.className).toContain('tw:h-ctl-sm');
    expect(newTrigger.className).toContain('tw:h-ctl-sm');

    // Open New DropdownMenu -> Concept and Scheme items
    newTrigger.click();
    await settle();

    const menu = document.querySelector<HTMLElement>('[data-testid="thesaurus-new-menu"]')!;
    expect(menu).toBeTruthy();
    const conceptItem = menu.querySelector<HTMLElement>('[data-testid="thesaurus-new-concept"]')!;
    const schemeItem = menu.querySelector<HTMLElement>('[data-testid="thesaurus-new-scheme"]')!;
    expect(conceptItem.textContent?.trim()).toBe('Concept');
    expect(schemeItem.textContent?.trim()).toBe('Scheme');
  });
});
