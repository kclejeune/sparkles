import { termKey } from './rdf';
import {
  buildVectorSearch,
  parseVectorInput,
  rankedSearch,
  type VectorSearchQuery,
  type VectorSearchResult,
} from './vectors';
import { readScope } from './explore-scope';

export function compareRanks(candidate: VectorSearchResult, exact: VectorSearchResult) {
  if (
    candidate.commit == null ||
    candidate.commit !== exact.commit ||
    !candidate.datasetId ||
    candidate.datasetId !== exact.datasetId ||
    candidate.graphScope !== exact.graphScope
  )
    throw new Error('Cannot compare different or unconfirmed dataset revisions or graph scopes.');
  if (exact.mode && exact.mode.method !== 'exact')
    throw new Error('The server did not run the reference search exactly.');
  const actual = new Set(candidate.hits.map((h) => termKey(h.term)));
  const expected = new Set(exact.hits.map((h) => termKey(h.term)));
  const misses = [...expected].filter((id) => !actual.has(id));
  return { overlap: expected.size - misses.length, total: expected.size, misses };
}

/** Pin the reference search to the commit the candidate run actually read. */
export async function compareSearch(
  ds: string,
  q: VectorSearchQuery,
  self: string | null,
  graph: string | undefined,
  at: string | undefined,
  signal: AbortSignal,
) {
  const candidate = await rankedSearch(ds, buildVectorSearch({ ...q, exact: false }), q.k, self, {
    ...readScope(graph, at),
    signal,
    nocache: true,
  });
  if (candidate.commit == null || !candidate.datasetId)
    throw new Error('Cannot compare without a confirmed revision.');
  signal.throwIfAborted();
  const exact = await rankedSearch(ds, buildVectorSearch({ ...q, exact: true }), q.k, self, {
    ...readScope(graph, 'commit:' + candidate.commit),
    signal,
    nocache: true,
  });
  return { candidate, exact, ...compareRanks(candidate, exact) };
}

// Keep up to eight recent links in one entry and leave room for other session data.
// The character limit bounds the serialized list to at most 1 MiB of UTF-16.
const VECTOR_HISTORY = 'sparkles.vectors.recent';
const MAX_CHARS = 512 * 1024;
type VectorEntry = { ref: string; scope: string; value: string };

function recentVectors(storage: Storage): VectorEntry[] {
  try {
    const entries = JSON.parse(storage.getItem(VECTOR_HISTORY) ?? '[]');
    return Array.isArray(entries) ? entries.filter((e) => typeof e?.ref === 'string') : [];
  } catch {
    return [];
  }
}

/** Store pasted values in this tab only. URLs carry an opaque, scope-bound reference. */
export function rememberVector(scope: string, value: string, storage?: Storage) {
  try {
    const ref = crypto.randomUUID();
    const tab = storage ?? sessionStorage;
    const entries = [{ ref, scope, value }, ...recentVectors(tab).slice(0, 7)];
    while (entries.length) {
      const data = JSON.stringify(entries);
      if (data.length <= MAX_CHARS) {
        try {
          tab.setItem(VECTOR_HISTORY, data);
          return ref;
        } catch (e) {
          if (!(e instanceof DOMException && e.name === 'QuotaExceededError')) throw e;
        }
      }
      entries.pop();
    }
    return null;
  } catch {
    return null;
  }
}
export function restoreVector(scope: string, ref: string, storage?: Storage) {
  try {
    const tab = storage ?? sessionStorage;
    // Links from before the bounded history used one key per vector.
    const entry =
      recentVectors(tab).find((e) => e.ref === ref) ??
      JSON.parse(tab.getItem('sparkles.vector.' + ref) ?? 'null');
    return entry?.scope === scope &&
      typeof entry.value === 'string' &&
      parseVectorInput(entry.value).ok
      ? entry.value
      : null;
  } catch {
    return null;
  }
}
