import { describe, expect, it } from 'vitest';
import { render } from 'svelte/server';
import type { DiffQuad } from './api';
import type { ChangeRequest } from './change-requests';
import {
  CHANGE_REQUEST_DIFF_LIMIT,
  entityRevision,
  sameReview,
  diffQueryForRequest,
  extractChangedEntities,
  filterDiffQuads,
  isMetaVocabularyIri,
  isNamedGraphIri,
  normalizeDiffGraph,
  parseNtIri,
  summarizeDiffGraphs,
} from './change-requests-diff';
import ChangeRequestDiff from './components/ChangeRequestDiff.svelte';

const baseReq = (over: Partial<ChangeRequest> = {}): ChangeRequest => ({
  id: 'cr-1',
  vocabulary: 'onto',
  dataset: 'uni',
  source: 'onto.alice.2026-12-04',
  sourceId: 's-1',
  sourceHead: 12,
  sourceGone: false,
  target: 'main',
  targetId: 't-1',
  title: 'Add Researcher class',
  description: '',
  author: 'user:alice',
  created: '2026-12-04T00:00:00Z',
  updated: '2026-12-04T00:00:00Z',
  status: 'review',
  state: 'review',
  approvals: { approvedBy: [], changesBy: [], required: 1, approved: false },
  merging: false,
  yourRoles: ['reviewer'],
  eventCount: 1,
  ...over,
});

const quad = (
  op: '+' | '-',
  subject: string,
  predicate: string,
  object: string,
  graph: string | null = null,
): DiffQuad => ({ op, subject, predicate, object, graph });

