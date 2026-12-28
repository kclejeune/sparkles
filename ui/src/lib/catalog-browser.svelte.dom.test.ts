// DOM component tests for Catalog Search, External Registry Browser, Dry-Run Preview,
// Fetch/Install task progress, pagination, read-only handling and error/empty states.
import { createRawSnippet, flushSync, mount, unmount } from 'svelte';
import { afterAll, beforeAll, expect, test, vi } from 'vitest';
import Layout from '../routes/sources/+layout.svelte';
import Index from '../routes/sources/+page.svelte';
import { app, toasts } from './app.svelte';
import { auth } from './auth.svelte';
import { button, choose, reply, settle, signIn, SimServer, type, type Request } from './auth-sim';
import { sourceCatalog } from './source-catalog.svelte';
import { forgetSourceTasks, watchSourceCatalog } from './source-tasks.svelte';
import type { HarvestCandidate, Resource, SourceRecipe, SourceTask } from './sources-api';
import { list, readOnly, resource, sourceTask, usage } from './sources-fixture';

const view = $state({ url: new URL('http://localhost/ui/sources') });
vi.mock('$app/navigation', () => ({
  goto: vi.fn((href: string) => {
    view.url = new URL(href, 'http://localhost');
  }),
}));
vi.mock('$app/state', () => ({
  page: {
    get url() {
      return view.url;
    },
    get params() {
      return {};
    },
  },
}));

function makeCandidate(n: number, over: Partial<HarvestCandidate> = {}): HarvestCandidate {
  const id = `obo-ont-${String(n).padStart(2, '0')}`;
  return {
    id,
    title: `Ontology ${n}`,
    version: `2026-01-${String((n % 28) + 1).padStart(2, '0')}`,
    namespace: `http://purl.obolibrary.org/obo/ONT${n}_`,
    distributions: [
      {
        url: `https://purl.obolibrary.org/obo/${id}.owl`,
        mediaType: 'application/rdf+xml',
        byteSize: 1024 * n,
      },
    ],
    ...over,
  };
}

class CatalogBrowserServer extends SimServer {
  writable = true;
  configuredRegistries = ['s3-mirror', 'obo-foundry'];
  catalogResources: Resource[] = [
    resource('obo-go', {
      title: 'Gene Ontology',
      kind: 'vocabulary',
      license: 'CC-BY-4.0',
      description: 'Biological process vocabulary',
    }),
    resource('s3-mesh', {
      title: 'Medical Subject Headings',
      kind: 'source',
      license: 'CC0-1.0',
      description: 'Biomedical thesaurus',
    }),
    resource('local-ds', {
      title: 'Internal Benchmark',
      kind: 'dataset',
      license: 'MIT',
    }),
  ];
  harvestCandidates: HarvestCandidate[] = Array.from({ length: 25 }, (_, i) =>
    makeCandidate(i + 1),
  );
  searchQueries: URLSearchParams[] = [];
  harvestRequests: Record<string, unknown>[] = [];
  searchStatus = 200;
  harvestStatus = 200;
  registriesStatus = 200;
  existingGraphQuads = 0;
  tasks: SourceTask[] = [];
  writes: Request[] = [];

  constructor() {
    super(['wiki', 'notes']);
    this.honorsAbort = true;
  }

