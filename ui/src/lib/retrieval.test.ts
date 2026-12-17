import { expect, it, vi } from 'vitest';
import { compareRanks, compareSearch, rememberVector, restoreVector } from './retrieval';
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
