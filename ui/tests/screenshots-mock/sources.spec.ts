// Paired dark and light screenshots of the C30 resource catalog (Sources pages, dataset
// Sources tab, provenance manifest, and withdrawal explorer) against the mock server with
// stateful stand-in routes matching the C30 API shapes.

import { expect, test, type Page } from '@playwright/test';
import { shoot, type ShotTheme } from '../shoot';
import { WRITER, list } from '../../src/lib/sources-fixture';
import type {
  Resource,
  ResourceUsage,
  SourceSchedule,
  SourceTask,
} from '../../src/lib/sources-api';

test.describe.configure({ mode: 'serial' });

const ID = '12345678-0000-4000-a000-000000000001';
const GO_GRAPH = 'https://example.org/graphs/go';
const PROV_GRAPH = 'https://example.org/graphs/prov-o';
const RO_GRAPH = 'https://example.org/graphs/ro';
const NOTES_EX = 'http://example.org/';
const APPLY = 'application/vnd.sparkles.update-apply+json';

const hex = (seed: string) => seed.repeat(64).slice(0, 64);
const FIXED_NOW = '2026-12-27T18:00:00Z';
const ORG_MODIFIED = '2026-12-27T17:45:00Z';
const byAna = { at: '2026-12-20T14:30:00Z', by: 'user:ana' };
const byCi = { at: '2026-12-26T08:15:00Z', by: 'service:catalog-bot' };

