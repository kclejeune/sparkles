import { describe, expect, it } from 'vitest';
import { ApiError } from './api';
import {
  allows,
  allowsVersion,
  browsableRegistries,
  canHarvestCatalog,
  candidateDefaultGraph,
  candidateDefaultKind,
  candidateOptionalMeta,
  candidateResourceId,
  candidateTotalBytes,
  candidateVersion,
  catalogLicenseSuggestions,
  catalogRegistrySuggestions,
  currentVersion,
  distributionFormatLabel,
  distributionsPinned,
  emptyVersion,
  graphProblem,
  graphsOf,
  isValidSha256,
  loadRecipeOf,
  lockResources,
  mayCreate,
  normalizeRdfFormat,
  pinnedBy,
  resourceCreate,
  resourceDraft,
  resourceUpdate,
  resumedText,
  scheduleDraft,
  scheduleInput,
  sizeUnknown,
  sourceError,
  storageFigures,
  taskOutcome,
  transferPercent,
  transferText,
  urlProblem,
  usageByDataset,
  versionInput,
  versionProblem,
} from './sources';
import type { SourceRegistry } from './sources-api';
import { digest, readOnly, resource, schedule, sourceTask, usage } from './sources-fixture';

const retired = { at: '2026-12-02T00:00:00Z', by: 'user:ana' };

describe('controls', () => {
  it('come from the actions of the record and never from its tier', () => {
    const r = resource('obo-go');
    expect(allows(r, 'edit')).toBe(true);
    expect(allows(readOnly(r), 'edit')).toBe(false);
    // a read-only server leaves the tier and removes the actions
    expect(allows({ ...r, access: { tier: 'read-write', actions: [] } }, 'edit')).toBe(false);
    expect(allows(undefined, 'edit')).toBe(false);
  });

  it('leave a retired version its removal only, and skip it as the current one', () => {
    const r = resource('obo-go');
    r.versions[1].retired = retired;
    const [old, last] = r.versions;
    for (const action of ['load', 'fetch', 'mirror', 'retire'] as const) {
      expect(allowsVersion(r, old, action)).toBe(true);
      expect(allowsVersion(r, last, action)).toBe(false);
    }
    expect(allowsVersion(r, last, 'remove-version')).toBe(true);
    expect(currentVersion(r)).toBe(old);
    old.retired = retired;
    expect(currentVersion(r)).toBeUndefined();
  });

  it.each([
    [['*'], 'any', true],
    [['obo-*'], 'obo-go', true],
    [['obo-*'], 'go', false],
    [['obo-go'], 'obo-go', true],
    [['obo-go'], 'obo-go-plus', false],
    [[], 'obo-go', false],
  ])('creation scopes %j cover %s: %s', (scopes, id, covered) => {
    expect(mayCreate(scopes, id)).toBe(covered);
  });
});