describe('change-requests-diff helpers', () => {
  it('parses N-Triples IRIs and rejects blank nodes, literals and RDF 1.2 triple terms', () => {
    expect(parseNtIri('<http://example.org/A>')).toBe('http://example.org/A');
    expect(parseNtIri('  <urn:test>  ')).toBe('urn:test');
    expect(parseNtIri('_:b0')).toBeNull();
    expect(parseNtIri('<_:b0>')).toBeNull();
    expect(parseNtIri('"hello"@en')).toBeNull();
    expect(parseNtIri('<>')).toBeNull();
    expect(parseNtIri('<<( <urn:a> <urn:p> <urn:b> )>>')).toBeNull();
    expect(parseNtIri('<< <urn:a> <urn:p> <urn:b> >>')).toBeNull();
    expect(parseNtIri('<urn:has space>')).toBeNull();
  });

  it('normalizes angle-bracketed named graphs while preserving default and blank-node graphs', () => {
    expect(normalizeDiffGraph(null)).toBeNull();
    expect(normalizeDiffGraph('<urn:vocabulary>')).toBe('urn:vocabulary');
    expect(normalizeDiffGraph('urn:vocabulary')).toBe('urn:vocabulary');
    expect(normalizeDiffGraph('_:g0')).toBe('_:g0');
    expect(normalizeDiffGraph('<_:g0>')).toBe('_:g0');
    expect(isNamedGraphIri('urn:vocabulary')).toBe(true);
    expect(isNamedGraphIri(null)).toBe(false);
    expect(isNamedGraphIri('_:g0')).toBe(false);
  });

  it('recognizes standard meta-vocabulary namespaces', () => {
    expect(isMetaVocabularyIri('http://www.w3.org/2002/07/owl#Class')).toBe(true);
    expect(isMetaVocabularyIri('http://www.w3.org/2000/01/rdf-schema#subClassOf')).toBe(true);
    expect(isMetaVocabularyIri('http://example.org/uni#Researcher')).toBe(false);
  });

  it('builds branch and merged-commit diff queries and never falls through for merged records without mergedCommit', () => {
    expect(diffQueryForRequest(baseReq())).toEqual({
      mode: 'branch',
      editorBranch: 'onto.alice.2026-12-04',
      fromBranch: 'main',
      toBranch: 'onto.alice.2026-12-04',
      from: 'head',
      to: 'commit:12',
      quads: true,
      limit: CHANGE_REQUEST_DIFF_LIMIT,
    });
    expect(
      diffQueryForRequest(
        baseReq({ status: 'merged', state: 'merged', sourceGone: true, mergedCommit: 19 }),
      ),
    ).toEqual({
      mode: 'mergedCommit',
      editorBranch: 'main',
      fromBranch: 'main',
      toBranch: 'main',
      from: 'commit:18',
      to: 'commit:19',
      quads: true,
      limit: CHANGE_REQUEST_DIFF_LIMIT,
    });
    expect(
      diffQueryForRequest(
        baseReq({ status: 'merged', state: 'merged', sourceGone: false, mergedCommit: null }),
      ),
    ).toBeNull();
    expect(
      diffQueryForRequest(
        baseReq({ status: 'merged', state: 'merged', sourceGone: false, mergedCommit: undefined }),
      ),
    ).toBeNull();
    expect(diffQueryForRequest(baseReq({ sourceGone: true }))).toBeNull();
    expect(diffQueryForRequest(baseReq({ unreadable: true }))).toBeNull();
    expect(diffQueryForRequest(baseReq({ target: null }))).toBeNull();
  });

  it('extracts changed entities from server <urn:...> graph rows and skips RDF 1.2 triple terms', () => {
    const quads = [
      quad(
        '+',
        '<http://ex.org/Researcher>',
        '<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>',
        '<http://www.w3.org/2002/07/owl#Class>',
        '<http://ex.org/g1>',
      ),
      quad(
        '+',
        '<http://ex.org/Researcher>',
        '<http://www.w3.org/2000/01/rdf-schema#subClassOf>',
        '<http://ex.org/Person>',
        '<http://ex.org/g1>',
      ),
      quad(
        '-',
        '<http://ex.org/Researcher>',
        '<http://www.w3.org/2000/01/rdf-schema#label>',
        '"Old"',
        null,
      ),
      quad(
        '+',
        '<http://ex.org/Student>',
        '<http://www.w3.org/2000/01/rdf-schema#label>',
        '"Student"',
        '_:bgraph',
      ),
      quad(
        '+',
        '<http://ex.org/Annotation>',
        '<http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies>',
        '<<( <urn:a> <urn:p> <urn:b> )>>',
        '<http://ex.org/g1>',
      ),
    ];

    const entities = extractChangedEntities(quads);
    expect(entities).toEqual([
      {
        iri: 'http://ex.org/Researcher',
        added: 2,
        removed: 1,
        linkGraph: 'http://ex.org/g1',
        graphs: [null, 'http://ex.org/g1'],
      },
      {
        iri: 'http://ex.org/Annotation',
        added: 1,
        removed: 0,
        linkGraph: 'http://ex.org/g1',
        graphs: ['http://ex.org/g1'],
      },
      {
        iri: 'http://ex.org/Person',
        added: 1,
        removed: 0,
        linkGraph: 'http://ex.org/g1',
        graphs: ['http://ex.org/g1'],
      },
      {
        iri: 'http://ex.org/Student',
        added: 1,
        removed: 0,
        linkGraph: null,
        graphs: ['_:bgraph'],
      },
    ]);
    expect(entities.some((e) => e.iri.includes('urn:a') || e.iri.includes('('))).toBe(false);
  });

  it('filters <urn:...> diff rows against bare vocabulary graph IRIs and summarizes normalized graphs', () => {
    const quads = [
      quad('+', '<http://ex.org/A>', '<http://ex.org/p>', '"alpha"', null),
      quad('-', '<http://ex.org/B>', '<http://ex.org/p>', '"beta"', '<urn:vocabulary>'),
      quad('+', '<http://ex.org/C>', '<http://ex.org/p>', '"gamma"', '<urn:other>'),
      quad('+', '<http://ex.org/D>', '<http://ex.org/p>', '"delta"', '_:bgraph'),
    ];
    expect(summarizeDiffGraphs(quads)).toEqual([
      { graph: null, added: 1, removed: 0 },
      { graph: '_:bgraph', added: 1, removed: 0 },
      { graph: 'urn:other', added: 1, removed: 0 },
      { graph: 'urn:vocabulary', added: 0, removed: 1 },
    ]);
    expect(filterDiffQuads(quads, { graph: null })).toEqual([quads[0]]);
    expect(filterDiffQuads(quads, { graph: 'urn:vocabulary' })).toEqual([quads[1]]);
    expect(filterDiffQuads(quads, { graphs: ['urn:vocabulary'] })).toEqual([quads[1]]);
    expect(filterDiffQuads(quads, { graph: '_:bgraph' })).toEqual([quads[3]]);
    expect(filterDiffQuads(quads, { query: 'BETA' })).toEqual([quads[1]]);
    expect(filterDiffQuads(quads, { query: '<urn:vocabulary>' })).toEqual([quads[1]]);
    expect(filterDiffQuads(quads, { query: 'urn:vocabulary' })).toEqual([quads[1]]);
    expect(filterDiffQuads(quads, { query: '"beta" urn:vocabulary' })).toEqual([quads[1]]);
    expect(filterDiffQuads(quads, { query: '"beta" <urn:vocabulary>' })).toEqual([quads[1]]);
  });
});