const RESOURCES: Resource[] = [
  {
    id: 'obo-go',
    kind: 'vocabulary',
    title: 'Gene Ontology',
    description:
      'Structured vocabulary describing biological processes, molecular functions and cellular components.',
    homepage: 'https://geneontology.org/',
    license: 'CC-BY-4.0',
    licenseUrl: 'https://creativecommons.org/licenses/by/4.0/',
    licenseClass: 'attribution',
    attribution: 'Gene Ontology Consortium (doi:10.1093/genetics/iyad031)',
    ownership: 'owned',
    namespaces: [
      { prefix: 'go', iri: 'http://purl.obolibrary.org/obo/GO_' },
      { prefix: 'obo', iri: 'http://purl.obolibrary.org/obo/' },
    ],
    created: { at: '2026-04-12T09:00:00Z', by: 'user:ana' },
    modified: byAna,
    versions: [
      {
        version: '2026-04-12',
        issued: '2026-04-12',
        added: { at: '2026-04-12T09:00:00Z', by: 'user:ana' },
        retired: { at: '2026-11-16T10:00:00Z', by: 'user:ana' },
        distributions: [
          {
            url: 'https://release.geneontology.org/2026-04-12/ontology/go-basic.obo',
            mediaType: 'text/obo',
            sha256: hex('4a2b'),
            byteSize: 31_457_280,
          },
        ],
      },
      {
        version: '2026-09-01',
        issued: '2026-09-01',
        added: { at: '2026-09-02T11:20:00Z', by: 'user:ana' },
        distributions: [
          {
            url: 'https://release.geneontology.org/2026-09-01/ontology/go.owl',
            mediaType: 'application/rdf+xml',
            sha256: hex('9c3f'),
            byteSize: 142_606_336,
          },
        ],
        imports: [
          { resource: 'obo-ro', version: '2026-10-01' },
          { resource: 'obo-bfo', version: '2026-05-02' },
        ],
      },
      {
        version: '2026-11-15',
        issued: '2026-11-15',
        notes:
          'November 2026 release verified against OBO Foundry checksums and pinned for production mirrors.',
        added: byAna,
        distributions: [
          {
            url: 'https://release.geneontology.org/2026-11-15/ontology/go.owl',
            mediaType: 'application/rdf+xml',
            sha256: hex('1a8e'),
            byteSize: 148_897_792,
          },
          {
            url: 'https://release.geneontology.org/2026-11-15/ontology/go-basic.obo',
            mediaType: 'text/obo',
            sha256: hex('7d4c'),
            byteSize: 33_554_432,
          },
        ],
        imports: [
          { resource: 'obo-ro', version: '2026-10-01' },
          { resource: 'obo-bfo', version: '2026-05-02' },
        ],
      },
    ],
    access: { tier: 'read-write', actions: [...WRITER] },
  },
  {
    id: 'obo-ro',
    kind: 'vocabulary',
    title: 'Relation Ontology',
    description: 'Standardized relationships for OBO Foundry ontologies.',
    homepage: 'https://oborel.github.io/',
    license: 'CC0-1.0',
    licenseClass: 'open',
    ownership: 'owned',
    namespaces: [{ prefix: 'ro', iri: 'http://purl.obolibrary.org/obo/RO_' }],
    created: { at: '2026-05-02T10:00:00Z', by: 'user:ana' },
    modified: byAna,
    versions: [
      {
        version: '2026-10-01',
        issued: '2026-10-01',
        added: byAna,
        distributions: [
          {
            url: 'https://purl.obolibrary.org/obo/ro/releases/2026-10-01/ro.owl',
            mediaType: 'application/rdf+xml',
            sha256: hex('5e2d'),
            byteSize: 12_582_912,
          },
        ],
      },
    ],
    access: { tier: 'read-write', actions: [...WRITER] },
  },
  {
    id: 'obo-bfo',
    kind: 'vocabulary',
    title: 'Basic Formal Ontology',
    description: 'Upper-level ontology providing foundational classes for scientific domains.',
    license: 'CC-BY-4.0',
    licenseClass: 'attribution',
    ownership: 'owned',
    namespaces: [{ prefix: 'bfo', iri: 'http://purl.obolibrary.org/obo/BFO_' }],
    created: { at: '2026-05-02T10:00:00Z', by: 'user:ana' },
    modified: byAna,
    versions: [
      {
        version: '2026-05-02',
        issued: '2026-05-02',
        added: byAna,
        distributions: [
          {
            url: 'https://purl.obolibrary.org/obo/bfo/2020/bfo.owl',
            mediaType: 'application/rdf+xml',
            sha256: hex('3b9f'),
            byteSize: 2_621_440,
          },
        ],
      },
    ],
    access: { tier: 'read-write', actions: [...WRITER] },
  },
  {
    id: 'w3c-prov',
    kind: 'vocabulary',
    title: 'PROV-O Ontology',
    description: 'W3C Recommendation defining the core provenance ontology.',
    license: 'W3C-Software',
    licenseClass: 'attribution',
    ownership: 'owned',
    namespaces: [{ prefix: 'prov', iri: 'http://www.w3.org/ns/prov#' }],
    created: { at: '2026-01-10T12:00:00Z', by: 'user:ana' },
    modified: byCi,
    versions: [
      {
        version: '2013-04-30',
        issued: '2013-04-30',
        added: { at: '2026-01-10T12:00:00Z', by: 'user:ana' },
        distributions: [
          {
            url: 'https://www.w3.org/ns/prov-o.ttl',
            mediaType: 'text/turtle',
            sha256: hex('8a11'),
            byteSize: 1_572_864,
          },
        ],
      },
    ],
    access: { tier: 'read-write', actions: [...WRITER] },
  },
  {
    id: 'clinical-trials-eu',
    kind: 'dataset',
    title: 'EU Clinical Trials Extract',
    description: 'Curated quarterly snapshot requiring acceptance of research data terms.',
    license: 'EU-CT-Research-2026',
    licenseClass: 'restricted',
    ownership: 'owned',
    created: { at: '2026-10-05T16:00:00Z', by: 'user:ops' },
    modified: { at: '2026-10-05T16:00:00Z', by: 'user:ops' },
    versions: [
      {
        version: '2026-Q4',
        issued: '2026-10-01',
        added: { at: '2026-10-05T16:00:00Z', by: 'user:ops' },
        distributions: [
          {
            url: 'https://trials.example.eu/releases/2026-Q4/studies.nq.gz',
            mediaType: 'application/n-quads',
            sha256: hex('f04e'),
            byteSize: 268_435_456,
          },
        ],
      },
    ],
    access: { tier: 'read-only', actions: [] },
  },
];