describe('forms', () => {
  it.each([
    ['https://example.org/a.nt', false, true],
    ['s3://bucket/a.nt', false, false],
    ['s3://bucket/a.nt', true, true],
    ['file:///srv/a.nt', false, false],
    ['https://user:secret@example.org/a.nt', true, false],
    ['ftp://example.org/a.nt', true, false],
    ['not a url', true, false],
  ])('%s with admin=%s may be registered: %s', (url, admin, ok) => {
    expect(urlProblem(url, admin) === null).toBe(ok);
  });

  it('refuses a version name that would change its address', () => {
    for (const version of ['', '.', '..', 'a/b', 'x'.repeat(65)])
      expect(versionProblem({ ...emptyVersion(), version }, true)).not.toBeNull();
    for (const version of ['2026-01-15', '1.0+a', '1.'])
      expect(versionProblem({ ...emptyVersion(), version }, true)).toBeNull();
  });

  it('sends only the filled fields of a version', () => {
    const draft = emptyVersion();
    draft.version = '3';
    expect(versionInput(draft)).toEqual({ version: '3' });
    draft.distributions[0] = {
      url: 'https://example.org/a.nt',
      sha256: 'AB'.repeat(32),
      mediaType: '',
      byteSize: '12',
    };
    expect(versionProblem(draft, false)).toBeNull();
    expect(versionInput(draft).distributions).toEqual([
      { url: 'https://example.org/a.nt', sha256: 'ab'.repeat(32), byteSize: 12 },
    ]);
    draft.distributions[0].sha256 = 'ab';
    expect(versionProblem(draft, false)).toContain('64');
  });

  it('keeps the members that the edit form does not show, and drops cleared ones', () => {
    const r = resource('wv', {
      kind: 'vocabulary',
      homepage: 'https://example.org/',
      namespaces: [{ prefix: 'wv', iri: 'https://example.org/wv#' }],
      graphs: [{ dataset: 'org', graph: 'https://example.org/wv' }],
    });
    const body = resourceUpdate(r, { ...resourceDraft(r), title: 'New', homepage: '' });
    expect(body).toMatchObject({ title: 'New', namespaces: r.namespaces, graphs: r.graphs });
    for (const key of ['homepage', 'versions', 'access', 'created', 'modified', 'acceptance'])
      expect(body).not.toHaveProperty(key);
  });

  it('registers a source with or without a first version', () => {
    const draft = { ...resourceDraft(), title: 'GO' };
    expect(resourceCreate('go', 'source', draft, null)).toEqual({
      id: 'go',
      kind: 'source',
      title: 'GO',
    });
    expect(
      resourceCreate('go', 'source', draft, { ...emptyVersion(), version: '1' }).versions,
    ).toEqual([{ version: '1' }]);
  });

  it('builds a recipe with one input for each graph', () => {
    const input = { resource: 'go', version: '1', graph: 'urn:g', files: '' };
    expect(loadRecipeOf([input, { ...input, files: '*.ttl' }])).toEqual({
      kind: 'recipe',
      format: 1,
      inputs: [
        { source: { resource: 'go', version: '1' }, graph: 'urn:g' },
        { source: { resource: 'go', version: '1' }, graph: 'urn:g', files: '*.ttl' },
      ],
    });
    expect(graphProblem('https://example.org/g')).toBeNull();
    for (const iri of ['', 'graph', 'https://example.org/a b', 'urn:x-sparkles:inferred'])
      expect(graphProblem(iri)).not.toBeNull();
  });

  it('round-trips a schedule', () => {
    for (const watch of [
      null,
      { url: 'https://example.org/a.nt' },
      { url: 'https://example.org/r.jsonld', kind: 'obo-foundry' as const, entry: 'go' },
    ]) {
      const s = schedule('go', { watch, promote: true });
      expect(scheduleInput(scheduleDraft(s))).toEqual({
        intervalSeconds: 86_400,
        promote: true,
        watch,
      });
    }
  });
});

describe('storage', () => {
  const go = resource('obo-go');
  const u = usage(go, [
    { dataset: 'a', graph: 'urn:g' },
    { dataset: 'b', graph: 'urn:g' },
  ]);

  it('counts logical bytes for each graph and stored bytes once for each digest', () => {
    expect(storageFigures([u])).toEqual({
      logical: 8192,
      stored: 1024,
      saved: 7168,
      unsized: 0,
      bindings: 2,
    });
  });

  it('counts a digest once when two resources serve it', () => {
    const twin = usage(resource('twin'), [{ dataset: 'a', graph: 'urn:h' }]);
    expect(storageFigures([u, twin])).toMatchObject({ logical: 12_288, stored: 1024 });
  });

  it('claims no saving for a file without a stored copy or a known size', () => {
    const absent = usage(go, [{ dataset: 'a', graph: 'urn:g', version: '2' }]);
    expect(storageFigures([absent])).toMatchObject({ logical: 4096, stored: 0, saved: 0 });
    const unsized = usage(go, [{ dataset: 'a', graph: 'urn:g' }]);
    unsized.bindings[0].logicalBytes = null;
    expect(storageFigures([unsized])).toMatchObject({ logical: 0, saved: 0, unsized: 1 });
  });

  it('lists each dataset with its own figures and graphs', () => {
    expect(usageByDataset([u])).toMatchObject([
      { dataset: 'a', resources: ['obo-go'], logical: 4096, stored: 1024 },
      { dataset: 'b', resources: ['obo-go'], logical: 4096, stored: 1024 },
    ]);
    expect(graphsOf([u], 'b')).toMatchObject([{ dataset: 'b', resource: 'obo-go' }]);
  });

  it('finds the records that pin a version', () => {
    const user = resource('mix', { kind: 'dataset' });
    user.versions[0].graphs = [{ graph: 'urn:g', sources: [{ resource: 'obo-go', version: '1' }] }];
    user.versions[1].imports = [{ resource: 'obo-go', version: '2' }];
    expect(pinnedBy([go, user], 'obo-go', '1')).toEqual([{ resource: 'mix', version: '1' }]);
    expect(pinnedBy([go, user], 'obo-go', '2')).toEqual([{ resource: 'mix', version: '2' }]);
  });
});

