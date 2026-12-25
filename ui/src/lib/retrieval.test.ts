import { expect, it, vi } from 'vitest';
import {
  compareRanks,
  compareSearch,
  hitSignals,
  querySignals,
  recallSignals,
  rememberVector,
  reportSignals,
  restoreVector,
} from './retrieval';
import { buildVectorSearch, rankedHits, type VectorSearchResult } from './vectors';
import * as api from './api';

const q = {
  predicate: 'urn:embedding',
  query: { entity: 'urn:x' },
  metric: 'cosine',
  k: 4,
  ef: 16,
} as const;
const ranking = (...ids: string[]): VectorSearchResult => ({
  mode: null,
  commit: 4,
  datasetId: 'branch1',
  graphScope: 'scope',
  hits: ids.map((value) => ({ term: { type: 'uri', value }, score: 1 })),
});
it('compares unique entities and refuses mixed commits, graph scopes or branches', () => {
  const a = ranking('a', 'a', 'b');
  const b = ranking('b', 'c', 'a');
  expect(() => compareRanks(a, { ...b, mode: { method: 'hnsw' } })).toThrow(/reference/);
  expect(compareRanks(a, b)).toEqual({ total: 3, overlap: 2, misses: ['<c>'] });
  for (const changed of [
    { commit: 5 },
    { datasetId: 'other' },
    { graphScope: 'other' },
    { commit: undefined },
  ])
    expect(() => compareRanks(a, { ...b, ...changed })).toThrow(/Cannot compare/);
});
it('pins reference results to the candidate commit, graph and branch', async () => {
  const call = vi
    .spyOn(api, 'queryWithReplay')
    .mockResolvedValue({ result: { rows: [], meta: { datasetId: 'abc', commit: 0 } } } as never);
  try {
    await compareSearch('org@dev', q, null, 'urn:one', undefined, new AbortController().signal);
    expect(call.mock.calls).toHaveLength(2);
    const [a, b] = call.mock.calls;
    expect(b[0]).toBe(a[0]);
    expect(b[2]).toEqual({ ...a[2], at: 'commit:0' });
    expect(b[2]?.defaultGraphUris).toEqual(['urn:one']);
    expect(String(b[1]).replace(' "exact:true"', '')).toBe(a[1]);
  } finally {
    call.mockRestore();
  }
});
it('escapes hybrid terms and uses only supplied component ranks', () => {
  expect(buildVectorSearch({ ...q, hybridText: '"a"' })).toContain('("\\"a\\"" 4)');
  const [h] = rankedHits(
    [{ s: { type: 'uri', value: 'urn:a' }, textRank: { type: 'literal', value: '3' } }],
    null,
    10,
  );
  expect(h.textRank).toBe(3);
  expect(h.vectorRank).toBeUndefined();
});
it('restores pasted vectors only with the same scope and tab', () => {
  const entries = new Map();
  const storage = {
    setItem: (k: string, v: string) => entries.set(k, v),
    getItem: (k: string) => entries.get(k),
  } as unknown as Storage;
  const ref = rememberVector('a', '[0,1]', storage)!;
  expect(ref).not.toContain('[');
  expect(restoreVector('a', ref, storage)).toBe('[0,1]');
  expect(restoreVector('b', ref, storage)).toBeNull();
  entries.clear();
  expect(restoreVector('a', ref, storage)).toBeNull();
});

it('bounds vector history by count and size without ever reassigning an old link', () => {
  const entries = new Map<string, string>();
  const storage = {
    setItem: (k: string, v: string) => entries.set(k, v),
    getItem: (k: string) => entries.get(k) ?? null,
  } as unknown as Storage;
  const refs = Array.from({ length: 12 }, (_, i) => rememberVector('a', `[${i}]`, storage)!);
  expect(entries.size).toBe(1);
  expect(restoreVector('a', refs[3], storage)).toBeNull();
  expect(restoreVector('a', refs[4], storage)).toBe('[4]');
  expect(restoreVector('a', refs[11], storage)).toBe('[11]');
  const large = '[' + ' '.repeat(280000) + '1]';
  const first = rememberVector('a', large, storage)!;
  const second = rememberVector('a', large, storage)!;
  expect(restoreVector('a', first, storage)).toBeNull();
  expect(restoreVector('a', second, storage)).toBe(large);
  expect(rememberVector('a', ' '.repeat(530000) + '[1]', storage)).toBeNull();
  expect(restoreVector('a', second, storage)).toBe(large);
});

it('evicts older vectors when the remaining session quota only fits a single link', () => {
  const entries = new Map<string, string>();
  const storage = {
    setItem: (k: string, v: string) => {
      if (JSON.parse(v).length > 1) throw new DOMException('full', 'QuotaExceededError');
      entries.set(k, v);
    },
    getItem: (k: string) => entries.get(k) ?? null,
  } as unknown as Storage;
  const old = rememberVector('a', '[1]', storage)!;
  expect(restoreVector('a', old, storage)).toBe('[1]');
  const current = rememberVector('a', '[2]', storage)!;
  expect(restoreVector('a', old, storage)).toBeNull();
  expect(restoreVector('a', current, storage)).toBe('[2]');
});

const hit = { term: { type: 'uri', value: 'urn:a' }, score: 0.0308 } as const;
const states = (signals: ReturnType<typeof hitSignals>) =>
  Object.fromEntries(signals.map((s) => [s.key, [s.state, s.value]]));