const USAGES: Record<string, ResourceUsage> = {
  'obo-go': {
    resource: 'obo-go',
    versions: [
      {
        version: '2026-04-12',
        files: [
          {
            url: 'https://release.geneontology.org/2026-04-12/ontology/go-basic.obo',
            sha256: hex('4a2b'),
            logicalBytes: 31_457_280,
            storedBytes: null,
            pinned: false,
          },
        ],
      },
      {
        version: '2026-09-01',
        files: [
          {
            url: 'https://release.geneontology.org/2026-09-01/ontology/go.owl',
            sha256: hex('9c3f'),
            logicalBytes: 142_606_336,
            storedBytes: 19_922_944,
            pinned: false,
          },
        ],
      },
      {
        version: '2026-11-15',
        files: [
          {
            url: 'https://release.geneontology.org/2026-11-15/ontology/go.owl',
            sha256: hex('1a8e'),
            logicalBytes: 148_897_792,
            storedBytes: 21_495_808,
            pinned: true,
          },
          {
            url: 'https://release.geneontology.org/2026-11-15/ontology/go-basic.obo',
            sha256: hex('7d4c'),
            logicalBytes: 33_554_432,
            storedBytes: 5_242_880,
            pinned: true,
          },
        ],
      },
    ],
    bindings: [
      {
        dataset: 'org',
        graph: GO_GRAPH,
        version: '2026-11-15',
        commit: 7,
        mirror: false,
        logicalBytes: 148_897_792,
        sha256: hex('1a8e'),
      },
      {
        dataset: 'bio-prod',
        graph: 'https://example.org/ontology/go',
        version: '2026-11-15',
        commit: 19,
        mirror: true,
        logicalBytes: 148_897_792,
        sha256: hex('1a8e'),
      },
      {
        dataset: 'bio-staging',
        graph: 'https://example.org/ontology/go',
        version: '2026-09-01',
        commit: 11,
        mirror: true,
        logicalBytes: 142_606_336,
        sha256: hex('9c3f'),
      },
    ],
    complete: true,
    logicalBytes: 440_401_920,
    storedBytes: 46_661_632,
  },
  'obo-ro': {
    resource: 'obo-ro',
    versions: [
      {
        version: '2026-10-01',
        files: [
          {
            url: 'https://purl.obolibrary.org/obo/ro/releases/2026-10-01/ro.owl',
            sha256: hex('5e2d'),
            logicalBytes: 12_582_912,
            storedBytes: 2_359_296,
            pinned: true,
          },
        ],
      },
    ],
    bindings: [
      {
        dataset: 'org',
        graph: RO_GRAPH,
        version: '2026-10-01',
        commit: 7,
        mirror: false,
        logicalBytes: 12_582_912,
        sha256: hex('5e2d'),
      },
      {
        dataset: 'bio-prod',
        graph: 'https://example.org/ontology/ro',
        version: '2026-10-01',
        commit: 19,
        mirror: true,
        logicalBytes: 12_582_912,
        sha256: hex('5e2d'),
      },
    ],
    complete: true,
    logicalBytes: 25_165_824,
    storedBytes: 2_359_296,
  },
  'obo-bfo': {
    resource: 'obo-bfo',
    versions: [
      {
        version: '2026-05-02',
        files: [
          {
            url: 'https://purl.obolibrary.org/obo/bfo/2020/bfo.owl',
            sha256: hex('3b9f'),
            logicalBytes: 2_621_440,
            storedBytes: 524_288,
            pinned: true,
          },
        ],
      },
    ],
    bindings: [
      {
        dataset: 'bio-prod',
        graph: 'https://example.org/ontology/bfo',
        version: '2026-05-02',
        commit: 19,
        mirror: true,
        logicalBytes: 2_621_440,
        sha256: hex('3b9f'),
      },
    ],
    complete: true,
    logicalBytes: 2_621_440,
    storedBytes: 524_288,
  },
  'w3c-prov': {
    resource: 'w3c-prov',
    versions: [
      {
        version: '2013-04-30',
        files: [
          {
            url: 'https://www.w3.org/ns/prov-o.ttl',
            sha256: hex('8a11'),
            logicalBytes: 1_572_864,
            storedBytes: 327_680,
            pinned: true,
          },
        ],
      },
    ],
    bindings: [
      {
        dataset: 'org',
        graph: PROV_GRAPH,
        version: '2013-04-30',
        commit: 5,
        mirror: true,
        logicalBytes: 1_572_864,
        sha256: hex('8a11'),
      },
    ],
    complete: true,
    logicalBytes: 1_572_864,
    storedBytes: 327_680,
  },
  'clinical-trials-eu': {
    resource: 'clinical-trials-eu',
    versions: [
      {
        version: '2026-Q4',
        files: [
          {
            url: 'https://trials.example.eu/releases/2026-Q4/studies.nq.gz',
            sha256: hex('f04e'),
            logicalBytes: 268_435_456,
            storedBytes: null,
            pinned: false,
          },
        ],
      },
    ],
    bindings: [],
    complete: true,
    logicalBytes: 0,
    storedBytes: 0,
  },
};

