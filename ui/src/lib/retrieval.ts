import { termKey } from './rdf';
import type { AskGlobal, ListRanks, SearchedLists } from './ask-api';
import {
  buildVectorSearch,
  fmtScore,
  metricInfo,
  parseVectorInput,
  rankedSearch,
  RRF_K,
  type Metric,
  type RankedHit,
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

// --- why a hit was retrieved -------------------------------------------------------------

/** What one retrieval signal did for a hit. */
export type Signal = {
  key: 'text' | 'vector' | 'scope' | 'fused' | 'point';
  label: string;
  /**
   * `used`: it ranked or filtered the hit. `absent`: it ran and its list lacks the hit.
   * `unused`: the search did not run it. `unknown`: the server did not say.
   */
  state: 'used' | 'absent' | 'unused' | 'unknown';
  value: string;
  note?: string;
};

export type ReadScopeText = {
  graph?: string;
  branch?: string | null;
  at?: string | null;
  /** What was searched without a graph filter: the default view unless it says otherwise. */
  searched?: 'default' | 'named' | 'visible';
};

const UNFILTERED = {
  default: "The dataset's default view was searched",
  named: 'The default graph and the named graphs were searched',
  visible: 'Every graph the caller may read was searched',
};

/** The graph filter of a read and the state it saw. */
export function scopeSignal(s: ReadScopeText): Signal {
  const state = [s.branch && s.branch !== 'main' ? `branch ${s.branch}` : '', s.at ?? '']
    .filter(Boolean)
    .join(' at ');
  return {
    key: 'scope',
    label: 'Graph scope',
    state: s.graph ? 'used' : 'unused',
    value: s.graph ?? 'no graph filter',
    note: `${s.graph ? 'Only this graph was searched' : UNFILTERED[s.searched ?? 'default']}${state ? `, on ${state}` : ''}.`,
  };
}

const TEXT = 'Text rank (BM25)';
const VECTOR = 'Vector rank';
const FUSED = 'Fused rank';

export type HitSearch = ReadScopeText & {
  kind: 'text' | 'vector' | 'hybrid';
  metric?: Metric;
  /** The search left out the entity it started from, so the shown ranks close its gap. */
  selfLeftOut?: boolean;
};

/**
 * The signals behind the hit shown at `rank` (1-based). A hybrid search gives a hit's rank in
 * each list and the fused score, but not the lists' own scores.
 */
export function hitSignals(hit: RankedHit, rank: number, s: HitSearch): Signal[] {
  const scope = scopeSignal(s);
  const score = fmtScore(hit.score);
  const gap = s.selfLeftOut ? ' The query entity is left out of the numbering.' : '';
  if (s.kind === 'text')
    return [
      { key: 'text', label: TEXT, state: 'used', value: `#${rank}`, note: `BM25 score ${score}.` },
      { key: 'vector', label: VECTOR, state: 'unused', value: 'not used' },
      scope,
      { key: 'fused', label: FUSED, state: 'unused', value: 'not fused' },
    ];
  if (s.kind === 'vector') {
    const m = metricInfo(s.metric ?? 'cosine');
    return [
      { key: 'text', label: TEXT, state: 'unused', value: 'not used' },
      {
        key: 'vector',
        label: VECTOR,
        state: 'used',
        value: `#${rank}`,
        note: `${m.label} ${m.score} ${score}, ${m.better} is closer.${gap}`,
      },
      scope,
      { key: 'fused', label: FUSED, state: 'unused', value: 'not fused' },
    ];
  }
  // without either rank the server named neither list, which is not the same as absent
  const silent = hit.textRank == null && hit.vectorRank == null;
  const part = (key: 'text' | 'vector', label: string, r: number | undefined): Signal =>
    r != null
      ? {
          key,
          label,
          state: 'used',
          value: `#${r}`,
          note: `Adds 1 / (${RRF_K} + ${r}) = ${fmtScore(1 / (RRF_K + r))} to the fused score.`,
        }
      : silent
        ? { key, label, state: 'unknown', value: 'not reported' }
        : {
            key,
            label,
            state: 'absent',
            value: 'not ranked',
            note: `The ${key} search did not return this entity, so it adds nothing.`,
          };
  return [
    part('text', TEXT, hit.textRank),
    part('vector', VECTOR, hit.vectorRank),
    scope,
    {
      key: 'fused',
      label: FUSED,
      state: 'used',
      value: `#${rank}`,
      note: `Reciprocal rank fusion score ${score}.${gap}`,
    },
  ];
}

/**
 * Recall fuses its searches on the server. Each entity it started from has a seed number and
 * its rank in each search that found it. An older server gives no `searched` and no ranks.
 */
export function recallSignals(
  e: ListRanks & { seed?: number; hop: number },
  s: ReadScopeText,
  searched?: SearchedLists,
): Signal[] {
  const found = e.seed != null;
  const part = (key: 'text' | 'vector', label: string, rank: number | undefined): Signal => {
    if (!searched) return { key, label, state: 'unknown', value: 'not reported' };
    if (!searched[key] || !found) return { key, label, state: 'unused', value: 'not used' };
    return rank != null
      ? { key, label, state: 'used', value: `#${rank}` }
      : {
          key,
          label,
          state: 'absent',
          value: 'not ranked',
          note: `The ${key} search did not return this entity.`,
        };
  };
  return [
    part('text', TEXT, e.textRank),
    part('vector', VECTOR, e.vectorRank),
    scopeSignal({ searched: 'visible', ...s }),
    {
      key: 'fused',
      label: FUSED,
      state: found ? 'used' : 'unused',
      value: found ? `#${e.seed}` : `${e.hop} hop${e.hop === 1 ? '' : 's'} from a hit`,
      note: found
        ? searched
          ? 'The place of the entity among those recall started from.'
          : 'Recall reports this rank only, not whether its text search, its vector search or both found the entity.'
        : 'The entity is not one of the hits recall started from. It is linked to one.',
    },
  ];
}

/**
 * The rows of a local answer come from its query. When that query calls a search itself, its
 * ranks are not known here.
 */
export function querySignals(s: ReadScopeText, query = ''): Signal[] {
  const part = (key: 'text' | 'vector', label: string, calls: RegExp): Signal =>
    calls.test(query)
      ? {
          key,
          label,
          state: 'unknown',
          value: 'not reported',
          note: `The query names a ${key} search itself.`,
        }
      : { key, label, state: 'unused', value: 'not used' };
  return [
    part('text', TEXT, /text:query|text#query|hybridSearch/),
    part('vector', VECTOR, /vectorSearch|hybridSearch|\b(cosine|euclidean|dot)\s*\(/),
    {
      ...scopeSignal(s),
      note: `The checked query chose the rows${s.at ? `, at ${s.at}` : ''}.`,
      value: s.branch && s.branch !== 'main' ? `branch ${s.branch}` : 'as the query names',
    },
    /hybridSearch/.test(query)
      ? {
          key: 'fused',
          label: FUSED,
          state: 'unknown',
          value: 'not reported',
          note: 'The query names a hybrid search itself, which fuses its two rankings.',
        }
      : {
          key: 'fused',
          label: FUSED,
          state: 'unused',
          value: 'not fused',
          note: "Rows keep the query's own order.",
        },
  ];
}

/** How a global answer chose its reports. A stored answer keeps none of it. */
export function reportSignals(g: AskGlobal, cites: number[]): Signal[] {
  const { ranking, search, level, reportsGraph } = g.global;
  const cited = new Set(g.points.filter((p) => cites.includes(p.n)).flatMap((p) => p.reports));
  const shown = cited.size ? g.reports.filter((r) => cited.has(r.iri)) : g.reports;
  const searched = (key: 'text' | 'vector', label: string): Signal => {
    if (!search?.[key]) return { key, label, state: 'unused', value: 'not used' };
    const ranks = shown
      .map((r) => (key === 'text' ? r.textRank : r.vectorRank))
      .filter((n) => n != null)
      .sort((a, b) => a - b);
    return ranks.length
      ? {
          key,
          label,
          state: 'used',
          value: ranks.map((n) => `#${n}`).join(', '),
          note: `Where the ${key} search ranked the reports behind this sentence.`,
        }
      : {
          key,
          label,
          state: 'absent',
          value: 'not ranked',
          note: `The ${key} search did not return the reports behind this sentence.`,
        };
  };
  const component = (key: 'text' | 'vector', label: string): Signal =>
    search
      ? searched(key, label)
      : ranking === 'search'
        ? {
            key,
            label,
            state: 'unknown',
            value: 'not reported',
            note: 'The reports were ranked by a search. The server does not say whether text, vectors or both ranked them.',
          }
        : ranking === 'rating'
          ? { key, label, state: 'unused', value: 'not used' }
          : { key, label, state: 'unknown', value: 'not kept' };
  return [
    component('text', TEXT),
    component('vector', VECTOR),
    {
      key: 'scope',
      label: 'Graph scope',
      state: 'used',
      value: reportsGraph ?? 'the reports graph',
      note: `Only community reports were read${level != null ? `, of level ${level}` : ''}.`,
    },
    {
      key: 'fused',
      label: 'Report ranking',
      state: ranking ? 'used' : 'unknown',
      value:
        ranking === 'search'
          ? 'by search'
          : ranking === 'rating'
            ? 'by importance rating'
            : 'not kept',
    },
    // a stored answer has no scores, which read as 0
    ...g.points
      .filter((p) => ranking && cites.includes(p.n))
      .map((p): Signal => ({
        key: 'point',
        label: `Point ${p.n} score`,
        state: 'used',
        value: `${p.score} of 100`,
        note: 'The model scored how much the point helps the answer.',
      })),
  ];
}

/** A finding shown in its report was opened, not searched for. */
export function findingSignals(): Signal[] {
  return [
    { key: 'text', label: TEXT, state: 'unused', value: 'not used' },
    { key: 'vector', label: VECTOR, state: 'unused', value: 'not used' },
    {
      key: 'scope',
      label: 'Graph scope',
      state: 'used',
      value: 'one community',
      note: "The report was written from the facts among its community's members.",
    },
    { key: 'fused', label: FUSED, state: 'unused', value: 'not fused' },
  ];
}