it('collects each resource of an import lock once', () => {
  const pin = (id: string, version: string) => ({
    pin: { resource: id, version },
    sha256: digest('1'),
  });
  expect(
    lockResources({
      format: 1,
      kind: 'import-lock',
      root: pin('a', '1'),
      imports: [pin('b', '1'), pin('c', '1'), pin('b', '1')],
    }),
  ).toEqual(['a', 'b', 'c']);
});

describe('tasks', () => {
  it('names the received bytes, the total when known, and the resumed offset', () => {
    const t = sourceTask({ progress: { resumedFrom: 512 } });
    expect(transferText(t)).toBe('1.0 KiB of 4.0 KiB received');
    expect(transferPercent(t)).toBe(25);
    expect(resumedText(t)).toBe('Resumed at 512 B');
    const open = sourceTask({ progress: { totalBytes: null } });
    expect(transferText(open)).toContain('total unknown');
    expect(transferPercent(open)).toBeNull();
    expect(resumedText(open)).toBeNull();
    expect(transferText(sourceTask({ progress: { reused: true } }))).toContain('already held');
    expect(transferText({ ...t, detail: undefined })).toBeNull();
  });

  it('says how a task ended', () => {
    expect(taskOutcome(sourceTask())).toBeNull();
    expect(taskOutcome(sourceTask({ state: 'cancelled' }))).toContain('without a commit');
    expect(
      taskOutcome(
        sourceTask({
          state: 'failed',
          error: { code: 'source-quota', error: 'no room', status: 507 },
        }),
      ),
    ).toBe('The source store is full. A server administrator can raise its limit. no room');
    expect(
      taskOutcome(sourceTask({ state: 'done', result: { receipt: { commit: { seq: 9 } } } })),
    ).toBe('Loaded in commit 9.');
    expect(
      taskOutcome(
        sourceTask({ kind: 'source-check', state: 'done', result: { result: 'proposed' } }),
      ),
    ).toBe('New version proposed.');
    expect(
      taskOutcome(
        sourceTask({ kind: 'source-mirror', state: 'done', result: { commit: 9, changed: false } }),
      ),
    ).toContain('already held');
  });
});

it.each([
  [new ApiError(403, 'forbidden'), 'Your access does not allow this. forbidden'],
  [new ApiError(408, 'timed out'), 'timed out'],
  [new ApiError(412, 'stale'), 'It changed since you opened it.'],
  [new ApiError(409, 'x', { code: 'version-retired' }), 'The version is retired'],
  [new ApiError(502, 'bad gateway'), 'bad gateway'],
  [new ApiError(503, 'unavailable'), 'unavailable'],
  [new ApiError(507, 'x', { code: 'source-quota' }), 'The source store is full.'],
  [new ApiError(507, 'x'), 'The server has no room for the files.'],
  [new ApiError(500, 'broken'), 'broken'],
])('explains %s', (e, text) => {
  expect(sourceError(e)).toContain(text);
});