const TASKS: SourceTask[] = [
  {
    id: '204',
    kind: 'source-mirror',
    dataset: 'bio-prod',
    state: 'done',
    startedAt: '2026-12-27T11:42:00Z',
    cancellable: false,
    phase: 'done',
    detail: {
      progress: {
        phase: 'done',
        resource: 'obo-go',
        version: '2026-11-15',
        source: 1,
        sources: 1,
        receivedBytes: 148_897_792,
        totalBytes: 148_897_792,
        resumedFrom: null,
        reused: true,
      },
      result: { commit: 19, quads: 1_842_110 },
    },
  },
  {
    id: '203',
    kind: 'source-fetch',
    dataset: '',
    state: 'done',
    startedAt: '2026-12-27T10:15:00Z',
    cancellable: false,
    phase: 'done',
    detail: {
      progress: {
        phase: 'done',
        resource: 'obo-go',
        version: '2026-11-15',
        source: 2,
        sources: 2,
        receivedBytes: 182_452_224,
        totalBytes: 182_452_224,
        resumedFrom: 67_108_864,
        reused: false,
      },
    },
  },
];

const GO_SCHEDULE: SourceSchedule = {
  resource: 'obo-go',
  creator: 'user:ana',
  intervalSeconds: 86_400,
  promote: false,
  watch: {
    kind: 'obo-foundry',
    url: 'https://obofoundry.org/registry/ontologies.jsonld',
    entry: 'go',
  },
  lastCheck: {
    at: '2026-12-27T08:00:00Z',
    result: 'proposed',
    message: 'Upstream registry reports release 2026-12-15.',
  },
  nextCheck: '2026-12-28T08:00:00Z',
  proposal: {
    at: '2026-12-27T08:00:00Z',
    hops: {
      registry: ['https://obofoundry.org/registry/ontologies.jsonld'],
      artifact: ['https://release.geneontology.org/2026-12-15/ontology/go.owl'],
    },
    version: {
      version: '2026-12-15',
      distributions: [
        {
          url: 'https://release.geneontology.org/2026-12-15/ontology/go.owl',
          byteSize: 151_519_232,
          sha256: hex('c6f0'),
        },
      ],
    },
  },
  failures: 0,
  retryAt: null,
  fetchedToday: 182_452_224,
  dailyLimit: 2 * 1024 ** 3,
};

