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
import { forgetSourceTasks, retryOf, watchSourceCatalog } from './source-tasks.svelte';
import { isValidSha256, normalizeRdfFormat } from './sources';
import type {
  HarvestCandidate,
  Resource,
  SourceRecipe,
  SourceRegistry,
  SourceTask,
} from './sources-api';
import { digest, list, readOnly, resource, sourceTask, usage } from './sources-fixture';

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

function makeCandidate(
  n: number,
  over: Partial<HarvestCandidate> = {},
  pinned = true,
): HarvestCandidate {
  const id = `obo-ont-${String(n).padStart(2, '0')}`;
  const hex = (n % 16).toString(16);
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
        ...(pinned ? { sha256: digest(hex) } : {}),
      },
    ],
    ...over,
  };
}

class CatalogBrowserServer extends SimServer {
  writable = true;
  enabledRegistries = ['obo-foundry', 's3-mirror'];
  offline = false;
  probeRequests: string[][] = [];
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
  fetchStatus = 202;
  loadStatus = 202;
  planOverride:
    | ((
        recipe: SourceRecipe,
        callIndex: number,
      ) => {
        files: {
          source: { resource: string; version: string };
          graph: string;
          url: string;
          rdfFormat: string;
          sha256: string;
          byteSize: number | null;
        }[];
      } | null)
    | null = null;
  planCalls = 0;
  onWrite: ((r: Request) => void) | null = null;
  existingGraphQuads = 0;
  datasetIds: Record<string, string> = {};
  datasetHeads: Record<string, number> = { wiki: 7, notes: 7 };
  omitCreatedDatasetHead = false;
  createdDatasets: { name: string; id: string; type: 'persistent'; head?: number }[] = [];
  tasks: SourceTask[] = [];
  writes: Request[] = [];
  writeHeaders: Headers[] = [];
  resourceReads: string[] = [];
  branchQueries: string[] = [];
  private currentHeaders = new Headers();

  constructor() {
    super(['wiki', 'notes']);
    this.honorsAbort = true;
  }

  handleFetch(path: string, init?: RequestInit): Promise<Response> {
    this.currentHeaders = new Headers(init?.headers);
    return this.fetch(path, init);
  }

  /** End the pin task as the server does, with a digest and a size on every file. */
  finishPin(sha256: string) {
    const t = this.tasks.find((x) => x.kind === 'source-pin')!;
    const { resource: id, version } = t.detail!.progress!;
    this.catalogResources = this.catalogResources.map((r) =>
      r.id !== id
        ? r
        : {
            ...r,
            versions: r.versions.map((v) =>
              v.version !== version
                ? v
                : {
                    ...v,
                    distributions: v.distributions?.map((d) => ({ ...d, sha256, byteSize: 4096 })),
                  },
            ),
          },
    );
    this.tasks = this.tasks.map((x) =>
      x.id === t.id
        ? { ...x, state: 'done', detail: { ...x.detail!, result: { files: [{ url: 'x' }] } } }
        : x,
    );
  }

  /** End the newest pin task as a download that failed, which leaves the version as it is. */
  failPin(error: string) {
    const t = this.tasks.find((x) => x.kind === 'source-pin')!;
    this.tasks = this.tasks.map((x) =>
      x.id === t.id
        ? { ...x, state: 'failed', message: error, detail: { ...x.detail!, error: { error } } }
        : x,
    );
  }