describe('scoped registry error wording and digest checks', () => {
  it('scopes 408/502/503 external-registry wording strictly to registry requests', () => {
    for (const err of [
      new ApiError(408, 'timed out'),
      new ApiError(502, 'bad gateway'),
      new ApiError(503, 'unavailable'),
    ]) {
      expect(sourceError(err)).not.toContain('external registry');
    }
    expect(sourceError(new ApiError(408, 'timed out'), { registry: true })).toContain(
      'The external registry timed out. Try again.',
    );
    expect(sourceError(new ApiError(502, 'bad gateway'), { registry: true })).toContain(
      'The external registry could not be reached.',
    );
    expect(sourceError(new ApiError(503, 'unavailable'), { registry: true })).toContain(
      'The external registry could not be reached.',
    );
  });

  it('validates SHA-256 digests on distributions', () => {
    expect(isValidSha256(digest('a'))).toBe(true);
    expect(isValidSha256(digest('A'))).toBe(true);
    expect(isValidSha256('')).toBe(false);
    expect(isValidSha256(undefined)).toBe(false);
    expect(isValidSha256('abc')).toBe(false);
    expect(distributionsPinned([])).toBe(false);
    expect(distributionsPinned([{ sha256: digest('1') }])).toBe(true);
    expect(distributionsPinned([{ sha256: digest('1') }, {}])).toBe(false);
  });
});