async function serveCatalog(page: Page, wantsTasks: () => boolean) {
  await page.route(
    (url) =>
      /^\/api\/v1\/(server\/catalog\/(resources|sources)|server\/tasks|datasets)(\/|$)/.test(
        url.pathname,
      ) || /^\/org(@[^/]+)?\/(sparql|update)$/.test(url.pathname),
    async (route) => {
      const request = route.request();
      const url = new URL(request.url());
      const path = decodeURIComponent(url.pathname);
      const body = request.postData() ?? '';

      if (path === '/api/v1/datasets' && request.method() === 'GET') {
        const real = await route.fetch();
        const data = (await real.json()) as {
          datasets: { name: string; head?: number; [k: string]: unknown }[];
        };
        return route.fulfill({
          json: {
            datasets: data.datasets.map((d) =>
              d.name === 'org' ? { ...d, head: 7, modified: ORG_MODIFIED } : d,
            ),
          },
        });
      }
      if (path === '/api/v1/server/catalog/resources') {
        return route.fulfill({ json: list(RESOURCES, ['*']) });
      }
      if (path === '/api/v1/server/catalog/sources') {
        return route.fulfill({
          json: {
            ...list(RESOURCES, ['*']),
            registries: ['obo-foundry', 'w3c-vocabularies'],
          },
        });
      }
      if (path === '/api/v1/server/catalog/sources/harvest' && request.method() === 'POST') {
        return route.fulfill({
          json: {
            candidates: [
              {
                id: 'obo-go',
                title: 'Gene Ontology',
                version: '2026-12-15',
                namespace: 'http://purl.obolibrary.org/obo/GO_',
                license: 'CC-BY-4.0',
                description:
                  'Structured vocabulary describing biological processes, molecular functions and cellular components.',
                distributions: [
                  {
                    url: 'https://release.geneontology.org/2026-12-15/ontology/go.owl',
                    mediaType: 'application/rdf+xml',
                    byteSize: 151_519_232,
                  },
                  {
                    url: 'https://release.geneontology.org/2026-12-15/ontology/go-basic.obo',
                    mediaType: 'text/obo',
                    byteSize: 33_980_416,
                  },
                ],
              },
              {
                id: 'obo-hp',
                title: 'Human Phenotype Ontology',
                version: '2026-11-20',
                namespace: 'http://purl.obolibrary.org/obo/HP_',
                license: 'HP-License',
                description:
                  'Standardized vocabulary of phenotypic abnormalities encountered in human disease.',
                distributions: [
                  {
                    url: 'https://purl.obolibrary.org/obo/hp/releases/2026-11-20/hp.owl',
                    mediaType: 'application/rdf+xml',
                    byteSize: 48_234_496,
                  },
                  {
                    url: 'https://purl.obolibrary.org/obo/hp/releases/2026-11-20/hp.obo',
                    mediaType: 'text/obo',
                    byteSize: 14_680_064,
                  },
                ],
              },
              {
                id: 'obo-chebi',
                title: 'Chemical Entities of Biological Interest',
                version: '2026-12-01',
                namespace: 'http://purl.obolibrary.org/obo/CHEBI_',
                license: 'CC-BY-4.0',
                description:
                  'Dictionary of molecular entities focused on small chemical compounds.',
                distributions: [
                  {
                    url: 'https://purl.obolibrary.org/obo/chebi/2026-12-01/chebi_lite.owl.gz',
                    mediaType: 'application/rdf+xml',
                    byteSize: 112_197_632,
                  },
                ],
              },
              {
                id: 'obo-so',
                title: 'Sequence Ontology',
                version: '2026-10-18',
                namespace: 'http://purl.obolibrary.org/obo/SO_',
                license: 'CC-BY-4.0',
                description:
                  'Definitions and relations used to describe features and attributes of biological sequences.',
                distributions: [
                  {
                    url: 'https://purl.obolibrary.org/obo/so/releases/2026-10-18/so.owl',
                    mediaType: 'application/rdf+xml',
                    byteSize: 6_815_744,
                  },
                  {
                    url: 'https://purl.obolibrary.org/obo/so/releases/2026-10-18/so.obo',
                    mediaType: 'text/obo',
                    byteSize: 2_359_296,
                  },
                ],
              },
            ],
            inputs: [],
          },
        });
      }
      if (path === '/api/v1/server/tasks') {
        return route.fulfill({ json: wantsTasks() ? TASKS : [] });
      }
      const at =
        /^\/api\/v1\/server\/catalog\/resources\/([^/]+)(?:\/versions\/([^/]+))?(?:\/([a-z]+))?$/.exec(
          path,
        );
      if (at) {
        const [, id, version, action] = at;
        const rec = RESOURCES.find((r) => r.id === id);
        if (!rec) return route.fulfill({ status: 404, json: { error: 'no such resource' } });
        if (action === 'usage') return route.fulfill({ json: USAGES[id] });
        if (action === 'schedule') return route.fulfill({ json: GO_SCHEDULE });
        if (action === 'license') {
          return route.fulfill({
            json: {
              resource: id,
              class: 'attribution',
              obligations: [
                {
                  resource: 'obo-go',
                  version: version ?? '2026-11-15',
                  license: 'CC-BY-4.0',
                  class: 'attribution',
                  attribution: 'Gene Ontology Consortium (doi:10.1093/genetics/iyad031)',
                },
                {
                  resource: 'obo-ro',
                  version: '2026-10-01',
                  license: 'CC0-1.0',
                  class: 'permissive',
                  attribution: null,
                },
                {
                  resource: 'obo-bfo',
                  version: '2026-05-02',
                  license: 'CC-BY-4.0',
                  class: 'attribution',
                  attribution: 'BFO 2020 Working Group',
                },
              ],
              policy: 'warn',
              verdict: 'allow',
              redistributable: true,
              warnings: [],
            },
          });
        }
        if (action === 'lock') {
          const v = rec.versions.find((x) => x.version === version);
          return route.fulfill({
            json: {
              format: 1,
              kind: 'import-lock',
              root: { pin: { resource: id, version: version ?? '' }, sha256: hex('1a8e') },
              imports: (v?.imports ?? []).map((pin) => ({ pin, sha256: hex('5e2d') })),
            },
          });
        }
        return route.fulfill({ json: rec, headers: { ETag: '"3"' } });
      }
      if (/^\/api\/v1\/datasets\/org\/catalog\/manifests\/\d+$/.test(path)) {
        return route.fulfill({
          json: {
            by: 'user:ana',
            reloadedFrom: null,
            plan: {
              files: [
                {
                  graph: GO_GRAPH,
                  source: { resource: 'obo-go', version: '2026-11-15' },
                  url: 'https://release.geneontology.org/2026-11-15/ontology/go.owl',
                  sha256: hex('1a8e'),
                },
                {
                  graph: RO_GRAPH,
                  source: { resource: 'obo-ro', version: '2026-10-01' },
                  url: 'https://purl.obolibrary.org/obo/ro/releases/2026-10-01/ro.owl',
                  sha256: hex('5e2d'),
                },
              ],
            },
          },
        });
      }
      if (path === '/api/v1/datasets/org/branches') {
        return route.fulfill({
          json: {
            dataset: 'org',
            datasetId: ID,
            branches: [{ name: 'main', id: ID, ordinal: 0, head: 7, from: null }],
          },
        });
      }
      if (path === '/api/v1/datasets/org/reasoning') {
        return route.fulfill({
          json: {
            profile: 'rdfs',
            inferred: 3,
            head: 7,
            commit: 7,
            stale: false,
            commitsSince: 0,
            auto: { enabled: false },
            warnings: [],
          },
        });
      }
      if (path === '/api/v1/datasets/org/stored-queries') {
        return route.fulfill({
          json: {
            queries: [
              {
                name: 'biological-processes',
                kind: 'SELECT',
                version: { version: 2, digest: 'sha256:v2', created: '2026-12-01T00:00:00Z' },
              },
            ],
          },
        });
      }
      if (path.endsWith('/claims/resolve')) {
        return route.fulfill({ status: 501, json: { error: 'Claims are not supported.' } });
      }
      if (path.endsWith('/sparql') && body.includes('?elsewhere')) {
        const uri = (value: string) => ({ type: 'uri', value });
        const lit = (value: string) => ({ type: 'literal', value });
        return route.fulfill({
          json: {
            queryType: 'SELECT',
            vars: ['s', 'p', 'o', 'elsewhere'],
            rows: [
              [
                uri('http://purl.obolibrary.org/obo/GO_0008150'),
                uri('http://www.w3.org/2000/01/rdf-schema#label'),
                lit('biological_process'),
                lit('false'),
              ],
              [
                uri('http://purl.obolibrary.org/obo/GO_0005575'),
                uri('http://www.w3.org/2000/01/rdf-schema#subClassOf'),
                uri('http://purl.obolibrary.org/obo/BFO_0000040'),
                lit('true'),
              ],
            ],
            meta: { totalRows: 2, status: 'complete' },
          },
        });
      }
      if (path.endsWith('/sparql') && body.includes('?d rdf:reifies')) {
        return route.fulfill({
          json: {
            queryType: 'SELECT',
            vars: ['g', 's', 'p', 'o'],
            rows: [],
            meta: { totalRows: 0, status: 'complete' },
          },
        });
      }
      if (path.endsWith('/sparql') && body.includes('urn:x-sparkles:inferred')) {
        const uri = (value: string) => ({ type: 'uri', value });
        return route.fulfill({
          json: {
            queryType: 'SELECT',
            vars: ['s', 'p', 'o'],
            rows: [
              [
                uri('http://purl.obolibrary.org/obo/GO_0008150'),
                uri('http://www.w3.org/1999/02/22-rdf-syntax-ns#type'),
                uri('http://www.w3.org/2002/07/owl#Class'),
              ],
            ],
            meta: { totalRows: 1, status: 'complete' },
          },
        });
      }
      if (path.endsWith('/update')) {
        const uri = (value: string) => ({ type: 'uri', value });
        return route.fulfill({
          headers: {
            'Sparkles-Dataset-Id': ID,
            'Sparkles-Commit': '7',
            'Sparkles-Dry-Run': 'true',
            'Sparkles-Dry-Run-Outcome': 'commit',
            'Accept-Post': APPLY,
          },
          json: {
            dataset: 'org',
            datasetId: ID,
            head: 7,
            dryRun: true,
            committed: false,
            outcome: 'commit',
            wouldCommit: true,
            commit: { seq: 8, parent: 7, inserted: 0, deleted: 2 },
            changes: {
              limit: 200,
              total: 2,
              truncated: false,
              quads: [
                {
                  op: '-',
                  subject: '<http://purl.obolibrary.org/obo/GO_0008150>',
                  predicate: '<http://www.w3.org/2000/01/rdf-schema#label>',
                  object: '"biological_process"',
                  graph: `<${GO_GRAPH}>`,
                },
                {
                  op: '-',
                  subject: '<http://purl.obolibrary.org/obo/GO_0005575>',
                  predicate: '<http://www.w3.org/2000/01/rdf-schema#subClassOf>',
                  object: '<http://purl.obolibrary.org/obo/BFO_0000040>',
                  graph: `<${GO_GRAPH}>`,
                },
              ],
            },
            entailments: {
              removed: 1,
              sample: {
                added: [],
                removed: [
                  [
                    uri(`${NOTES_EX}CellCycleProcess`),
                    uri('http://www.w3.org/2000/01/rdf-schema#subClassOf'),
                    uri('http://purl.obolibrary.org/obo/GO_0008150'),
                  ],
                ],
              },
              newFindings: [],
              warnings: [],
            },
          },
        });
      }
      return route.fallback();
    },
  );
}