describe('ChangeRequestDiff rendering', () => {
  it('renders an explicit unavailable notice when the source branch is gone', () => {
    const body = render(ChangeRequestDiff, {
      props: {
        ds: 'uni',
        request: baseReq({ sourceGone: true }),
      },
    }).body;
    expect(body).toContain('Changes');
    expect(body).toContain('The source branch no longer exists, so its diff cannot be read.');
  });

  it('renders an explicit historical-unavailable notice for a merged request without mergedCommit', () => {
    const body = render(ChangeRequestDiff, {
      props: {
        ds: 'uni',
        request: baseReq({ status: 'merged', state: 'merged', mergedCommit: null }),
      },
    }).body;
    expect(body).toContain(
      'The merged commit was not recorded for this request, so its historical diff is unavailable.',
    );
    expect(body).not.toContain('Open merge preview');
  });

  it('links to the merge preview for an open readable request', () => {
    const body = render(ChangeRequestDiff, {
      props: {
        ds: 'uni',
        request: baseReq(),
      },
    }).body;
    expect(body).toContain('Open merge preview');
    expect(body).not.toContain('Open full branch diff');
    expect(body).toContain('source=onto.alice.2026-12-04');
    expect(body).toContain('target=main');
  });
});

it('opens removals on the base and rejects a changed target or dataset', () => {
  const d = {
    datasetId: 'd',
    from: { commit: { seq: 5 } },
    to: { commit: { seq: 12 } },
    added: 0,
    removed: 1,
  } as import('./api').Diff;
  const [entity] = extractChangedEntities([quad('-', '<urn:gone>', '<urn:p>', '"old"', '<urn:a>')]);
  expect(entityRevision(baseReq(), d, entity)).toEqual({
    branch: 'main',
    graph: 'urn:a',
    at: 'commit:5',
  });
  for (const graph of ['urn:b', null]) {
    const move = [
      quad('-', '<urn:moved>', '<urn:p>', '"old"', '<urn:a>'),
      quad('+', '<urn:moved>', '<urn:p>', '"new"', graph),
    ];
    for (const rows of [move, [...move].reverse()]) {
      expect(entityRevision(baseReq(), d, extractChangedEntities(rows)[0])).toEqual({
        branch: baseReq().source,
        graph,
        at: 'commit:12',
      });
    }
  }
  expect(sameReview(d, { ...d, datasetId: 'replacement' })).toBe(false);
  expect(sameReview(d, { ...d, from: d.to })).toBe(false);
});