  protected answer(r: Request): Response {
    const { path, url, body, method } = r;
    const resources = this.catalogResources.map((item) => (this.writable ? item : readOnly(item)));
    const scopes = this.writable ? ['*'] : [];

    if (method === 'GET') {
      if (path === '/api/v1/server/catalog/resources') {
        const hasSearch =
          url.searchParams.has('q') ||
          url.searchParams.has('registry') ||
          url.searchParams.has('license') ||
          url.searchParams.has('limit') ||
          url.searchParams.has('offset');
        if (hasSearch) {
          this.searchQueries.push(new URLSearchParams(url.searchParams));
          if (this.searchStatus !== 200)
            return reply({ error: 'search unavailable' }, this.searchStatus);
          const q = (url.searchParams.get('q') ?? '').toLowerCase();
          const reg = (url.searchParams.get('registry') ?? '').toLowerCase();
          const lic = (url.searchParams.get('license') ?? '').toLowerCase();
          const offset = Number(url.searchParams.get('offset') ?? '0');
          const limitParam = url.searchParams.get('limit');
          const limit = limitParam === null ? undefined : Number(limitParam);
          let matched = resources.filter((item) => {
            if (reg) {
              const prefix = item.id.split(/[._-]/)[0].toLowerCase();
              const urls = item.versions.flatMap((v) =>
                (v.distributions ?? []).map((d) => d.url.toLowerCase()),
              );
              if (prefix !== reg && !urls.some((u) => u.includes(reg))) return false;
            }
            if (lic && !(item.license ?? '').toLowerCase().includes(lic)) return false;
            if (q) {
              const hay =
                `${item.id} ${item.title} ${item.description ?? ''} ${item.license ?? ''}`.toLowerCase();
              return q.split(/\s+/).every((word) => hay.includes(word));
            }
            return true;
          });
          matched = matched.slice(offset, limit === undefined ? undefined : offset + limit);
          return reply(list(matched, scopes));
        }
        return reply(list(resources, scopes));
      }

      if (path === '/api/v1/server/catalog/sources') {
        if (this.registriesStatus !== 200)
          return reply({ error: 'cannot list registries' }, this.registriesStatus);
        const sources = resources.filter((item) => item.kind === 'source');
        return reply({
          ...list(sources, scopes),
          ...(url.searchParams.get('registries') === 'true'
            ? { registries: this.configuredRegistries }
            : {}),
        });
      }

      if (path === '/api/v1/server/tasks') return reply({ tasks: this.tasks });
      if (path === '/api/v1/datasets') return reply({ datasets: app.datasets });
      if (path.endsWith('/usage')) {
        const id = path.split('/')[6];
        const found = resources.find((item) => item.id === id) ?? resource(id);
        return reply(usage(found, []));
      }
      if (path.endsWith('/branches')) {
        const ds = path.split('/')[4];
        return reply({ datasetId: ds, branches: [{ name: 'main', id: ds, head: 7 }] });
      }
      if (path.endsWith('/stats')) {
        return reply({
          graphs:
            this.existingGraphQuads > 0
              ? [{ name: 'http://purl.obolibrary.org/obo/ONT1_', quads: this.existingGraphQuads }]
              : [],
        });
      }
      return reply({});
    }

    this.writes.push(r);

    if (path === '/api/v1/server/catalog/sources/harvest') {
      this.harvestRequests.push((body ?? {}) as Record<string, unknown>);
      if (!this.writable) return reply({ error: 'read-write catalog grant required' }, 403);
      if (this.harvestStatus !== 200)
        return reply({ error: 'registry unreachable' }, this.harvestStatus);
      const req = (body ?? {}) as {
        registry?: string;
        query?: string;
        limit?: number;
        offset?: number;
      };
      const q = (req.query ?? '').toLowerCase();
      let matched = this.harvestCandidates.filter((c) => {
        if (!q) return true;
        const hay = `${c.id} ${c.title} ${c.namespace ?? ''} ${c.version ?? ''}`.toLowerCase();
        return q.split(/\s+/).every((word) => hay.includes(word));
      });
      const offset = req.offset ?? 0;
      matched = matched.slice(offset, req.limit === undefined ? undefined : offset + req.limit);
      return reply({ candidates: matched, inputs: [] });
    }

    if (path === '/api/v1/server/catalog/resources') {
      const createdBody = body as {
        id: string;
        kind: Resource['kind'];
        title: string;
        license?: string;
        description?: string;
        versions?: { version: string; distributions?: { url: string; byteSize?: number }[] }[];
      };
      const created = resource(createdBody.id, {
        kind: createdBody.kind,
        title: createdBody.title,
        license: createdBody.license,
        description: createdBody.description,
        versions: (createdBody.versions ?? []).map((v) => ({
          version: v.version,
          added: { at: '2026-12-28T00:00:00Z', by: 'user:alice' },
          distributions: v.distributions,
        })),
      });
      this.catalogResources = [...this.catalogResources, created];
      return reply(created, 201);
    }

    if (path === '/api/v1/server/catalog/sources/plan') {
      const recipe = body as SourceRecipe;
      return reply({
        files: recipe.inputs.map((i) => ({
          source: i.source,
          graph: i.graph,
          url: `https://purl.obolibrary.org/obo/${i.source.resource}.owl`,
          byteSize: 2048,
        })),
      });
    }

    if (path.endsWith('/fetch')) {
      const id = path.split('/')[6];
      const ver = path.split('/')[8];
      const task = sourceTask({
        id: `fetch-${this.writes.length}`,
        kind: 'source-fetch',
        dataset: '',
        progress: {
          resource: id,
          version: ver,
          receivedBytes: 512,
          totalBytes: 1024,
        },
      });
      this.tasks = [task, ...this.tasks];
      return reply(task, 202);
    }

    if (path.endsWith('/catalog/load')) {
      const ds = path.split('/')[4];
      const recipe = body as SourceRecipe;
      const first = recipe.inputs[0];
      const task = sourceTask({
        id: `load-${this.writes.length}`,
        kind: 'source-load',
        dataset: ds,
        progress: {
          resource: first.source.resource,
          version: first.source.version,
          receivedBytes: 1536,
          totalBytes: 2048,
        },
      });
      this.tasks = [task, ...this.tasks];
      return reply(task, 202);
    }

    if (path.endsWith('/cancel')) {
      const taskId = path.split('/')[5];
      this.tasks = this.tasks.map((t) =>
        t.id === taskId ? { ...t, state: 'cancelled', cancellable: false } : t,
      );
      return reply({ cancelled: true });
    }

    return reply({});
  }
}

