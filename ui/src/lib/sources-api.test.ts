// Unit tests for the catalog search, registry discovery and harvest preview API client helpers.
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  harvest,
  harvestCatalogRegistry,
  listCatalogSources,
  listRegistries,
  pinVersion,
  probeSizes,
  searchCatalogResources,
} from './sources-api';
import { list, resource } from './sources-fixture';

afterEach(() => {
  vi.unstubAllGlobals();
});

function stubJson(body: unknown) {
  const calls: { url: string; init?: RequestInit }[] = [];
  vi.stubGlobal('fetch', async (url: string | URL, init?: RequestInit) => {
    const href = String(url);
    if (href.startsWith('/api/v1/auth/')) {
      return new Response(
        JSON.stringify(href.endsWith('/config') ? { enabled: false } : { authenticated: false }),
        { status: 200, headers: { 'Content-Type': 'application/json' } },
      );
    }
    calls.push({ url: href, init });
    return new Response(JSON.stringify(body), {
      status: 200,
      headers: { 'Content-Type': 'application/json' },
    });
  });
  return calls;
}

describe('searchCatalogResources', () => {
  it('omits empty params and encodes trimmed search, filter and paging parameters', async () => {
    const calls = stubJson(list([resource('obo-go')]));
    await searchCatalogResources();
    expect(calls[0].url).toBe('/api/v1/server/catalog/resources');

    await searchCatalogResources({
      q: '  gene ontology ',
      registry: ' obo ',
      license: ' CC-BY-4.0 ',
      limit: 20,
      offset: 40,
    });
    const parsed = new URL(calls[1].url, 'http://localhost');
    expect(parsed.pathname).toBe('/api/v1/server/catalog/resources');
    expect(parsed.searchParams.get('q')).toBe('gene ontology');
    expect(parsed.searchParams.get('registry')).toBe('obo');
    expect(parsed.searchParams.get('license')).toBe('CC-BY-4.0');
    expect(parsed.searchParams.get('limit')).toBe('20');
    expect(parsed.searchParams.get('offset')).toBe('40');
  });

  it('drops whitespace-only filters and clamps negative or fractional bounds', async () => {
    const calls = stubJson(list([]));
    await searchCatalogResources({
      q: '   ',
      registry: '',
      license: '  ',
      limit: -5,
      offset: 3.9,
    });
    const parsed = new URL(calls[0].url, 'http://localhost');
    expect(parsed.searchParams.has('q')).toBe(false);
    expect(parsed.searchParams.has('registry')).toBe(false);
    expect(parsed.searchParams.has('license')).toBe(false);
    expect(parsed.searchParams.get('limit')).toBe('0');
    expect(parsed.searchParams.get('offset')).toBe('3');
  });
});

describe('listCatalogSources', () => {
  it('requests configured external registry names when registries=true', async () => {
    const calls = stubJson({ ...list([]), registries: ['obo-foundry', 's3-mirror'] });
    const res = await listCatalogSources({ registries: true });
    expect(calls[0].url).toBe('/api/v1/server/catalog/sources?registries=true');
    expect(res.registries).toEqual(['obo-foundry', 's3-mirror']);

    await listCatalogSources();
    expect(calls[1].url).toBe('/api/v1/server/catalog/sources');
  });
});

it('reads the registries, asks for sizes and pins a version as a task', async () => {
  const calls = stubJson({});
  await listRegistries();
  await probeSizes(['https://a.example/a.ttl']);
  await pinVersion('obo go', '1+2');
  expect(calls.map((c) => [c.init?.method ?? 'GET', c.url])).toEqual([
    ['GET', '/api/v1/server/catalog/registries'],
    ['POST', '/api/v1/server/catalog/sources/probe'],
    ['POST', '/api/v1/server/catalog/resources/obo%20go/versions/1%2B2/pin?async=true'],
  ]);
  expect(calls[1].init?.body).toBe('{"urls":["https://a.example/a.ttl"]}');
  expect(() => pinVersion('a', '..')).toThrow();
});

describe('harvestCatalogRegistry and document harvest', () => {
  it('posts named registry preview payload with optional query and paging', async () => {
    const preview = {
      candidates: [
        {
          id: 'go',
          title: 'Gene Ontology',
          version: '2026-12-01',
          namespace: 'http://purl.obolibrary.org/obo/GO_',
          distributions: [{ url: 'https://purl.obolibrary.org/obo/go.owl', byteSize: 1024 }],
        },
      ],
      inputs: [],
    };
    const calls = stubJson(preview);
    const beforeSend = vi.fn();
    const ac = new AbortController();

    const res = await harvestCatalogRegistry(
      { registry: 'obo-foundry', query: '  gene ', limit: 20, offset: 0 },
      beforeSend,
      { signal: ac.signal },
    );

    expect(res.candidates).toHaveLength(1);
    expect(beforeSend).toHaveBeenCalledTimes(1);
    expect(calls[0].url).toBe('/api/v1/server/catalog/sources/harvest');
    expect(calls[0].init?.method).toBe('POST');
    expect(calls[0].init?.signal).toBe(ac.signal);
    expect(JSON.parse(String(calls[0].init?.body))).toEqual({
      registry: 'obo-foundry',
      query: 'gene',
      limit: 20,
      offset: 0,
    });
  });

  it('omits blank query for registry harvest and supports filter on document harvest', async () => {
    const calls = stubJson({ candidates: [], inputs: [] });
    await harvestCatalogRegistry({ registry: 'obo-foundry', query: '   ' });
    expect(JSON.parse(String(calls[0].init?.body))).toEqual({ registry: 'obo-foundry' });

    await harvest('dcat', '@prefix dcat: <http://www.w3.org/ns/dcat#> .', undefined, {
      query: 'cc0',
      limit: 10,
      offset: 5,
    });
    expect(JSON.parse(String(calls[1].init?.body))).toEqual({
      kind: 'dcat',
      document: '@prefix dcat: <http://www.w3.org/ns/dcat#> .',
      query: 'cc0',
      limit: 10,
      offset: 5,
    });
  });
});
