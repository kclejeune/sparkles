import { describe, expect, it } from 'vitest';
import { render } from 'svelte/server';
import type { DiffQuad } from './api';
import type { ChangeRequest } from './change-requests';
import {
  CHANGE_REQUEST_DIFF_LIMIT,
  diffQueryForRequest,
  extractChangedEntities,
  filterDiffQuads,
  isMetaVocabularyIri,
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
  it('parses N-Triples IRIs and skips blank nodes and literals', () => {
    expect(parseNtIri('<http://example.org/A>')).toBe('http://example.org/A');
    expect(parseNtIri('  <urn:test>  ')).toBe('urn:test');
    expect(parseNtIri('_:b0')).toBeNull();
    expect(parseNtIri('<_:b0>')).toBeNull();
    expect(parseNtIri('"hello"@en')).toBeNull();
    expect(parseNtIri('<>')).toBeNull();
  });

  it('recognizes standard meta-vocabulary namespaces', () => {
    expect(isMetaVocabularyIri('http://www.w3.org/2002/07/owl#Class')).toBe(true);
    expect(isMetaVocabularyIri('http://www.w3.org/2000/01/rdf-schema#subClassOf')).toBe(true);
    expect(isMetaVocabularyIri('http://example.org/uni#Researcher')).toBe(false);
  });

  it('builds branch and merged-commit diff queries and rejects unreadable or gone branches', () => {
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
    expect(diffQueryForRequest(baseReq({ sourceGone: true }))).toBeNull();
    expect(diffQueryForRequest(baseReq({ unreadable: true }))).toBeNull();
    expect(diffQueryForRequest(baseReq({ target: null }))).toBeNull();
  });

  it('extracts changed entities with counts, omits meta-types and sorts by activity then IRI', () => {
    const quads = [
      quad(
        '+',
        '<http://ex.org/Researcher>',
        '<http://www.w3.org/1999/02/22-rdf-syntax-ns#type>',
        '<http://www.w3.org/2002/07/owl#Class>',
        'http://ex.org/g1',
      ),
      quad(
        '+',
        '<http://ex.org/Researcher>',
        '<http://www.w3.org/2000/01/rdf-schema#subClassOf>',
        '<http://ex.org/Person>',
        'http://ex.org/g1',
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
        null,
      ),
    ];

    const entities = extractChangedEntities(quads);
    expect(entities).toEqual([
      {
        iri: 'http://ex.org/Researcher',
        added: 2,
        removed: 1,
        graphs: [null, 'http://ex.org/g1'],
      },
      {
        iri: 'http://ex.org/Person',
        added: 1,
        removed: 0,
        graphs: ['http://ex.org/g1'],
      },
      {
        iri: 'http://ex.org/Student',
        added: 1,
        removed: 0,
        graphs: [null],
      },
    ]);
  });

  it('filters quads by graph, vocabulary graphs and search query, and summarizes graphs', () => {
    const quads = [
      quad('+', '<http://ex.org/A>', '<http://ex.org/p>', '"alpha"', null),
      quad('-', '<http://ex.org/B>', '<http://ex.org/p>', '"beta"', 'http://ex.org/g1'),
      quad('+', '<http://ex.org/C>', '<http://ex.org/p>', '"gamma"', 'http://ex.org/g2'),
    ];
    expect(summarizeDiffGraphs(quads)).toEqual([
      { graph: null, added: 1, removed: 0 },
      { graph: 'http://ex.org/g1', added: 0, removed: 1 },
      { graph: 'http://ex.org/g2', added: 1, removed: 0 },
    ]);
    expect(filterDiffQuads(quads, { graph: null })).toHaveLength(1);
    expect(filterDiffQuads(quads, { graphs: ['http://ex.org/g1'] })).toHaveLength(1);
    expect(filterDiffQuads(quads, { query: 'BETA' })).toEqual([quads[1]]);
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

  it('links to the full branch diff for an open readable request', () => {
    const body = render(ChangeRequestDiff, {
      props: {
        ds: 'uni',
        request: baseReq(),
      },
    }).body;
    expect(body).toContain('Open full branch diff');
    expect(body).toContain('source=onto.alice.2026-12-04');
    expect(body).toContain('target=main');
  });
});