let showTasks = true;

test.beforeEach(async ({ page, colorScheme }) => {
  showTasks = true;
  await page.clock.setFixedTime(new Date(FIXED_NOW));
  const theme: ShotTheme = colorScheme === 'light' ? 'light' : 'dark';
  await page.addInitScript((t) => {
    localStorage.setItem('sparkles.theme', t);
    localStorage.setItem('sparkles.dataset', 'org');
  }, theme);
  await serveCatalog(page, () => showTasks);
});

test('sources-catalog', async ({ page, colorScheme }) => {
  const theme: ShotTheme = colorScheme === 'light' ? 'light' : 'dark';
  await page.goto('/ui/sources');
  await expect(page.getByRole('heading', { level: 1, name: 'Sources' })).toBeVisible({
    timeout: 30_000,
  });
  await expect(page.getByRole('link', { name: 'Gene Ontology' })).toBeVisible();
  await expect(page.getByText('terms not accepted')).toBeVisible();
  await expect(page.getByText('Saved by sharing and compression')).toBeVisible();
  await expect(page.getByText('Reading usage…')).toHaveCount(0);
  await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
  await shoot(page, 'sources-catalog', { theme });
});

test('sources-registries', async ({ page, colorScheme }) => {
  showTasks = false;
  const theme: ShotTheme = colorScheme === 'light' ? 'light' : 'dark';
  await page.goto('/ui/sources');
  await expect(page.getByRole('heading', { level: 1, name: 'Sources' })).toBeVisible({
    timeout: 30_000,
  });
  await page.getByRole('tab', { name: 'External registries' }).click();
  await expect(page.getByRole('button', { name: 'Search registry' })).toBeVisible();
  await page.getByRole('button', { name: 'Search registry' }).click();
  await expect(
    page.getByRole('heading', { name: /Preview results from obo-foundry/ }),
  ).toBeVisible();
  await expect(page.getByText('Human Phenotype Ontology')).toBeVisible();
  await expect(page.getByRole('button', { name: 'Install…' }).first()).toBeEnabled();
  await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
  await shoot(page, 'sources-registries', { theme });
});