describe('external registries and catalog search helpers', () => {
  it('offers the enabled registries, and only the bundled one while the server is offline', () => {
    const entry = (name: string, over: Partial<SourceRegistry>): SourceRegistry => ({
      name,
      title: name,
      kind: 'lov',
      enabled: true,
      builtin: true,
      offline: false,
      ...over,
    });
    const registries = [
      entry('core', { kind: 'bundled', offline: true }),
      entry('lov', {}),
      entry('zenodo', { kind: 'zenodo', enabled: false }),
    ];
    const names = (offline: boolean) =>
      browsableRegistries({ registries, offline }).map((r) => r.name);
    expect(names(false)).toEqual(['core', 'lov']);
    expect(names(true)).toEqual(['core']);
    expect(browsableRegistries(null)).toEqual([]);
  });

  it('suggests an ID and a version that the catalog accepts', () => {
    const id = (id: string, version: string | null = null) => candidateResourceId({ id, version });
    expect(id('obo-go')).toBe('obo-go');
    expect(id('https://databus.dbpedia.org/dbpedia/mappings/geo/2022.12.01', '2022.12.01')).toBe(
      'dbpedia-mappings-geo',
    );
    expect(id('doi:10.7910/DVN/ABC/42')).toBe('doi-10.7910-DVN-ABC-42');
    expect(id('owner/' + 'n'.repeat(90))).toHaveLength(64);
    expect(candidateVersion({ version: null })).toBe('latest');
    expect(candidateVersion({ version: 'v 1.0 (beta)' })).toBe('v-1.0-beta');
    expect(candidateVersion({ version: '2026-01-02' })).toBe('2026-01-02');
  });

  it('asks for the size of HTTP files without one', () => {
    expect(
      sizeUnknown([
        { url: 'https://a.example/a.ttl' },
        { url: 'https://a.example/b.ttl', byteSize: 0 },
        { url: 's3://bucket/c.ttl' },
      ]),
    ).toEqual(['https://a.example/a.ttl']);
  });

  it('detects whether the caller can harvest external registries', () => {
    const rw = resource('obo-go');
    const ro = readOnly(rw);
    expect(canHarvestCatalog({ admin: false, create: [] }, [ro])).toBe(false);
    expect(canHarvestCatalog(null, [])).toBe(false);
    expect(canHarvestCatalog({ admin: true, create: [] }, [ro])).toBe(true);
    expect(canHarvestCatalog({ admin: false, create: ['obo-*'] }, [ro])).toBe(true);
    expect(canHarvestCatalog({ admin: false, create: [] }, [rw])).toBe(true);
  });

  it('derives deduplicated registry and licence filter suggestions', () => {
    const a = resource('obo-go', { license: 'CC-BY-4.0' });
    const b = resource('s3_mesh', {
      license: 'CC0-1.0',
      versions: [{ ...a.versions[0], license: 'MIT' }],
    });
    const c = resource('plain', { license: undefined });
    expect(catalogRegistrySuggestions([a, b, c], ['obo-foundry'])).toEqual([
      'obo',
      'obo-foundry',
      's3',
    ]);
    expect(catalogLicenseSuggestions([a, b, c])).toEqual(['CC-BY-4.0', 'CC0-1.0', 'MIT']);
  });

  it('infers distribution format labels and candidate defaults', () => {
    expect(
      distributionFormatLabel({
        url: 'https://example.org/file',
        mediaType: 'application/rdf+xml',
      }),
    ).toBe('application/rdf+xml');
    expect(distributionFormatLabel({ url: 'https://purl.obolibrary.org/obo/go.owl' })).toBe('OWL');
    expect(distributionFormatLabel({ url: 'https://example.org/data.ttl.gz' })).toBe(
      'Turtle (.gz)',
    );
    expect(distributionFormatLabel({ url: 'https://example.org/data.nt.zst' })).toBe(
      'N-Triples (.zst)',
    );
    expect(distributionFormatLabel({ url: 'https://example.org/data.ttl.br' })).toBe(
      'Turtle (.br)',
    );
    expect(distributionFormatLabel({ url: 'https://example.org/data.ttl.lz4' })).toBe(
      'Turtle (.lz4)',
    );
    expect(distributionFormatLabel({ url: 'https://example.org/noext' })).toBe('Unknown format');
    expect(normalizeRdfFormat('Application/RDF+XML; charset=utf-8')).toBe('application/rdf+xml');
    expect(normalizeRdfFormat('text/rdf+n3')).toBe('text/turtle');
    expect(normalizeRdfFormat(undefined, 'https://purl.obolibrary.org/obo/go.owl.gz')).toBe(
      'application/rdf+xml',
    );
    expect(normalizeRdfFormat(undefined, 'https://example.org/data.ttl.zst')).toBe('text/turtle');
    expect(normalizeRdfFormat(undefined, 'https://example.org/data.ttl.br')).toBe('text/turtle');
    expect(normalizeRdfFormat(undefined, 'https://example.org/data.ttl.lz4')).toBe('text/turtle');
    expect(normalizeRdfFormat('application/octet-stream', 'https://example.org/data.ttl.br')).toBe(
      'text/turtle',
    );
    expect(
      normalizeRdfFormat(
        'application/octet-stream; charset=binary',
        'https://example.org/data.ttl.lz4',
      ),
    ).toBe('text/turtle');
    expect(
      normalizeRdfFormat('application/octet-stream', 'https://example.org/data.OWL.BR?dl=1'),
    ).toBe('application/rdf+xml');
    expect(normalizeRdfFormat('application/octet-stream', 'https://example.org/data.bin')).toBe(
      'application/octet-stream',
    );
    expect(normalizeRdfFormat('text/turtle', 'https://purl.obolibrary.org/obo/go.owl')).toBe(
      'text/turtle',
    );

    const onto = {
      id: 'go',
      title: 'Gene Ontology',
      version: '2026-01-01',
      namespace: 'http://purl.obolibrary.org/obo/GO_',
      distributions: [
        { url: 'https://purl.obolibrary.org/obo/go.owl', byteSize: 2048 },
        { url: 'https://purl.obolibrary.org/obo/go.obo' },
      ],
    };
    expect(candidateTotalBytes(onto)).toEqual({ bytes: 2048, known: 1, total: 2 });
    expect(candidateDefaultKind(onto)).toBe('vocabulary');
    expect(candidateDefaultGraph(onto)).toBe('http://purl.obolibrary.org/obo/GO_');

    const rawSource = {
      id: 'wiki',
      title: 'Wiki',
      version: null,
      namespace: null,
      distributions: [{ url: 'https://example.org/wiki.nt' }],
    };
    expect(candidateDefaultKind(rawSource)).toBe('source');
    expect(candidateDefaultGraph(rawSource)).toBe('https://example.org/wiki.nt');
    expect(
      candidateOptionalMeta({
        ...rawSource,
        license: 'CC0-1.0',
        description: 'Open dump',
      } as typeof rawSource),
    ).toEqual({ license: 'CC0-1.0', description: 'Open dump' });
  });
});

it('builds fixtures with full digests', () => {
  expect(digest('1')).toHaveLength(64);
});