let server = new CatalogBrowserServer();

beforeAll(async () => {
  vi.useFakeTimers({
    toFake: ['setTimeout', 'clearTimeout', 'setInterval', 'clearInterval', 'Date'],
  });
  vi.stubGlobal('fetch', (path: string, init?: RequestInit) => server.fetch(path, init));
  const first = auth.ensure();
  await settle(server);
  server.answerRead();
  await first;
});

afterAll(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

async function mountSources(
  initialUrl = 'http://localhost/ui/sources',
  configure?: (s: CatalogBrowserServer) => void,
) {
  server = new CatalogBrowserServer();
  configure?.(server);
  sourceCatalog.reset();
  forgetSourceTasks();
  toasts.items = [];
  app.datasets = ['wiki', 'notes'].map((name) => ({
    name,
    id: name,
    type: 'persistent',
  })) as typeof app.datasets;
  view.url = new URL(initialUrl);
  await signIn(server);
  const stop = $effect.root(() => {
    $effect(watchSourceCatalog);
  });
  const children = createRawSnippet(() => ({
    render: () => '<div></div>',
    setup(target) {
      const component = mount(Index, { target });
      return () => void unmount(component);
    },
  }));
  const component = mount(Layout, { target: document.body, props: { children } });
  await settle(server);
  return async () => {
    await unmount(component);
    stop();
    sourceCatalog.reset();
    server.releaseAll();
    await settle(server);
    document.body.replaceChildren();
  };
}

function submitForm(form: HTMLFormElement) {
  form.dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
}

test('catalog search sends q, registry, license and pagination params and clears cleanly', async () => {
  const close = await mountSources('http://localhost/ui/sources', (s) => {
    s.catalogResources = Array.from({ length: 24 }, (_, i) =>
      resource(`obo-res-${String(i + 1).padStart(2, '0')}`, {
        title: `Gene Resource ${i + 1}`,
        license: i % 2 === 0 ? 'CC-BY-4.0' : 'CC0-1.0',
      }),
    );
  });
  try {
    const form = document.querySelector<HTMLFormElement>(
      'form[aria-label="Search catalog resources"]',
    )!;
    const [searchInput, registryInput, licenseInput] =
      form.querySelectorAll<HTMLInputElement>('input[type="search"]');

    // Search with q, registry and license filters
    type(searchInput, 'Gene');
    type(registryInput, 'obo');
    type(licenseInput, 'CC-BY-4.0');
    submitForm(form);
    await settle(server);

    const lastParams = server.searchQueries.at(-1)!;
    expect(lastParams.get('q')).toBe('Gene');
    expect(lastParams.get('registry')).toBe('obo');
    expect(lastParams.get('license')).toBe('CC-BY-4.0');
    expect(lastParams.get('limit')).toBe('21');
    expect(lastParams.get('offset')).toBe('0');

    // Only the 12 CC-BY-4.0 matches appear
    expect(document.body.textContent).toContain('Gene Resource 1');
    expect(document.body.textContent).not.toContain('Gene Resource 2\n');

    // Clear license filter so 24 rows match across 2 pages (20 + 4)
    type(licenseInput, '');
    submitForm(form);
    await settle(server);
    expect(document.body.textContent).toContain('Showing 1–20');

    button('Next').click();
    await settle(server);
    expect(server.searchQueries.at(-1)?.get('offset')).toBe('20');
    expect(document.body.textContent).toContain('Showing 21–24');
    expect(document.body.textContent).toContain('Gene Resource 24');

    button('Previous').click();
    await settle(server);
    expect(server.searchQueries.at(-1)?.get('offset')).toBe('0');

    // Clear filters restores unfiltered catalog
    button('Clear filters').click();
    await settle(server);
    expect(searchInput.value).toBe('');
    expect(registryInput.value).toBe('');
    expect(licenseInput.value).toBe('');
  } finally {
    await close();
  }
});

test('catalog search shows empty and error states with working Retry', async () => {
  const close = await mountSources();
  try {
    const form = document.querySelector<HTMLFormElement>(
      'form[aria-label="Search catalog resources"]',
    )!;
    const searchInput = form.querySelector<HTMLInputElement>('input[type="search"]')!;

    type(searchInput, 'nonexistent-term');
    submitForm(form);
    await settle(server);
    expect(document.body.textContent).toContain(
      'No resource matches the current search or filters.',
    );

    server.searchStatus = 503;
    type(searchInput, 'Gene');
    submitForm(form);
    await settle(server);
    expect(document.body.textContent).toContain('Catalog search failed.');

    server.searchStatus = 200;
    button('Retry').click();
    await settle(server);
    expect(document.body.textContent).toContain('Gene Ontology');
    expect(document.body.textContent).not.toContain('Catalog search failed.');
  } finally {
    await close();
  }
});

test('external registry browser loads configured registries, previews candidates, paginates and handles errors', async () => {
  const close = await mountSources('http://localhost/ui/sources?view=registries');
  try {
    const form = document.querySelector<HTMLFormElement>(
      'form[aria-label="Search external registry"]',
    )!;
    const select = form.querySelector<HTMLSelectElement>('select')!;
    const optionValues = [...select.options].map((o) => o.value);
    expect(optionValues).toEqual(['obo-foundry', 's3-mirror']);
    // First configured registry (sorted) is selected
    expect(select.value).toBe('obo-foundry');

    // Search returns page 1 of 25 candidates (limit=21, displays 20)
    submitForm(form);
    await settle(server);
    expect(server.harvestRequests.at(-1)).toEqual({
      registry: 'obo-foundry',
      limit: 21,
      offset: 0,
    });
    expect(document.body.textContent).toContain('Ontology 1');
    expect(document.body.textContent).toContain('application/rdf+xml');
    expect(document.body.textContent).toContain('Showing 1–20 (page 1)');

    // Next page sends offset=20 and renders remaining 5 candidates
    button('Next').click();
    await settle(server);
    expect(server.harvestRequests.at(-1)).toEqual({
      registry: 'obo-foundry',
      limit: 21,
      offset: 20,
    });
    expect(document.body.textContent).toContain('Ontology 25');
    expect(document.body.textContent).toContain('Showing 21–25 (page 2)');

    // Empty query result message
    const queryInput = form.querySelector<HTMLInputElement>('input[type="search"]')!;
    type(queryInput, 'no-such-ontology');
    submitForm(form);
    await settle(server);
    expect(document.body.textContent).toContain('match "no-such-ontology"');

    // Error state and recovery
    server.harvestStatus = 502;
    type(queryInput, 'Ontology 1');
    submitForm(form);
    await settle(server);
    expect(document.body.textContent).toContain('Registry preview failed.');

    server.harvestStatus = 200;
    button('Retry').click();
    await settle(server);
    expect(document.body.textContent).toContain('Ontology 1');
  } finally {
    await close();
  }
});

test('external registry browser handles read-only users gracefully without sending harvest POSTs', async () => {
  const close = await mountSources('http://localhost/ui/sources?view=registries', (s) => {
    s.writable = false;
  });
  try {
    expect(document.body.textContent).toContain('read-only');
    expect(document.body.textContent).toContain('read-write catalog grant');
    expect(document.body.textContent).toContain('s3-mirror');
    const searchBtn = button('Search registry');
    expect(searchBtn.disabled).toBe(true);
    expect(server.harvestRequests).toEqual([]);
  } finally {
    await close();
  }
});

test('external registry Fetch runs dry-run preview before mutating and displays live cancelable progress', async () => {
  const close = await mountSources('http://localhost/ui/sources?view=registries');
  try {
    const form = document.querySelector<HTMLFormElement>(
      'form[aria-label="Search external registry"]',
    )!;
    const queryInput = form.querySelector<HTMLInputElement>('input[type="search"]')!;
    type(queryInput, 'obo-ont-01');
    submitForm(form);
    await settle(server);

    // Open Fetch modal for candidate
    button('Fetch…').click();
    flushSync();
    const dlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    expect(dlg).not.toBeNull();

    // Preview plan must NOT mutate catalog or start a task yet
    const writesBeforePreview = server.writes.length;
    button('Preview plan').click();
    await settle(server);
    expect(server.writes.length).toBe(writesBeforePreview);
    expect(dlg.textContent).toContain('Dry-run preview');
    expect(dlg.textContent).toContain('Register new vocabulary');
    expect(dlg.textContent).toContain('obo-ont-01');

    // Confirming registers and starts the async fetch task
    button('Register & fetch').click();
    await settle(server);
    expect(document.querySelector('dialog[open]')).toBeNull();
    expect(server.writes.map((w) => `${w.method} ${w.path}`)).toContain(
      'POST /api/v1/server/catalog/resources',
    );
    expect(server.writes.map((w) => `${w.method} ${w.path}`)).toContain(
      'POST /api/v1/server/catalog/resources/obo-ont-01/versions/2026-01-02/fetch',
    );

    // Live task progress shows received bytes, percentage and Cancel button
    expect(document.body.textContent).toContain('512 B of 1.0 KiB received');
    const progressbar = document.querySelector('[role="progressbar"]');
    expect(progressbar?.getAttribute('aria-valuenow')).toBe('50');

    button('Cancel').click();
    await settle(server);
    expect(document.body.textContent).toContain('cancelled');
  } finally {
    await close();
  }
});

test('external registry Install requires confirmation when replacing an existing graph and shows progress', async () => {
  const close = await mountSources('http://localhost/ui/sources?view=registries', (s) => {
    s.existingGraphQuads = 420;
  });
  try {
    const form = document.querySelector<HTMLFormElement>(
      'form[aria-label="Search external registry"]',
    )!;
    const queryInput = form.querySelector<HTMLInputElement>('input[type="search"]')!;
    type(queryInput, 'obo-ont-01');
    submitForm(form);
    await settle(server);

    button('Install…').click();
    flushSync();
    const dlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    const selects = [...dlg.querySelectorAll<HTMLSelectElement>('select')];
    // Last select in the form is Dataset
    choose(selects.at(-1), 1);
    flushSync();

    const writesBeforePreview = server.writes.length;
    button('Preview plan').click();
    await settle(server);
    // Dry-run only read branches & stats — no catalog or dataset writes
    expect(server.writes.length).toBe(writesBeforePreview);
    expect(dlg.textContent).toContain('Dry-run preview');
    expect(dlg.textContent).toContain('replaces 420 quads');

    const confirmBtn = button('Register & install');
    expect(confirmBtn.disabled).toBe(true);

    const checkbox = dlg.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
    checkbox.click();
    flushSync();
    expect(confirmBtn.disabled).toBe(false);

    confirmBtn.click();
    await settle(server);
    expect(document.querySelector('dialog[open]')).toBeNull();
    expect(server.writes.map((w) => `${w.method} ${w.path}`)).toContain(
      'POST /api/v1/server/catalog/sources/plan',
    );
    expect(server.writes.map((w) => `${w.method} ${w.path}`)).toContain(
      'POST /api/v1/datasets/wiki/catalog/load',
    );
    expect(document.body.textContent).toContain('1.5 KiB of 2.0 KiB received');
    expect(document.querySelector('[role="progressbar"]')?.getAttribute('aria-valuenow')).toBe(
      '75',
    );
  } finally {
    await close();
  }
});