test('sources-detail', async ({ page, colorScheme }) => {
  const theme: ShotTheme = colorScheme === 'light' ? 'light' : 'dark';
  await page.goto('/ui/sources/obo-go');
  await expect(page.getByRole('heading', { level: 1, name: 'Gene Ontology' })).toBeVisible({
    timeout: 30_000,
  });
  await expect(page.getByTestId('check-result')).toHaveText('New version proposed');
  await expect(page.getByTestId('proposal')).toContainText('2026-12-15');
  await expect(page.getByRole('region', { name: 'Mirrors' })).toContainText('behind 2026-11-15');
  await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
  await shoot(page, 'sources-detail', { theme });
});

test('sources-upstream', async ({ page, colorScheme }) => {
  const theme: ShotTheme = colorScheme === 'light' ? 'light' : 'dark';
  await page.goto('/ui/sources/obo-go');
  await expect(page.getByRole('heading', { level: 1, name: 'Gene Ontology' })).toBeVisible({
    timeout: 30_000,
  });
  await expect(page.getByTestId('proposal')).toContainText('2026-12-15');
  await expect(page.getByRole('region', { name: 'Mirrors' })).toContainText('behind 2026-11-15');
  await page.getByRole('region', { name: 'Upstream' }).scrollIntoViewIfNeeded();
  await page.locator('#upstream-title').evaluate((el) => {
    el.closest('section')?.scrollIntoView({ block: 'start' });
  });
  await page.mouse.wheel(0, -16);
  await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
  await shoot(page, 'sources-upstream', { theme });
});