it('attributes a fused hit to each list, and tells an absent rank from an unreported one', () => {
  const scope = { kind: 'hybrid', graph: 'urn:g', at: 'commit:4' } as const;
  const signals = hitSignals({ ...hit, textRank: 7 }, 1, scope);
  expect(states(signals)).toEqual({
    text: ['used', '#7'],
    vector: ['absent', 'not ranked'],
    scope: ['used', 'urn:g'],
    fused: ['used', '#1'],
  });
  expect(signals[0].note).toContain('1 / (60 + 7) = 0.0149');
  expect(signals[2].note).toContain('commit:4');
  expect(states(hitSignals(hit, 1, scope))).toMatchObject({
    text: ['unknown', 'not reported'],
    vector: ['unknown', 'not reported'],
  });
});
it('says which signals a single search did not use', () => {
  expect(states(hitSignals(hit, 2, { kind: 'text' }))).toEqual({
    text: ['used', '#2'],
    vector: ['unused', 'not used'],
    scope: ['unused', 'no graph filter'],
    fused: ['unused', 'not fused'],
  });
  const v = hitSignals(hit, 2, { kind: 'vector', metric: 'euclidean', selfLeftOut: true });
  expect(states(v)).toMatchObject({ text: ['unused', 'not used'], vector: ['used', '#2'] });
  expect(v[1].note).toBe(
    'Euclidean distance 0.0308, lower is closer. The query entity is left out of the numbering.',
  );
});
it('does not invent the ranks recall and a stored global answer leave out', () => {
  expect(states(recallSignals({ seed: 3, hop: 0 }, {}))).toMatchObject({
    text: ['unknown', 'not reported'],
    fused: ['used', '#3'],
  });
  expect(states(recallSignals({ hop: 1 }, {})).fused).toEqual(['unused', '1 hop from a hit']);
  const point = { n: 1, text: '', score: 0, reports: [], findings: [] };
  const stored = states(reportSignals({ points: [point], reports: [], global: {} }, [1]));
  expect(stored).toMatchObject({ text: ['unknown', 'not kept'], fused: ['unknown', 'not kept'] });
  expect(stored.point).toBeUndefined();
});
it('names the list that found a recalled entity', () => {
  const both = { text: true, vector: true };
  expect(states(recallSignals({ seed: 1, hop: 0, textRank: 2 }, {}, both))).toMatchObject({
    text: ['used', '#2'],
    vector: ['absent', 'not ranked'],
    fused: ['used', '#1'],
  });
  expect(
    states(recallSignals({ seed: 1, hop: 0, textRank: 1 }, {}, { text: true, vector: false })),
  ).toMatchObject({ text: ['used', '#1'], vector: ['unused', 'not used'] });
  // an entity reached over a link was not one of the hits
  expect(states(recallSignals({ hop: 1 }, {}, both))).toMatchObject({
    text: ['unused', 'not used'],
    vector: ['unused', 'not used'],
    fused: ['unused', '1 hop from a hit'],
  });
});
it('names the searches that ranked the reports of a global answer', () => {
  const report = (iri: string, ranks: object) => ({
    iri,
    title: iri,
    level: 0,
    status: 'unreviewed',
    findings: [],
    ...ranks,
  });
  const point = (n: number, ...reports: string[]) => ({
    n,
    text: '',
    score: 5,
    reports,
    findings: [],
  });
  const g = {
    points: [point(1, 'a', 'b'), point(2, 'c')],
    reports: [report('a', { textRank: 4 }), report('b', { textRank: 1 }), report('c', {})],
    global: { ranking: 'search' as const, search: { text: true, vector: false } },
  };
  expect(states(reportSignals(g, [1]))).toMatchObject({
    text: ['used', '#1, #4'],
    vector: ['unused', 'not used'],
  });
  expect(states(reportSignals(g, [2])).text).toEqual(['absent', 'not ranked']);
});
it('names what was searched without a graph filter', () => {
  const note = (signals: ReturnType<typeof hitSignals>) =>
    signals.find((s) => s.key === 'scope')!.note;
  expect(note(hitSignals(hit, 1, { kind: 'text' }))).toContain('default view');
  expect(note(hitSignals(hit, 1, { kind: 'text', searched: 'named' }))).toContain(
    'default graph and the named graphs',
  );
  expect(note(recallSignals({ seed: 1, hop: 0 }, {}))).toContain('Every graph');
  expect(note(recallSignals({ seed: 1, hop: 0 }, { graph: 'urn:g' }))).toContain('Only this graph');
});
it('does not claim which index ranked what the server leaves out', () => {
  const [text] = reportSignals({ points: [], reports: [], global: { ranking: 'search' } }, []);
  expect([text.state, text.note]).toEqual([
    'unknown',
    'The reports were ranked by a search. The server does not say whether text, vectors or both ranked them.',
  ]);
  expect(states(querySignals({}, 'SELECT * { ?s text:query "x" }'))).toMatchObject({
    text: ['unknown', 'not reported'],
    vector: ['unused', 'not used'],
    fused: ['unused', 'not fused'],
  });
  // a hybrid search in the query fuses, with ranks that are not known here
  const hybrid = 'SELECT * { (?s ?score) spk:hybridSearch ("x" ex:emb ?q) }';
  expect(states(querySignals({}, hybrid))).toMatchObject({
    text: ['unknown', 'not reported'],
    vector: ['unknown', 'not reported'],
    fused: ['unknown', 'not reported'],
  });
});
