import { afterEach, describe, expect, it, vi } from 'vitest';
import * as api from '$lib/api';
import { structuredAxiom } from '$lib/browse/structured';
import { refactor, refactorBody } from './review';
import { selectionPath, withSelection } from './path';
import { conceptSearch, incoming, PagedConceptTree } from './thesaurus';
import { searchEntities, inferenceNotice } from './search';
import { reserve } from './catalog';
import type { Hierarchy } from '$lib/browse';

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});
describe('ontology review', () => {
  it.each(['rename', 'merge', 'deprecate'] as const)('limits %s to one graph', (op) => {
    expect(refactorBody('urn:g', op, 'urn:A', 'urn:B', '')).toEqual({
      graph: 'urn:g',
      imports: false,
      refactor: { op, iri: 'urn:A', replacement: 'urn:B' },
    });
    expect(() => refactorBody(null, op, 'urn:A', 'urn:A', '')).toThrow();
  });
  it('excludes hidden fields from delete and move', () => {
    expect(refactorBody(null, 'delete', 'urn:A', 'urn:old', '').refactor).toEqual({
      op: 'delete',
      iri: 'urn:A',
    });
    expect(refactorBody(null, 'move', 'urn:old', 'urn:g', 'a\n\nb').refactor).toEqual({
      op: 'move',
      target: 'urn:g',
      axioms: ['a', 'b'],
    });
    expect(() => refactorBody('urn:g', 'move', '', 'urn:g', 'a')).toThrow();
  });
  it('moves axioms to the default graph only from a named source', () => {
    expect(refactorBody('urn:g', 'move', '', 'default', 'a').refactor).toEqual({
      op: 'move',
      target: 'default',
      axioms: ['a'],
    });
    expect(() => refactorBody(null, 'move', '', 'default', 'a')).toThrow();
  });
  it.each([412, 422, 507])(
    'retains the %i dry-run report but propagates an apply error',
    async (status) => {
      const plan = {
        target: 'd',
        etag: '"rev"',
        commit: 8,
        body: refactorBody(null, 'delete', 'urn:A', '', ''),
      };
      const report = {
        dryRun: true,
        error: 'Rejected',
        head: 9,
        outcome: 'refused',
        wouldCommit: false,
        changes: { total: 1, quads: [] },
        validation: { status: 'failed', blocking: 1 },
      };
      vi.stubGlobal(
        'fetch',
        vi.fn().mockImplementation(() => Response.json(report, { status })),
      );
      await expect(refactor(plan, true)).resolves.toEqual(report);
      await expect(refactor(plan, false)).rejects.toMatchObject({ status });
    },
  );
  it('searches remote SKOS graphs and checks scheme membership in the same dataset', async () => {
    const select = vi
      .spyOn(api, 'select')
      .mockResolvedValueOnce([{ g: { type: 'uri', value: 'urn:remote' } }])
      .mockResolvedValueOnce([{ c: { type: 'uri', value: 'urn:hit' } }]);
    const fetch = vi.fn().mockResolvedValue(
      Response.json({
        commit: 8,
        results: [{ iri: 'urn:hit', match: { text: 'River' } }],
        next: null,
      }),
    );
    vi.stubGlobal('fetch', fetch);
    const result = await conceptSearch('other', 'river', {
      graph: '*',
      scheme: 'urn:scheme',
      signal: new AbortController().signal,
    });
    expect(
      new URL(fetch.mock.calls[0][0], 'http://localhost').searchParams.getAll('graph'),
    ).toEqual(['default', 'urn:remote']);
    expect(select.mock.calls[0][0]).toBe('other');
    expect(select.mock.calls[1][1]).toContain('<urn:scheme>');
    expect(result.hits[0]?.iri).toBe('urn:hit');
  });
  it('keeps a multi-parent path separate from page cursors', () => {
    const h = {
      ancestors: {
        nodes: [{ iri: 'a' }, { iri: 'b' }],
        edges: [
          ['z', 'a'],
          ['z', 'b'],
        ],
      },
    } as Hierarchy;
    const path = selectionPath(h, 'z');
    expect(path.get('')).toEqual(['a', 'b']);
    const page = ['c'];
    expect(withSelection(page, path.get('b'))).toEqual(['c', 'z']);
    expect(page).toEqual(['c']);
    expect(withSelection(['z'], path.get('a'))).toEqual(['z']);
  });
  it('reserves a sequence without disclosing a label or writing to a branch', async () => {
    const fetch = vi.fn().mockResolvedValue(Response.json({ iri: 'urn:001' }));
    vi.stubGlobal('fetch', fetch);
    expect(
      await reserve(
        'd@dev',
        { resource: 'terms', policy: { namespace: 'urn:', rule: { kind: 'sequence' } } },
        'private',
      ),
    ).toBe('urn:001');
    expect(fetch.mock.calls[0][0]).toBe('/api/v1/datasets/d/catalog/resources/terms/mint');
    expect(fetch.mock.calls[0][1].body).toBe('{}');
  });
  it('keeps a search on the selected branch, graph and commit', async () => {
    const fetch = vi
      .fn()
      .mockResolvedValue(Response.json({ commit: 8, inferences: { included: true, stale: true } }));
    vi.stubGlobal('fetch', fetch);
    const result = await searchEntities('d@dev', 'a', {
      lang: [],
      at: 'commit:8',
      inferences: true,
      graph: 'urn:g',
      kind: ['individual'],
    });
    expect(inferenceNotice(result)).toContain('stale');
    expect(
      Object.fromEntries(new URL(fetch.mock.calls[0][0], 'http://localhost').searchParams),
    ).toMatchObject({
      branch: 'dev',
      graph: 'urn:g',
      inferences: 'true',
      at: 'commit:8',
      kind: 'individual',
    });
    fetch.mockResolvedValue(Response.json({ commit: 9 }));
    await expect(searchEntities('d', 'a', { lang: [], at: '8' })).rejects.toThrow(
      'different revision',
    );
  });
  it('pages each parent independently without dropping previous rows', async () => {
    const tree = new PagedConceptTree();
    const rows = Array.from({ length: 201 }, (_, i) => ({
      p: { type: 'uri' as const, value: 'urn:p' },
      c: { type: 'uri' as const, value: 'urn:' + i },
    }));
    const select = vi
      .spyOn(api, 'select')
      .mockResolvedValueOnce(rows)
      .mockResolvedValueOnce(rows.slice(200));
    await tree.read('ds', null, null, 'urn:p');
    expect(tree.children.get('urn:p')).toHaveLength(200);
    expect(tree.clipped('urn:p')).toBeTruthy();
    await tree.read('ds', null, null, 'urn:p');
    expect(select.mock.calls[1][1]).toMatch(/LIMIT 201 OFFSET 200$/);
    expect(tree.children.get('urn:p')).toHaveLength(201);
    expect(tree.clipped('urn:p')).toBeNull();
  });
  it('keeps the stated direction and dataset of inverse mappings', () => {
    const p = { type: 'uri' as const, value: 'http://www.w3.org/2004/02/skos/core#broadMatch' };
    const o = { type: 'uri' as const, value: 'urn:other' };
    expect(
      incoming(
        ['in', 'out'].map((value) => ({ p, o, dir: { type: 'literal', value } })),
        'other',
      ),
    ).toEqual([{ iri: 'urn:other', property: 'broadMatch', dataset: 'other' }]);
  });
});
describe('structured axiom forms', () => {
  const draft = {
    properties: 'urn:p urn:q',
    dataProperties: 'urn:d',
    property: 'urn:p',
    value: 'urn:B',
    literal: false,
    negative: true,
    lang: '',
    datatype: '',
  };
  it('preserves chain order and separates object and data keys', () => {
    expect(structuredAxiom('ObjectProperty', 'urn:s', draft)).toMatchObject({
      chain: ['urn:p', 'urn:q'],
      superProperty: 'urn:s',
    });
    expect(structuredAxiom('Class', 'urn:A', draft)).toMatchObject({
      objectProperties: ['urn:p', 'urn:q'],
      dataProperties: ['urn:d'],
    });
    expect(() =>
      structuredAxiom('ObjectProperty', 'urn:s', { ...draft, properties: 'urn:p' }),
    ).toThrow();
  });
  it('distinguishes literal and individual targets and validates language tags', () => {
    expect(structuredAxiom('NamedIndividual', 'urn:A', draft)).toMatchObject({
      type: 'NegativeObjectPropertyAssertion',
      target: 'urn:B',
    });
    const data = { ...draft, literal: true, lang: 'fr', value: 'café' };
    expect(structuredAxiom('NamedIndividual', 'urn:A', data)).toMatchObject({
      value: { '@value': 'café', '@language': 'fr' },
    });
    expect(() =>
      structuredAxiom('NamedIndividual', 'urn:A', { ...data, datatype: 'urn:t' }),
    ).toThrow();
  });
});