test('sources-version', async ({ page, colorScheme }) => {
  showTasks = false;
  const theme: ShotTheme = colorScheme === 'light' ? 'light' : 'dark';
  await page.goto('/ui/sources/obo-go/versions/2026-11-15');
  await expect(page.getByRole('heading', { level: 1 })).toContainText('Gene Ontology 2026-11-15', {
    timeout: 30_000,
  });
  await expect(page.getByRole('button', { name: 'Install bundle…' })).toBeVisible();
  await expect(page.getByText('Gene Ontology Consortium')).toBeVisible();
  await expect(page.getByRole('region', { name: 'Built from' })).toContainText('obo-ro 2026-10-01');
  await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
  await shoot(page, 'sources-version', { theme });
});

test('dataset-sources', async ({ page, colorScheme }) => {
  showTasks = false;
  const theme: ShotTheme = colorScheme === 'light' ? 'light' : 'dark';
  await page.goto('/ui/datasets/org?tab=sources');
  await expect(page.getByRole('heading', { name: 'Graphs from sources' })).toBeVisible({
    timeout: 30_000,
  });
  await expect(page.getByText(GO_GRAPH)).toBeVisible();
  await page.getByRole('button', { name: 'Commit 7' }).first().click();
  await expect(page.getByRole('heading', { name: 'Load provenance' })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Reload graphs…' })).toBeVisible();
  await expect(page.getByText('Reading the usage of')).toHaveCount(0);
  await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
  await shoot(page, 'dataset-sources', { theme });
});

test('source-withdrawal', async ({ page, colorScheme }) => {
  showTasks = false;
  const theme: ShotTheme = colorScheme === 'light' ? 'light' : 'dark';
  await page.goto('/ui/datasets/org?tab=sources');
  await expect(page.getByRole('heading', { name: 'Graphs from sources' })).toBeVisible({
    timeout: 30_000,
  });
  await page.getByRole('button', { name: `Preview withdrawal of ${GO_GRAPH}` }).click();
  const explorer = page.getByTestId('withdrawal-explorer');
  await expect(explorer).toHaveAttribute('data-state', 'incomplete', { timeout: 30_000 });
  await expect(page.getByTestId('withdrawal-lost')).toContainText('biological_process');
  await expect(page.getByTestId('withdrawal-survives')).toContainText('BFO_0000040');
  await expect(page.getByTestId('withdrawal-unknown')).toContainText('biological-processes');
  await expect(page.locator('html')).toHaveAttribute('data-theme', theme);
  await shoot(page, 'source-withdrawal', { theme });
});