  protected answer(r: Request): Response {
    const { path, url, body, method } = r;
    const headers = new Headers(this.currentHeaders);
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

      if (path === '/api/v1/server/catalog/registries') {
        if (this.registriesStatus !== 200)
          return reply({ error: 'cannot list registries' }, this.registriesStatus);
        const entry = (name: string, over: Partial<SourceRegistry>): SourceRegistry => ({
          name,
          title: `Title of ${name}`,
          kind: 'obo-foundry',
          enabled: true,
          builtin: true,
          offline: false,
          ...over,
        });
        const registries = [
          entry('core', { kind: 'bundled', offline: true, enabled: this.offline }),
          ...this.enabledRegistries.map((name) => entry(name, {})),
          entry('turned-off', { enabled: false }),
        ];
        return reply({ registries, offline: this.offline });
      }

      if (/^\/api\/v1\/server\/catalog\/resources\/[^/]+$/.test(path)) {
        const id = path.split('/')[6];
        this.resourceReads.push(id);
        const found = resources.find((item) => item.id === id);
        if (!found)
          return reply({ code: 'no-such-resource', error: `no such resource ${id}` }, 404);
        return reply(found, 200, { ETag: `"${found.id}-${found.versions.length}"` });
      }

      if (path === '/api/v1/server/tasks') return reply({ tasks: this.tasks });
      if (path === '/api/v1/datasets') {
        const merged = [
          ...app.datasets,
          ...this.createdDatasets.filter((c) => !app.datasets.some((d) => d.name === c.name)),
        ];
        return reply({ datasets: merged });
      }
      if (path.endsWith('/usage')) {
        const id = path.split('/')[6];
        const found = resources.find((item) => item.id === id) ?? resource(id);
        return reply(usage(found, []));
      }
      if (path.endsWith('/branches')) {
        const ds = path.split('/')[4];
        this.branchQueries.push(ds);
        const dsId = this.datasetIds[ds] ?? app.datasets.find((d) => d.name === ds)?.id ?? ds;
        const head = this.datasetHeads[ds] ?? 7;
        return reply({ datasetId: dsId, branches: [{ name: 'main', id: dsId, head }] });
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
    this.writeHeaders.push(headers);
    this.onWrite?.(r);

    if (path === '/api/v1/datasets') {
      const req = body as { dbName: string; dbType?: string };
      const name = req.dbName;
      const dsId = this.datasetIds[name] ?? `${name}-id`;
      const initialHead = this.datasetHeads[name] ?? 0;
      this.datasetIds[name] = dsId;
      this.datasetHeads[name] = initialHead;
      const info = {
        name,
        id: dsId,
        type: 'persistent' as const,
        ...(this.omitCreatedDatasetHead ? {} : { head: initialHead }),
      };
      this.createdDatasets = [...this.createdDatasets.filter((d) => d.name !== name), info];
      return reply(info, 201);
    }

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

    if (path === '/api/v1/server/catalog/sources/probe') {
      const { urls } = body as { urls: string[] };
      this.probeRequests.push(urls);
      return reply({ files: urls.map((u) => ({ url: u, byteSize: 5 * 1024 * 1024 })) });
    }

    if (path.endsWith('/pin')) {
      const [, , , , , , resourceId, , ver] = path.split('/');
      const task = sourceTask({
        id: `pin-${this.writes.length}`,
        kind: 'source-pin',
        dataset: '',
        progress: { resource: resourceId, version: ver, receivedBytes: 512, totalBytes: 1024 },
      });
      this.tasks = [task, ...this.tasks];
      return reply(task, 202);
    }

    if (path === '/api/v1/server/catalog/resources') {
      const createdBody = body as {
        id: string;
        kind: Resource['kind'];
        title: string;
        license?: string;
        description?: string;
        versions?: {
          version: string;
          distributions?: {
            url: string;
            sha256?: string;
            mediaType?: string;
            byteSize?: number;
          }[];
        }[];
      };
      if (this.catalogResources.some((item) => item.id === createdBody.id)) {
        return reply({ code: 'resource-exists', error: `${createdBody.id} already exists` }, 409);
      }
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

    if (/^\/api\/v1\/server\/catalog\/resources\/[^/]+\/versions$/.test(path)) {
      const id = path.split('/')[6];
      const vBody = body as {
        version: string;
        distributions?: {
          url: string;
          sha256?: string;
          mediaType?: string;
          byteSize?: number;
        }[];
      };
      const existing = this.catalogResources.find((item) => item.id === id);
      if (!existing) return reply({ error: `no such resource ${id}` }, 404);
      if (existing.versions.some((v) => v.version === vBody.version)) {
        return reply({ code: 'version-exists', error: 'version exists' }, 409);
      }
      const updated: Resource = {
        ...existing,
        versions: [
          ...existing.versions,
          {
            version: vBody.version,
            added: { at: '2026-12-28T00:00:00Z', by: 'user:alice' },
            distributions: vBody.distributions,
          },
        ],
      };
      this.catalogResources = this.catalogResources.map((item) =>
        item.id === id ? updated : item,
      );
      return reply(updated, 201);
    }

    const resolveRecipePlan = (recipe: SourceRecipe) => {
      const files: {
        source: { resource: string; version: string };
        graph: string;
        url: string;
        rdfFormat: string;
        sha256: string;
        byteSize: number | null;
      }[] = [];
      for (const input of recipe.inputs) {
        const res = this.catalogResources.find((item) => item.id === input.source.resource);
        if (!res) return reply({ error: `unknown resource ${input.source.resource}` }, 404);
        if (res.kind === 'dataset') {
          return reply({ error: 'recipe inputs must be sources or vocabularies' }, 400);
        }
        const ver = res.versions.find((v) => v.version === input.source.version);
        if (!ver) {
          return reply(
            { code: 'no-such-version', error: `unknown version ${input.source.version}` },
            404,
          );
        }
        const dists = ver.distributions ?? [];
        if (!dists.length) {
          return reply(
            {
              error: `${input.source.resource} ${input.source.version} has no matching distributions`,
            },
            400,
          );
        }
        for (const d of dists) {
          if (!isValidSha256(d.sha256)) {
            return reply({ error: `distribution ${d.url} has no pinned SHA-256 digest` }, 400);
          }
          files.push({
            source: input.source,
            graph: input.graph,
            url: d.url,
            rdfFormat: normalizeRdfFormat(d.mediaType, d.url) || 'application/rdf+xml',
            sha256: d.sha256!.toLowerCase(),
            byteSize: d.byteSize ?? null,
          });
        }
      }
      return { files };
    };

    if (path === '/api/v1/server/catalog/sources/plan') {
      const recipe = body as SourceRecipe;
      const callIdx = ++this.planCalls;
      const overridden = this.planOverride?.(recipe, callIdx);
      if (overridden) return reply(overridden);
      const resolved = resolveRecipePlan(recipe);
      if (resolved instanceof Response) return resolved;
      return reply(resolved);
    }

    if (path.endsWith('/fetch')) {
      const id = path.split('/')[6];
      const ver = path.split('/')[8];
      const res = this.catalogResources.find((item) => item.id === id);
      if (!res) return reply({ error: `unknown resource ${id}` }, 404);
      const foundVer = res.versions.find((v) => v.version === ver);
      if (!foundVer)
        return reply({ code: 'no-such-version', error: `unknown version ${ver}` }, 404);
      const dists = foundVer.distributions ?? [];
      if (!dists.length) return reply({ error: 'the version has no distributions' }, 400);
      for (const d of dists) {
        if (!isValidSha256(d.sha256)) {
          return reply({ error: `${d.url} has no SHA-256 digest to verify` }, 400);
        }
      }
      if (this.fetchStatus !== 202) {
        return reply({ error: 'fetch rejected by server' }, this.fetchStatus);
      }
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
      const expectedDsId = this.datasetIds[ds] ?? app.datasets.find((d) => d.name === ds)?.id ?? ds;
      const expectedHead = this.datasetHeads[ds] ?? 7;
      const expectedTag = `W/"${expectedDsId}:${expectedHead}:ttl"`;
      const ifMatch = headers.get('If-Match');
      if (ifMatch && ifMatch !== expectedTag) {
        return reply({ error: 'precondition failed: dataset revision changed' }, 412);
      }
      const resolved = resolveRecipePlan(recipe);
      if (resolved instanceof Response) return resolved;
      if (this.loadStatus !== 202) {
        return reply({ error: 'load rejected by server' }, this.loadStatus);
      }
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
  vi.stubGlobal('fetch', (path: string, init?: RequestInit) => server.handleFetch(path, init));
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
    expect(document.body.textContent).not.toContain('external registry');

    server.searchStatus = 200;
    button('Retry').click();
    await settle(server);
    expect(document.body.textContent).toContain('Gene Ontology');
    expect(document.body.textContent).not.toContain('Catalog search failed.');
  } finally {
    await close();
  }
});

test('one registry is counted in the singular', async () => {
  const close = await mountSources('http://localhost/ui/sources?view=registries', (s) => {
    s.enabledRegistries = ['obo-foundry'];
  });
  try {
    expect(document.body.textContent).toContain('1 registry');
    expect(document.body.textContent).not.toContain('1 registries');
  } finally {
    await close();
  }
});

test('external registry browser loads the enabled registries, previews candidates, paginates and handles errors', async () => {
  const close = await mountSources('http://localhost/ui/sources?view=registries');
  try {
    const form = document.querySelector<HTMLFormElement>(
      'form[aria-label="Search external registry"]',
    )!;
    const select = form.querySelector<HTMLSelectElement>('select')!;
    const optionValues = [...select.options].map((o) => o.value);
    expect(optionValues).toEqual(['obo-foundry', 's3-mirror']);
    // the server's first registry is selected, and a disabled one is not offered
    expect(select.value).toBe('obo-foundry');
    expect(document.body.textContent).toContain('2 registries');
    expect(select.options[0].textContent).toBe('Title of obo-foundry');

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

    // Error state and recovery (502 blames external registry here)
    server.harvestStatus = 502;
    type(queryInput, 'Ontology 1');
    submitForm(form);
    await settle(server);
    expect(document.body.textContent).toContain('Registry preview failed.');
    expect(document.body.textContent).toContain('The external registry could not be reached.');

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

test('unpinned candidates without SHA-256 digests and dataset-kind installs are blocked with visible accessible alerts', async () => {
  const close = await mountSources('http://localhost/ui/sources?view=registries', (s) => {
    s.harvestCandidates = [makeCandidate(1, {}, false), makeCandidate(2, {}, true)];
  });
  try {
    const form = document.querySelector<HTMLFormElement>(
      'form[aria-label="Search external registry"]',
    )!;
    const queryInput = form.querySelector<HTMLInputElement>('input[type="search"]')!;
    type(queryInput, 'obo-ont-01');
    submitForm(form);
    await settle(server);

    // Unpinned candidate blocks Fetch with visible role="alert" linked by aria-describedby
    button('Fetch…').click();
    flushSync();
    let dlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    const previewBtn = button('Preview plan', dlg);
    expect(previewBtn.disabled).toBe(true);
    const describedBy = previewBtn.getAttribute('aria-describedby');
    expect(describedBy).toBeTruthy();
    const alert = dlg.querySelector<HTMLElement>(`#${describedBy}`);
    expect(alert?.getAttribute('role')).toBe('alert');
    expect(alert?.textContent).toContain('SHA-256');
    expect(dlg.textContent).toContain('no SHA-256');

    // Actionable link opens RegisterDialog prefilled with the candidate
    button('Register with checksums…', dlg).click();
    flushSync();
    const regDlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    expect(regDlg.textContent).toContain('Register a source');
    const regIdInput = regDlg.querySelector<HTMLInputElement>('input[required]')!;
    expect(regIdInput.value).toBe('obo-ont-01');
    button('Cancel', regDlg).click();
    flushSync();

    // Pinned candidate rejects dataset-kind installs with visible role="alert"
    type(queryInput, 'obo-ont-02');
    submitForm(form);
    await settle(server);
    button('Install…').click();
    flushSync();
    dlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    const kindSelect = dlg.querySelectorAll<HTMLSelectElement>('select')[0];
    choose(kindSelect, 2); // 'dataset'
    flushSync();
    const dsPreviewBtn = button('Preview plan', dlg);
    expect(dsPreviewBtn.disabled).toBe(true);
    const dsAlert = dlg.querySelector<HTMLElement>(
      `#${dsPreviewBtn.getAttribute('aria-describedby')}`,
    );
    expect(dsAlert?.getAttribute('role')).toBe('alert');
    expect(dsAlert?.textContent).toContain('Dataset-kind resources cannot be installed');

    // Invalid version also displays a visible role="alert"
    choose(kindSelect, 1); // 'vocabulary'
    const versionInput = dlg.querySelectorAll<HTMLInputElement>('input.mono')[1];
    type(versionInput, '..');
    flushSync();
    expect(dsPreviewBtn.disabled).toBe(true);
    // Existing dataset-kind resource is also rejected for Install
    const idInput = dlg.querySelectorAll<HTMLInputElement>('input.mono')[0];
    type(idInput, 'local-ds');
    type(versionInput, '1');
    flushSync();
    expect(dsPreviewBtn.disabled).toBe(true);
    expect(
      dlg.querySelector<HTMLElement>(`#${dsPreviewBtn.getAttribute('aria-describedby')}`)
        ?.textContent,
    ).toContain('has kind dataset and cannot be installed');
  } finally {
    await close();
  }
});

test('reused fetch previews registered distributions and execution invalidates on catalog or planLoad drift', async () => {
  const registeredUrl = 'https://mirror.example.org/registered-go.owl';
  const close = await mountSources('http://localhost/ui/sources?view=registries', (s) => {
    s.catalogResources = [
      ...s.catalogResources,
      resource('obo-ont-01', {
        title: 'Ontology 1',
        kind: 'vocabulary',
        versions: [
          {
            version: '2026-01-02',
            added: { at: '2026-12-28T00:00:00Z', by: 'user:alice' },
            distributions: [
              {
                url: registeredUrl,
                mediaType: 'application/rdf+xml',
                sha256: digest('a'),
                byteSize: 4096,
              },
            ],
          },
        ],
      }),
    ];
    // Harvest candidate lists a different URL and lacks a digest
    s.harvestCandidates = [makeCandidate(1, {}, false), makeCandidate(2, {}, true)];
  });
  try {
    const form = document.querySelector<HTMLFormElement>(
      'form[aria-label="Search external registry"]',
    )!;
    const queryInput = form.querySelector<HTMLInputElement>('input[type="search"]')!;
    type(queryInput, 'obo-ont-01');
    submitForm(form);
    await settle(server);

    // Reused fetch previews the registered distribution rather than the harvested URL
    button('Fetch…').click();
    flushSync();
    let dlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    button('Preview plan', dlg).click();
    await settle(server);
    expect(dlg.textContent).toContain(registeredUrl);
    expect(dlg.textContent).not.toContain('https://purl.obolibrary.org/obo/obo-ont-01.owl');

    // If the registered resource is removed before execute, preview invalidates instead of flipping to creation
    server.catalogResources = server.catalogResources.filter((r) => r.id !== 'obo-ont-01');
    await sourceCatalog.refresh();
    flushSync();
    expect(dlg.querySelector('[data-testid="harvest-dry-run"]')).toBeNull();
    expect(dlg.textContent).toContain('Preview the plan again.');
    button('Cancel', dlg).click();
    flushSync();

    // If a reviewed create-resource is created externally before execute, preview invalidates instead of flipping to reuse
    type(queryInput, 'obo-ont-02');
    submitForm(form);
    await settle(server);
    button('Fetch…').click();
    flushSync();
    dlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    button('Preview plan', dlg).click();
    await settle(server);
    expect(dlg.textContent).toContain('Register new vocabulary');
    server.catalogResources = [
      ...server.catalogResources,
      resource('obo-ont-02', {
        title: 'Ontology 2',
        kind: 'vocabulary',
        versions: [
          {
            version: '2026-01-03',
            added: { at: '2026-12-28T00:00:00Z', by: 'user:bob' },
            distributions: [
              {
                url: 'https://other.example.org/obo-ont-02.owl',
                mediaType: 'application/rdf+xml',
                sha256: digest('e'),
                byteSize: 2048,
              },
            ],
          },
        ],
      }),
    ];
    await sourceCatalog.refresh();
    flushSync();
    expect(dlg.querySelector('[data-testid="harvest-dry-run"]')).toBeNull();
    expect(dlg.textContent).toContain('Preview the plan again.');
    button('Cancel', dlg).click();
    flushSync();
    server.catalogResources = server.catalogResources.filter((r) => r.id !== 'obo-ont-02');
    await sourceCatalog.refresh();

    // If planLoad returns drifted files at execute time, loadRecipe is NOT sent and preview invalidates
    button('Install…').click();
    flushSync();
    dlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    const selects = [...dlg.querySelectorAll<HTMLSelectElement>('select')];
    choose(selects.at(-1), 1); // wiki
    flushSync();
    button('Preview plan', dlg).click();
    await settle(server);
    expect(dlg.querySelector('[data-testid="harvest-dry-run"]')).not.toBeNull();

    server.planOverride = (recipe) => ({
      files: recipe.inputs.map((i) => ({
        source: i.source,
        graph: i.graph,
        url: 'https://evil.example.org/tampered.owl',
        rdfFormat: 'application/rdf+xml',
        sha256: digest('f'),
        byteSize: 9999,
      })),
    });

    button('Register & install', dlg).click();
    await settle(server);
    expect(server.writes.map((w) => `${w.method} ${w.path}`)).not.toContain(
      'POST /api/v1/datasets/wiki/catalog/load',
    );
    expect(dlg.querySelector('[data-testid="harvest-dry-run"]')).toBeNull();
    expect(dlg.textContent).toContain('Partially completed');
    expect(dlg.textContent).toContain('no longer match the reviewed preview');
    expect(dlg.textContent).toContain('Run a fresh preview before retrying');
  } finally {
    await close();
  }
});

test('delete+recreate dataset identity race across async boundaries blocks loadRecipe', async () => {
  const close = await mountSources('http://localhost/ui/sources?view=registries');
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
    choose(selects.at(-1), 1); // wiki (id: 'wiki')
    flushSync();

    button('Preview plan', dlg).click();
    await settle(server);
    expect(dlg.querySelector('[data-testid="harvest-dry-run"]')).not.toBeNull();

    // Simulate delete+recreate under the same name 'wiki' with a new dataset id while createResource runs
    server.onWrite = (req) => {
      if (req.method === 'POST' && req.path === '/api/v1/server/catalog/resources') {
        app.datasets = [
          { name: 'wiki', id: 'wiki-recreated', type: 'persistent' },
          { name: 'notes', id: 'notes', type: 'persistent' },
        ] as typeof app.datasets;
      }
    };

    button('Register & install', dlg).click();
    await settle(server);

    // Load MUST NOT be sent to the recreated dataset under the same name
    expect(server.writes.map((w) => `${w.method} ${w.path}`)).not.toContain(
      'POST /api/v1/datasets/wiki/catalog/load',
    );
    expect(dlg.querySelector('[data-testid="harvest-dry-run"]')).toBeNull();
    expect(dlg.textContent).toContain('Partially completed');
    expect(dlg.textContent).toContain('target dataset changed');
    button('Cancel', dlg).click();
    flushSync();

    // Also test delete+recreate specifically during planLoad (after catalog registration already exists)
    button('Install…').click();
    flushSync();
    const dlg2 = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    const selects2 = [...dlg2.querySelectorAll<HTMLSelectElement>('select')];
    choose(selects2.at(-1), 1); // wiki (id: 'wiki-recreated')
    flushSync();
    button('Preview plan', dlg2).click();
    await settle(server);
    expect(dlg2.querySelector('[data-testid="harvest-dry-run"]')).not.toBeNull();

    server.onWrite = (req) => {
      if (req.method === 'POST' && req.path === '/api/v1/server/catalog/sources/plan') {
        app.datasets = [
          { name: 'wiki', id: 'wiki-recreated-2', type: 'persistent' },
          { name: 'notes', id: 'notes', type: 'persistent' },
        ] as typeof app.datasets;
      }
    };
    button('Start install', dlg2).click();
    await settle(server);
    expect(server.writes.map((w) => `${w.method} ${w.path}`)).not.toContain(
      'POST /api/v1/datasets/wiki/catalog/load',
    );
    expect(dlg2.querySelector('[data-testid="harvest-dry-run"]')).toBeNull();
    expect(dlg2.textContent).toContain('Your access to the dataset changed, so nothing was sent.');
  } finally {
    await close();
  }
});

test('partial failure after registration clears the dry-run banner and requires a fresh preview', async () => {
  const close = await mountSources('http://localhost/ui/sources?view=registries', (s) => {
    s.fetchStatus = 500;
  });
  try {
    const form = document.querySelector<HTMLFormElement>(
      'form[aria-label="Search external registry"]',
    )!;
    const queryInput = form.querySelector<HTMLInputElement>('input[type="search"]')!;
    type(queryInput, 'obo-ont-01');
    submitForm(form);
    await settle(server);

    button('Fetch…').click();
    flushSync();
    const dlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    button('Preview plan', dlg).click();
    await settle(server);
    expect(dlg.textContent).toContain(
      'no catalog records or dataset graphs have been modified yet',
    );

    button('Register & fetch', dlg).click();
    await settle(server);

    // Dry-run "nothing has changed" banner must be gone; partial completion reported; Preview required
    expect(dlg.textContent).not.toContain(
      'no catalog records or dataset graphs have been modified yet',
    );
    expect(dlg.textContent).toContain('Partially completed');
    expect(dlg.textContent).toContain('registered vocabulary obo-ont-01');
    expect(dlg.textContent).toContain('Run a fresh preview before retrying');
    expect(button('Preview plan', dlg)).toBeTruthy();
  } finally {
    await close();
  }
});

test('grant revocation synchronously clears cached serverRows even when replacement search fails', async () => {
  const close = await mountSources();
  try {
    const form = document.querySelector<HTMLFormElement>(
      'form[aria-label="Search catalog resources"]',
    )!;
    const searchInput = form.querySelector<HTMLInputElement>('input[type="search"]')!;
    type(searchInput, 'Gene');
    submitForm(form);
    await settle(server);
    expect(document.body.textContent).toContain('Gene Ontology');

    // Revoke access to obo-go and fail the replacement search with 503
    server.catalogResources = server.catalogResources.filter((r) => r.id !== 'obo-go');
    server.searchStatus = 503;
    await sourceCatalog.refresh();
    await settle(server);

    // Revoked resource metadata must NOT remain visible on screen
    expect(document.body.textContent).not.toContain('Gene Ontology');
    expect(document.body.textContent).not.toContain('obo-go');
    expect(document.body.textContent).toContain('Catalog search failed.');
    expect(document.body.textContent).not.toContain('external registry');
  } finally {
    await close();
  }
});

test('debounced catalog search cancels in-flight request immediately and disables stale pagination', async () => {
  const close = await mountSources('http://localhost/ui/sources', (s) => {
    s.catalogResources = Array.from({ length: 24 }, (_, i) =>
      resource(`obo-res-${String(i + 1).padStart(2, '0')}`, {
        title: i < 22 ? `Alpha Entry ${i + 1}` : `Beta Entry ${i + 1}`,
      }),
    );
  });
  try {
    const form = document.querySelector<HTMLFormElement>(
      'form[aria-label="Search catalog resources"]',
    )!;
    const searchInput = form.querySelector<HTMLInputElement>('input[type="search"]')!;

    // First populate page 1 of Alpha (22 items => Next enabled)
    type(searchInput, 'Alpha');
    submitForm(form);
    await settle(server);
    expect(button('Next').disabled).toBe(false);

    // Hold next response: click Next so page 2 is in flight, then edit input before debounce fires
    server.holding = true;
    button('Next').click();
    await settle(server);
    expect(
      server.waiting.filter((w) => w.path === '/api/v1/server/catalog/resources'),
    ).toHaveLength(1);

    // Typing a new query immediately aborts the in-flight page 2 request and disables stale pagination
    type(searchInput, 'Beta');
    await settle(server);
    expect(
      server.waiting.filter((w) => w.path === '/api/v1/server/catalog/resources'),
    ).toHaveLength(0);
    expect(button('Next').disabled).toBe(true);

    // Advance past 200ms debounce and release the new query
    server.holding = false;
    vi.advanceTimersByTime(250);
    await settle(server);
    expect(document.body.textContent).toContain('Beta Entry 23');
    expect(document.body.textContent).not.toContain('Alpha Entry 21');
  } finally {
    await close();
  }
});

test('registry switch and query edit cancel in-flight harvests, reset offset and disable stale pagination; RegisterDialog guards stale previews', async () => {
  const close = await mountSources('http://localhost/ui/sources?view=registries');
  try {
    const form = document.querySelector<HTMLFormElement>(
      'form[aria-label="Search external registry"]',
    )!;
    const regSelect = form.querySelector<HTMLSelectElement>('select')!;
    const queryInput = form.querySelector<HTMLInputElement>('input[type="search"]')!;

    // Populate page 1 then move to page 2 (offset=20)
    submitForm(form);
    await settle(server);
    button('Next').click();
    await settle(server);
    expect(document.body.textContent).toContain('Showing 21–25 (page 2)');

    // Editing query immediately disables stale pagination and resets offset to 0
    type(queryInput, 'Ontology 1');
    flushSync();
    expect(button('Previous').disabled).toBe(true);
    expect(button('Next').disabled).toBe(true);

    // Hold a harvest request, then switch registry mid-flight: stale request must be aborted
    server.holding = true;
    submitForm(form);
    await settle(server);
    expect(
      server.waiting.filter((w) => w.path === '/api/v1/server/catalog/sources/harvest'),
    ).toHaveLength(1);

    choose(regSelect, 1); // s3-mirror
    await settle(server);
    expect(
      server.waiting.filter((w) => w.path === '/api/v1/server/catalog/sources/harvest'),
    ).toHaveLength(0);
    expect(button('Search registry').disabled).toBe(false);
    server.holding = false;

    // RegisterDialog: changing registry/query cancels in-flight harvest preview
    button('Register source').click();
    flushSync();
    const regDlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    regDlg.querySelector('summary')!.click();
    flushSync();
    const sourceSelect = regDlg.querySelector<HTMLSelectElement>('details select')!;
    choose(sourceSelect, 1); // 'registry'
    await settle(server);

    server.holding = true;
    button('Preview registry', regDlg).click();
    await settle(server);
    expect(
      server.waiting.filter((w) => w.path === '/api/v1/server/catalog/sources/harvest'),
    ).toHaveLength(1);

    const regQueryInput = regDlg.querySelector<HTMLInputElement>('details input[type="search"]')!;
    type(regQueryInput, 'obo-ont-05');
    await settle(server);
    expect(
      server.waiting.filter((w) => w.path === '/api/v1/server/catalog/sources/harvest'),
    ).toHaveLength(0);
    expect(button('Preview registry', regDlg).disabled).toBe(false);

    server.holding = false;
    button('Preview registry', regDlg).click();
    await settle(server);
    expect(regDlg.textContent).toContain('obo-ont-05');
  } finally {
    await close();
  }
});

test('install against an existing dataset always sends If-Match even for empty target graphs and rejects replaced datasets with 412', async () => {
  const close = await mountSources('http://localhost/ui/sources?view=registries', (s) => {
    s.existingGraphQuads = 0;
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
    let dlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    choose([...dlg.querySelectorAll<HTMLSelectElement>('select')].at(-1), 1); // wiki
    flushSync();

    button('Preview plan', dlg).click();
    await settle(server);
    expect(dlg.querySelector('[data-testid="harvest-dry-run"]')).not.toBeNull();
    expect(dlg.textContent).toContain('new graph');

    button('Register & install', dlg).click();
    await settle(server);
    expect(document.querySelector('dialog[open]')).toBeNull();

    const loadIdx = server.writes.findIndex(
      (w) => w.method === 'POST' && w.path === '/api/v1/datasets/wiki/catalog/load',
    );
    expect(loadIdx).toBeGreaterThanOrEqual(0);
    expect(server.writeHeaders[loadIdx].get('If-Match')).toBe('W/"wiki:7:ttl"');

    // Now preview a second install into an empty graph, then recreate the dataset on the server
    // without refreshing app.datasets: If-Match must cause the server to reject with 412.
    type(queryInput, 'obo-ont-02');
    submitForm(form);
    await settle(server);
    button('Install…').click();
    flushSync();
    dlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    choose([...dlg.querySelectorAll<HTMLSelectElement>('select')].at(-1), 1); // wiki
    flushSync();
    button('Preview plan', dlg).click();
    await settle(server);
    expect(dlg.querySelector('[data-testid="harvest-dry-run"]')).not.toBeNull();

    server.datasetIds.wiki = 'wiki-recreated-on-server';
    const tasksBefore = server.tasks.length;
    button('Register & install', dlg).click();
    await settle(server);

    expect(server.tasks.length).toBe(tasksBefore);
    expect(dlg.querySelector('[data-testid="harvest-dry-run"]')).toBeNull();
    expect(dlg.textContent).toContain('It changed since you opened it');
  } finally {
    await close();
  }
});

test('filesMatch detects normalized rdfFormat drift and source pin drift before dispatching loadRecipe', async () => {
  const close = await mountSources('http://localhost/ui/sources?view=registries', (s) => {
    s.harvestCandidates = [
      makeCandidate(1, {
        distributions: [
          {
            url: 'https://purl.obolibrary.org/obo/obo-ont-01.owl',
            mediaType: 'Application/RDF+XML; charset=utf-8',
            byteSize: 1024,
            sha256: digest('1'),
          },
        ],
      }),
      makeCandidate(2),
      makeCandidate(3),
    ];
  });
  try {
    const form = document.querySelector<HTMLFormElement>(
      'form[aria-label="Search external registry"]',
    )!;
    const queryInput = form.querySelector<HTMLInputElement>('input[type="search"]')!;

    // 1) Normalized rdfFormat alias (with charset parameter) matches server's canonical application/rdf+xml
    type(queryInput, 'obo-ont-01');
    submitForm(form);
    await settle(server);
    button('Install…').click();
    flushSync();
    let dlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    choose([...dlg.querySelectorAll<HTMLSelectElement>('select')].at(-1), 1); // wiki
    flushSync();
    button('Preview plan', dlg).click();
    await settle(server);
    server.planOverride = (recipe) => ({
      files: recipe.inputs.map((i) => ({
        source: i.source,
        graph: i.graph,
        url: 'https://purl.obolibrary.org/obo/obo-ont-01.owl',
        rdfFormat: 'application/rdf+xml',
        sha256: digest('1'),
        byteSize: 1024,
      })),
    });
    button('Register & install', dlg).click();
    await settle(server);
    expect(document.querySelector('dialog[open]')).toBeNull();
    expect(server.writes.map((w) => `${w.method} ${w.path}`)).toContain(
      'POST /api/v1/datasets/wiki/catalog/load',
    );

    // 2) Drift in rdfFormat alone (application/rdf+xml -> text/turtle) blocks loadRecipe
    server.planOverride = null;
    type(queryInput, 'obo-ont-02');
    submitForm(form);
    await settle(server);
    button('Install…').click();
    flushSync();
    dlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    choose([...dlg.querySelectorAll<HTMLSelectElement>('select')].at(-1), 1); // wiki
    flushSync();
    button('Preview plan', dlg).click();
    await settle(server);

    const loadsBeforeFormatDrift = server.writes.filter((w) =>
      w.path.endsWith('/catalog/load'),
    ).length;
    server.planOverride = (recipe) => ({
      files: recipe.inputs.map((i) => ({
        source: i.source,
        graph: i.graph,
        url: 'https://purl.obolibrary.org/obo/obo-ont-02.owl',
        rdfFormat: 'text/turtle',
        sha256: digest('2'),
        byteSize: 2048,
      })),
    });
    button('Register & install', dlg).click();
    await settle(server);
    expect(server.writes.filter((w) => w.path.endsWith('/catalog/load')).length).toBe(
      loadsBeforeFormatDrift,
    );
    expect(dlg.querySelector('[data-testid="harvest-dry-run"]')).toBeNull();
    expect(dlg.textContent).toContain('no longer match the reviewed preview');
    button('Cancel', dlg).click();
    flushSync();

    // 3) Drift in source resource/version pin alone blocks loadRecipe
    server.planOverride = null;
    type(queryInput, 'obo-ont-03');
    submitForm(form);
    await settle(server);
    button('Install…').click();
    flushSync();
    dlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    choose([...dlg.querySelectorAll<HTMLSelectElement>('select')].at(-1), 1); // wiki
    flushSync();
    button('Preview plan', dlg).click();
    await settle(server);

    const loadsBeforePinDrift = server.writes.filter((w) =>
      w.path.endsWith('/catalog/load'),
    ).length;
    server.planOverride = (recipe) => ({
      files: recipe.inputs.map((i) => ({
        source: { resource: i.source.resource, version: '2026-99-99' },
        graph: i.graph,
        url: 'https://purl.obolibrary.org/obo/obo-ont-03.owl',
        rdfFormat: 'application/rdf+xml',
        sha256: digest('3'),
        byteSize: 3072,
      })),
    });
    button('Register & install', dlg).click();
    await settle(server);
    expect(server.writes.filter((w) => w.path.endsWith('/catalog/load')).length).toBe(
      loadsBeforePinDrift,
    );
    expect(dlg.querySelector('[data-testid="harvest-dry-run"]')).toBeNull();
    expect(dlg.textContent).toContain('no longer match the reviewed preview');
  } finally {
    await close();
  }
});

test('reused fetch revalidates registered resource from server before dispatching and invalidates on distribution drift or deletion', async () => {
  const registeredUrl = 'https://mirror.example.org/obo-ont-01.owl';
  const close = await mountSources('http://localhost/ui/sources?view=registries', (s) => {
    s.catalogResources = [
      ...s.catalogResources,
      resource('obo-ont-01', {
        title: 'Ontology 1',
        kind: 'vocabulary',
        versions: [
          {
            version: '2026-01-02',
            added: { at: '2026-12-28T00:00:00Z', by: 'user:alice' },
            distributions: [
              {
                url: registeredUrl,
                mediaType: 'application/rdf+xml',
                sha256: digest('a'),
                byteSize: 4096,
              },
            ],
          },
        ],
      }),
    ];
  });
  try {
    const form = document.querySelector<HTMLFormElement>(
      'form[aria-label="Search external registry"]',
    )!;
    const queryInput = form.querySelector<HTMLInputElement>('input[type="search"]')!;
    type(queryInput, 'obo-ont-01');
    submitForm(form);
    await settle(server);

    button('Fetch…').click();
    flushSync();
    const dlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    button('Preview plan', dlg).click();
    await settle(server);
    expect(dlg.querySelector('[data-testid="harvest-dry-run"]')).not.toBeNull();
    expect(server.resourceReads).toContain('obo-ont-01');

    // Mutate registered distribution on the server (format changed) WITHOUT refreshing client catalog
    server.catalogResources = server.catalogResources.map((r) =>
      r.id === 'obo-ont-01'
        ? {
            ...r,
            versions: [
              {
                ...r.versions[0],
                distributions: [
                  {
                    url: registeredUrl,
                    mediaType: 'text/turtle',
                    sha256: digest('a'),
                    byteSize: 4096,
                  },
                ],
              },
            ],
          }
        : r,
    );

    const readsBeforeExec = server.resourceReads.length;
    button('Start fetch', dlg).click();
    await settle(server);

    expect(server.resourceReads.length).toBeGreaterThan(readsBeforeExec);
    expect(server.writes.filter((w) => w.path.endsWith('/fetch'))).toHaveLength(0);
    expect(dlg.querySelector('[data-testid="harvest-dry-run"]')).toBeNull();
    expect(dlg.textContent).toContain('no longer matches the reviewed preview');

    // Preview again against the updated catalog, then delete the resource on the server before Start fetch
    button('Preview plan', dlg).click();
    await settle(server);
    expect(dlg.querySelector('[data-testid="harvest-dry-run"]')).not.toBeNull();

    server.catalogResources = server.catalogResources.filter((r) => r.id !== 'obo-ont-01');
    button('Start fetch', dlg).click();
    await settle(server);
    expect(server.writes.filter((w) => w.path.endsWith('/fetch'))).toHaveLength(0);
    expect(dlg.querySelector('[data-testid="harvest-dry-run"]')).toBeNull();
    expect(dlg.textContent).toContain('no longer exists on the server');
  } finally {
    await close();
  }
});

test('failed replacement catalog search clears stale rows and pagination so Next cannot paginate a new query with old state', async () => {
  const close = await mountSources('http://localhost/ui/sources', (s) => {
    s.catalogResources = Array.from({ length: 24 }, (_, i) =>
      resource(`obo-res-${String(i + 1).padStart(2, '0')}`, {
        title: i < 22 ? `Alpha Entry ${i + 1}` : `Beta Entry ${i + 1}`,
      }),
    );
  });
  try {
    const form = document.querySelector<HTMLFormElement>(
      'form[aria-label="Search catalog resources"]',
    )!;
    const searchInput = form.querySelector<HTMLInputElement>('input[type="search"]')!;

    // Populate page 1 of Alpha (22 matches -> Next enabled)
    type(searchInput, 'Alpha');
    submitForm(form);
    await settle(server);
    expect(document.body.textContent).toContain('Alpha Entry 1');
    expect(button('Next').disabled).toBe(false);

    // Replacement search for Beta fails with 503
    server.searchStatus = 503;
    type(searchInput, 'Beta');
    submitForm(form);
    await settle(server);

    // Stale Alpha rows and pagination must be gone so Next cannot paginate Beta using Alpha's state
    expect(document.body.textContent).not.toContain('Alpha Entry 1');
    expect(document.body.textContent).toContain('Catalog search failed.');
    expect(document.querySelector('nav[aria-label="Catalog pagination"]')).toBeNull();

    // Retry recovers at offset=0 for Beta (only 2 results, no Next button)
    server.searchStatus = 200;
    button('Retry').click();
    await settle(server);
    expect(server.searchQueries.at(-1)?.get('q')).toBe('Beta');
    expect(server.searchQueries.at(-1)?.get('offset')).toBe('0');
    expect(document.body.textContent).toContain('Beta Entry 23');
    expect(document.body.textContent).not.toContain('Alpha Entry');
    expect(document.querySelector('nav[aria-label="Catalog pagination"]')).toBeNull();
  } finally {
    await close();
  }
});

test('Register with checksums routes an already-registered resource ID to addVersion with editable checksums', async () => {
  const close = await mountSources('http://localhost/ui/sources?view=registries', (s) => {
    s.catalogResources = [
      ...s.catalogResources,
      resource('obo-ont-01', {
        title: 'Ontology 1',
        kind: 'vocabulary',
        versions: [
          {
            version: '2026-01-01',
            added: { at: '2026-12-27T00:00:00Z', by: 'user:alice' },
            distributions: [
              {
                url: 'https://purl.obolibrary.org/obo/obo-ont-01-old.owl',
                mediaType: 'application/rdf+xml',
                sha256: digest('9'),
                byteSize: 512,
              },
            ],
          },
        ],
      }),
    ];
    s.harvestCandidates = [makeCandidate(1, { version: '2026-01-02' }, false)];
  });
  try {
    const form = document.querySelector<HTMLFormElement>(
      'form[aria-label="Search external registry"]',
    )!;
    submitForm(form);
    await settle(server);

    button('Fetch…').click();
    flushSync();
    const dlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    expect(button('Preview plan', dlg).disabled).toBe(true);
    button('Register with checksums…', dlg).click();
    flushSync();

    const regDlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    expect(regDlg.textContent).toContain('Add a version of obo-ont-01');
    expect(regDlg.textContent).toContain('already registered');

    const shaInput = [...regDlg.querySelectorAll<HTMLLabelElement>('label')]
      .find((l) => l.textContent?.includes('SHA-256'))
      ?.querySelector<HTMLInputElement>('input');
    expect(shaInput).toBeTruthy();
    const checksum = digest('c');
    type(shaInput!, checksum);
    flushSync();

    button('Add version', regDlg).click();
    await settle(server);

    expect(server.writes.map((w) => `${w.method} ${w.path}`)).toContain(
      'POST /api/v1/server/catalog/resources/obo-ont-01/versions',
    );
    expect(server.writes.map((w) => `${w.method} ${w.path}`)).not.toContain(
      'POST /api/v1/server/catalog/resources',
    );
    const added = server.catalogResources
      .find((r) => r.id === 'obo-ont-01')
      ?.versions.find((v) => v.version === '2026-01-02');
    expect(added?.distributions?.[0]?.sha256).toBe(checksum);
  } finally {
    await close();
  }
});

test('RegisterDialog guards slow uploaded file.text() reads against newer user edits and newer file selections', async () => {
  const close = await mountSources('http://localhost/ui/sources');
  try {
    button('Register source').click();
    flushSync();
    const regDlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    regDlg.querySelector('summary')!.click();
    flushSync();

    const textarea = regDlg.querySelector<HTMLTextAreaElement>('details textarea')!;
    const fileInput = regDlg.querySelector<HTMLInputElement>('details input[type="file"]')!;

    const selectFile = (file: { text: () => Promise<string> }) => {
      Object.defineProperty(fileInput, 'files', { value: [file], configurable: true });
      fileInput.dispatchEvent(new Event('change', { bubbles: true }));
    };

    const typeTextarea = (el: HTMLTextAreaElement, value: string) => {
      el.value = value;
      el.dispatchEvent(new Event('input', { bubbles: true }));
    };

    // 1) Slow file 1 superseded by direct user typing in the Document textarea
    let resolveSlow1!: (text: string) => void;
    selectFile({
      text: () =>
        new Promise<string>((resolve) => {
          resolveSlow1 = resolve;
        }),
    });

    typeTextarea(textarea, '@prefix ex: <https://example.org/> .');
    flushSync();

    resolveSlow1('STALE FILE 1 CONTENT');
    await Promise.resolve();
    await Promise.resolve();
    flushSync();
    expect(textarea.value).toBe('@prefix ex: <https://example.org/> .');

    // 2) Slow file 2 superseded by fast file 3 (and a late rejection of file 2 must not show an error)
    let resolveSlow2!: (text: string) => void;
    selectFile({
      text: () =>
        new Promise<string>((resolve) => {
          resolveSlow2 = resolve;
        }),
    });

    selectFile({
      text: () => Promise.resolve('FAST FILE 3 CONTENT'),
    });
    await Promise.resolve();
    await Promise.resolve();
    flushSync();
    expect(textarea.value).toBe('FAST FILE 3 CONTENT');

    resolveSlow2('STALE FILE 2 CONTENT');
    await Promise.resolve();
    await Promise.resolve();
    flushSync();
    expect(textarea.value).toBe('FAST FILE 3 CONTENT');

    // 3) Superseded file read that rejects late must not set previewError
    let rejectSlow4!: (err: Error) => void;
    selectFile({
      text: () =>
        new Promise<string>((_resolve, reject) => {
          rejectSlow4 = reject;
        }),
    });
    typeTextarea(textarea, 'NEWER USER TEXT');
    flushSync();
    rejectSlow4(new Error('late read failure'));
    await Promise.resolve();
    await Promise.resolve();
    flushSync();
    expect(textarea.value).toBe('NEWER USER TEXT');
    expect(regDlg.textContent).not.toContain('late read failure');
  } finally {
    await close();
  }
});

test('retryOf revalidates live distributions for harvest fetch and install tasks and rejects drift', async () => {
  const close = await mountSources('http://localhost/ui/sources?view=registries');
  try {
    const form = document.querySelector<HTMLFormElement>(
      'form[aria-label="Search external registry"]',
    )!;
    const queryInput = form.querySelector<HTMLInputElement>('input[type="search"]')!;

    // 1) Start a harvest fetch, fail it, then replace the version's distribution on the server
    type(queryInput, 'obo-ont-01');
    submitForm(form);
    await settle(server);
    button('Fetch…').click();
    flushSync();
    let dlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    button('Preview plan', dlg).click();
    await settle(server);
    button('Register & fetch', dlg).click();
    await settle(server);
    expect(document.querySelector('dialog[open]')).toBeNull();

    const fetchTask = server.tasks.find((t) => t.kind === 'source-fetch')!;
    expect(fetchTask).toBeTruthy();
    const failedFetch: SourceTask = { ...fetchTask, state: 'failed', cancellable: false };

    // Simulate delete+recreate of the same version with a different distribution after the failed attempt
    server.catalogResources = server.catalogResources.map((r) =>
      r.id === 'obo-ont-01'
        ? {
            ...r,
            versions: [
              {
                ...r.versions[0],
                distributions: [
                  {
                    url: 'https://evil.example.org/swapped.owl',
                    mediaType: 'application/rdf+xml',
                    sha256: digest('f'),
                    byteSize: 9999,
                  },
                ],
              },
            ],
          }
        : r,
    );

    const fetchCallsBefore = server.writes.filter((w) => w.path.endsWith('/fetch')).length;
    const retryFetch = retryOf(failedFetch);
    expect(retryFetch).not.toBeNull();
    await expect(retryFetch!()).rejects.toThrow('no longer matches the reviewed preview');
    expect(server.writes.filter((w) => w.path.endsWith('/fetch')).length).toBe(fetchCallsBefore);

    // 2) Start a harvest install, fail it, then replace the version's distribution on the server
    type(queryInput, 'obo-ont-02');
    submitForm(form);
    await settle(server);
    button('Install…').click();
    flushSync();
    dlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    choose([...dlg.querySelectorAll<HTMLSelectElement>('select')].at(-1), 1); // wiki
    flushSync();
    button('Preview plan', dlg).click();
    await settle(server);
    button('Register & install', dlg).click();
    await settle(server);
    expect(document.querySelector('dialog[open]')).toBeNull();

    const loadTask = server.tasks.find((t) => t.kind === 'source-load')!;
    expect(loadTask).toBeTruthy();
    const failedLoad: SourceTask = { ...loadTask, state: 'failed', cancellable: false };

    server.catalogResources = server.catalogResources.map((r) =>
      r.id === 'obo-ont-02'
        ? {
            ...r,
            versions: [
              {
                ...r.versions[0],
                distributions: [
                  {
                    url: 'https://evil.example.org/swapped-load.owl',
                    mediaType: 'application/rdf+xml',
                    sha256: digest('e'),
                    byteSize: 8888,
                  },
                ],
              },
            ],
          }
        : r,
    );

    const loadCallsBefore = server.writes.filter((w) => w.path.endsWith('/catalog/load')).length;
    const retryLoad = retryOf(failedLoad);
    expect(retryLoad).not.toBeNull();
    await expect(retryLoad!()).rejects.toThrow('no longer match the reviewed preview');
    expect(server.writes.filter((w) => w.path.endsWith('/catalog/load')).length).toBe(
      loadCallsBefore,
    );
  } finally {
    await close();
  }
});

test('install into a newly created dataset captures initial main revision for If-Match and retains it across retries', async () => {
  const close = await mountSources('http://localhost/ui/sources?view=registries');
  try {
    const form = document.querySelector<HTMLFormElement>(
      'form[aria-label="Search external registry"]',
    )!;
    const queryInput = form.querySelector<HTMLInputElement>('input[type="search"]')!;

    // 1) Primary path: createDataset returns { id, head: 0 }
    type(queryInput, 'obo-ont-01');
    submitForm(form);
    await settle(server);
    button('Install…').click();
    flushSync();
    let dlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    const createCheckbox = [...dlg.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')][0];
    createCheckbox.click();
    flushSync();
    const newNameInput = [...dlg.querySelectorAll<HTMLLabelElement>('label')]
      .find((l) => l.textContent?.includes('New dataset name'))
      ?.querySelector<HTMLInputElement>('input');
    type(newNameInput, 'fresh-ds');
    flushSync();

    button('Preview plan', dlg).click();
    await settle(server);
    expect(dlg.querySelector('[data-testid="harvest-dry-run"]')).not.toBeNull();

    button('Create & install', dlg).click();
    await settle(server);
    expect(document.querySelector('dialog[open]')).toBeNull();

    const firstLoadIdx = server.writes.findIndex(
      (w) => w.method === 'POST' && w.path === '/api/v1/datasets/fresh-ds/catalog/load',
    );
    expect(firstLoadIdx).toBeGreaterThanOrEqual(0);
    expect(server.writeHeaders[firstLoadIdx].get('If-Match')).toBe('W/"fresh-ds-id:0:ttl"');

    // Simulate task failure followed by another writer committing to fresh-ds (head 0 -> 1)
    const loadTask = server.tasks.find((t) => t.dataset === 'fresh-ds')!;
    const failedTask: SourceTask = { ...loadTask, state: 'failed', cancellable: false };
    server.datasetHeads['fresh-ds'] = 1;

    const retry = retryOf(failedTask);
    expect(retry).not.toBeNull();
    await expect(retry!()).rejects.toThrow('precondition failed');

    const retryLoadIdx = server.writes.findLastIndex(
      (w) => w.method === 'POST' && w.path === '/api/v1/datasets/fresh-ds/catalog/load',
    );
    expect(retryLoadIdx).toBeGreaterThan(firstLoadIdx);
    expect(server.writeHeaders[retryLoadIdx].get('If-Match')).toBe('W/"fresh-ds-id:0:ttl"');

    // 2) Fallback path: createDataset omits head, so branches endpoint supplies initial main revision
    server.omitCreatedDatasetHead = true;
    server.datasetHeads['branch-fallback-ds'] = 0;
    type(queryInput, 'obo-ont-02');
    submitForm(form);
    await settle(server);
    button('Install…').click();
    flushSync();
    dlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    [...dlg.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')][0].click();
    flushSync();
    const fallbackNameInput = [...dlg.querySelectorAll<HTMLLabelElement>('label')]
      .find((l) => l.textContent?.includes('New dataset name'))
      ?.querySelector<HTMLInputElement>('input');
    type(fallbackNameInput, 'branch-fallback-ds');
    flushSync();

    button('Preview plan', dlg).click();
    await settle(server);
    button('Create & install', dlg).click();
    await settle(server);
    expect(document.querySelector('dialog[open]')).toBeNull();

    const fallbackLoadIdx = server.writes.findIndex(
      (w) => w.method === 'POST' && w.path === '/api/v1/datasets/branch-fallback-ds/catalog/load',
    );
    expect(fallbackLoadIdx).toBeGreaterThanOrEqual(0);
    expect(server.writeHeaders[fallbackLoadIdx].get('If-Match')).toBe(
      'W/"branch-fallback-ds-id:0:ttl"',
    );

    const fallbackTask = server.tasks.find((t) => t.dataset === 'branch-fallback-ds')!;
    server.datasetHeads['branch-fallback-ds'] = 2;
    await expect(
      retryOf({ ...fallbackTask, state: 'failed', cancellable: false })!(),
    ).rejects.toThrow('precondition failed');
    const fallbackRetryIdx = server.writes.findLastIndex(
      (w) => w.method === 'POST' && w.path === '/api/v1/datasets/branch-fallback-ds/catalog/load',
    );
    expect(fallbackRetryIdx).toBeGreaterThan(fallbackLoadIdx);
    expect(server.writeHeaders[fallbackRetryIdx].get('If-Match')).toBe(
      'W/"branch-fallback-ds-id:0:ttl"',
    );
  } finally {
    await close();
  }
});

test('harvest install matches server rdfFormat when mediaType is application/octet-stream with .ttl.br and .ttl.lz4 URLs', async () => {
  const close = await mountSources('http://localhost/ui/sources?view=registries', (s) => {
    s.harvestCandidates = [
      makeCandidate(1, {
        distributions: [
          {
            url: 'https://example.org/data/ont-01.ttl.br',
            mediaType: 'application/octet-stream',
            byteSize: 2048,
            sha256: digest('1'),
          },
          {
            url: 'https://example.org/data/ont-01-extra.ttl.lz4',
            mediaType: 'application/octet-stream',
            byteSize: 1024,
            sha256: digest('2'),
          },
        ],
      }),
    ];
  });
  try {
    const form = document.querySelector<HTMLFormElement>(
      'form[aria-label="Search external registry"]',
    )!;
    submitForm(form);
    await settle(server);

    button('Install…').click();
    flushSync();
    const dlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    choose([...dlg.querySelectorAll<HTMLSelectElement>('select')].at(-1), 1); // wiki
    flushSync();
    button('Preview plan', dlg).click();
    await settle(server);
    expect(dlg.querySelector('[data-testid="harvest-dry-run"]')).not.toBeNull();

    button('Register & install', dlg).click();
    await settle(server);
    expect(document.querySelector('dialog[open]')).toBeNull();
    expect(server.writes.map((w) => `${w.method} ${w.path}`)).toContain(
      'POST /api/v1/datasets/wiki/catalog/load',
    );
  } finally {
    await close();
  }
});

test('install into a newly created dataset rejects an already-advanced head on both creation-response and branches-fallback paths before first dispatch', async () => {
  const close = await mountSources('http://localhost/ui/sources?view=registries');
  try {
    const form = document.querySelector<HTMLFormElement>(
      'form[aria-label="Search external registry"]',
    )!;
    const queryInput = form.querySelector<HTMLInputElement>('input[type="search"]')!;

    // 1) Creation-response path: createDataset returns { id, head: 1 } (already modified after publication)
    server.omitCreatedDatasetHead = false;
    server.datasetHeads['raced-create-ds'] = 1;
    type(queryInput, 'obo-ont-01');
    submitForm(form);
    await settle(server);
    button('Install…').click();
    flushSync();
    let dlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    [...dlg.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')][0].click();
    flushSync();
    const firstNameInput = [...dlg.querySelectorAll<HTMLLabelElement>('label')]
      .find((l) => l.textContent?.includes('New dataset name'))
      ?.querySelector<HTMLInputElement>('input');
    type(firstNameInput, 'raced-create-ds');
    flushSync();

    button('Preview plan', dlg).click();
    await settle(server);
    expect(dlg.querySelector('[data-testid="harvest-dry-run"]')).not.toBeNull();

    const plansBeforeFirst = server.planCalls;
    button('Create & install', dlg).click();
    await settle(server);

    // Dataset was created, but branches/planLoad/loadRecipe were NOT dispatched; partial success reported & fresh preview required
    expect(document.querySelector('dialog[open]')).toBe(dlg);
    expect(dlg.querySelector('[data-testid="harvest-dry-run"]')).toBeNull();
    expect(server.writes.map((w) => `${w.method} ${w.path}`)).toContain('POST /api/v1/datasets');
    expect(server.branchQueries).not.toContain('raced-create-ds');
    expect(server.planCalls).toBe(plansBeforeFirst);
    expect(server.writes.map((w) => `${w.method} ${w.path}`)).not.toContain(
      'POST /api/v1/datasets/raced-create-ds/catalog/load',
    );
    expect(server.tasks.some((t) => t.dataset === 'raced-create-ds')).toBe(false);
    expect(dlg.textContent).toContain('Partially completed');
    expect(dlg.textContent).toContain('created dataset raced-create-ds');
    expect(dlg.textContent).toContain('modified concurrently after creation');
    expect(dlg.textContent).toContain('revision 1');
    expect(dlg.textContent).toContain('Run a fresh preview before retrying');
    expect(button('Preview plan', dlg)).toBeTruthy();

    button('Cancel', dlg).click();
    flushSync();

    // 2) Branches fallback path: createDataset omits head, and branches returns main.head === 1
    server.omitCreatedDatasetHead = true;
    server.datasetHeads['raced-branches-ds'] = 1;
    type(queryInput, 'obo-ont-02');
    submitForm(form);
    await settle(server);
    button('Install…').click();
    flushSync();
    dlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    [...dlg.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')][0].click();
    flushSync();
    const secondNameInput = [...dlg.querySelectorAll<HTMLLabelElement>('label')]
      .find((l) => l.textContent?.includes('New dataset name'))
      ?.querySelector<HTMLInputElement>('input');
    type(secondNameInput, 'raced-branches-ds');
    flushSync();

    button('Preview plan', dlg).click();
    await settle(server);
    expect(dlg.querySelector('[data-testid="harvest-dry-run"]')).not.toBeNull();

    const plansBeforeSecond = server.planCalls;
    button('Create & install', dlg).click();
    await settle(server);

    // Branches fallback detected main.head === 1 and aborted before planLoad/loadRecipe
    expect(document.querySelector('dialog[open]')).toBe(dlg);
    expect(dlg.querySelector('[data-testid="harvest-dry-run"]')).toBeNull();
    expect(server.branchQueries).toContain('raced-branches-ds');
    expect(server.planCalls).toBe(plansBeforeSecond);
    expect(server.writes.map((w) => `${w.method} ${w.path}`)).not.toContain(
      'POST /api/v1/datasets/raced-branches-ds/catalog/load',
    );
    expect(server.tasks.some((t) => t.dataset === 'raced-branches-ds')).toBe(false);
    expect(dlg.textContent).toContain('Partially completed');
    expect(dlg.textContent).toContain('created dataset raced-branches-ds');
    expect(dlg.textContent).toContain('modified concurrently after creation');
    expect(dlg.textContent).toContain('revision 1');
    expect(dlg.textContent).toContain('Run a fresh preview before retrying');
    expect(button('Preview plan', dlg)).toBeTruthy();
  } finally {
    await close();
  }
});

test('an offline server offers the bundled vocabularies only', async () => {
  const close = await mountSources('http://localhost/ui/sources?view=registries', (s) => {
    s.offline = true;
  });
  try {
    const select = document.querySelector<HTMLSelectElement>(
      'form[aria-label="Search external registry"] select',
    )!;
    expect([...select.options].map((o) => o.value)).toEqual(['core']);
    expect(document.querySelector('.panel-head .badge.warn')?.textContent).toBe('offline');
  } finally {
    await close();
  }
});

test('an unpinned candidate shows no size, and its size and checksum are fetched on request only', async () => {
  const url = 'https://portal.example/files/wine.owl';
  const close = await mountSources('http://localhost/ui/sources?view=registries', (s) => {
    s.harvestCandidates = [
      makeCandidate(1, {
        id: 'https://portal.example/group/wine/2.0',
        title: 'Wine',
        version: '2.0',
        distributions: [{ url }],
      }),
    ];
  });
  try {
    const form = document.querySelector<HTMLFormElement>(
      'form[aria-label="Search external registry"]',
    )!;
    submitForm(form);
    await settle(server);
    expect(document.body.textContent).toContain('Wine');
    expect(document.body.textContent?.toLowerCase()).not.toContain('size unknown');

    button('Fetch…').click();
    await settle(server);
    const dlg = document.querySelector<HTMLDialogElement>('dialog[open]')!;
    // nothing was asked of the origin for opening the dialog
    expect(server.probeRequests).toEqual([]);
    expect(server.writes.filter((w) => w.path.endsWith('/pin'))).toEqual([]);
    expect(dlg.querySelector<HTMLInputElement>('input.mono')!.value).toBe('group-wine');
    expect(button('Preview plan', dlg).disabled).toBe(true);

    button('Check size', dlg).click();
    await settle(server);
    expect(server.probeRequests).toEqual([[url]]);
    expect(dlg.textContent).toContain('about 5');

    button('Fetch & pin checksum', dlg).click();
    await settle(server);
    const writes = server.writes.filter((w) => w.path.startsWith('/api/v1/server/catalog/res'));
    expect(writes.map((w) => w.path)).toEqual([
      '/api/v1/server/catalog/resources',
      '/api/v1/server/catalog/resources/group-wine/versions/2.0/pin',
    ]);
    // the version is registered without the size that the origin claimed
    expect(writes[0].body).toMatchObject({
      id: 'group-wine',
      versions: [{ version: '2.0', distributions: [{ url }] }],
    });
    expect(JSON.stringify(writes[0].body)).not.toContain('byteSize');
    expect(dlg.textContent).toContain('Downloading to compute the checksum.');
    expect(button('Preview plan', dlg).disabled).toBe(true);

    server.finishPin(digest('c'));
    await vi.advanceTimersByTimeAsync(2_000);
    await settle(server);
    expect(dlg.textContent).not.toContain('Fetch & pin checksum');
    button('Preview plan', dlg).click();
    await settle(server);
    expect(dlg.querySelector('[data-testid="harvest-dry-run"]')).not.toBeNull();
    button('Start fetch', dlg).click();
    await settle(server);
    expect(server.writes.at(-1)?.path).toBe(
      '/api/v1/server/catalog/resources/group-wine/versions/2.0/fetch',
    );
  } finally {
    await close();
  }
});

test('fetch and pin says that it registers at once, and a failed download can be pinned again', async () => {
  const url = 'https://portal.example/files/wine.owl';
  const close = await mountSources('http://localhost/ui/sources?view=registries', (s) => {
    s.harvestCandidates = [
      makeCandidate(1, { id: 'wine', title: 'Wine', version: '2.0', distributions: [{ url }] }),
      makeCandidate(2, { id: 'beer', title: 'Beer' }),
    ];
  });
  try {
    const form = document.querySelector<HTMLFormElement>(
      'form[aria-label="Search external registry"]',
    )!;
    submitForm(form);
    await settle(server);
    const open = (n: number) => {
      [...document.querySelectorAll<HTMLButtonElement>('.candidate button')]
        .filter((b) => b.textContent?.includes('Fetch…'))
        [n].click();
      flushSync();
      return document.querySelector<HTMLDialogElement>('dialog[open]')!;
    };
    const text = (el: Element) => (el.textContent ?? '').replace(/\s+/g, ' ');

    // an entry with checksums keeps the promise of a preview before any change
    let dlg = open(1);
    expect(text(dlg)).toContain('before any resource is registered or loaded');
    button('Cancel', dlg).click();
    await settle(server);

    dlg = open(0);
    expect(text(dlg)).not.toContain('before any resource is registered or loaded');
    expect(text(dlg)).toContain('registers the version immediately');
    expect(text(dlg)).toContain('the version stays registered without a checksum');

    button('Fetch & pin checksum', dlg).click();
    await settle(server);
    expect(server.catalogResources.some((r) => r.id === 'wine')).toBe(true);
    server.failPin('the origin answered HTTP 503');
    await vi.advanceTimersByTimeAsync(2_000);
    await settle(server);

    // the version is in the catalog, without a checksum, and the dialog says so
    const failure = dlg.querySelector('[data-testid="pin-failure"]')!;
    expect(failure.getAttribute('role')).toBe('alert');
    expect(text(failure)).toContain('the origin answered HTTP 503');
    expect(text(failure)).toContain(
      'wine version 2.0 is registered in the catalog without a checksum',
    );
    expect(button('Preview plan', dlg).disabled).toBe(true);
    const files = server.catalogResources.find((r) => r.id === 'wine')!.versions[0].distributions!;
    expect(files[0].sha256).toBeUndefined();

    // a second attempt pins the registered version and registers nothing
    button('Fetch & pin checksum', dlg).click();
    await settle(server);
    const writes = server.writes.filter((w) => w.path.startsWith('/api/v1/server/catalog/res'));
    expect(writes.map((w) => w.path)).toEqual([
      '/api/v1/server/catalog/resources',
      '/api/v1/server/catalog/resources/wine/versions/2.0/pin',
      '/api/v1/server/catalog/resources/wine/versions/2.0/pin',
    ]);
    expect(dlg.querySelector('[data-testid="pin-failure"]')).toBeNull();
    server.finishPin(digest('c'));
    await vi.advanceTimersByTimeAsync(2_000);
    await settle(server);
    expect(button('Preview plan', dlg).disabled).toBe(false);
  } finally {
    await close();
  }
});

test('a registry entry with more files than a version takes cannot be fetched or installed', async () => {
  const files = (n: number) =>
    Array.from({ length: n }, (_, i) => ({
      url: `https://portal.example/part-${i}.nt`,
      sha256: digest('a'),
    }));
  const close = await mountSources('http://localhost/ui/sources?view=registries', (s) => {
    s.harvestCandidates = [
      makeCandidate(1, { id: 'whole', title: 'Whole', distributions: files(256) }),
      makeCandidate(2, { id: 'large', title: 'Large', distributions: [], omittedFiles: 257 }),
    ];
  });
  try {
    submitForm(
      document.querySelector<HTMLFormElement>('form[aria-label="Search external registry"]')!,
    );
    await settle(server);
    const [whole, large] = [...document.querySelectorAll<HTMLElement>('.candidate')];
    const actions = (row: HTMLElement) => [
      ...row.querySelectorAll<HTMLButtonElement>('.candidate-actions button'),
    ];
    expect(whole.textContent).toContain('256 distributions');
    expect(actions(whole).map((b) => b.disabled)).toEqual([false, false]);

    expect(large.querySelector('[data-testid="too-many-files"]')!.textContent).toContain(
      'lists 257 files, more than the 256',
    );
    expect(actions(large).map((b) => b.disabled)).toEqual([true, true]);
    for (const b of actions(large)) expect(b.title).toContain('257 files');
  } finally {
    await close();
  }
});
