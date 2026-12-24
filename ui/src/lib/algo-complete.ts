// Completion of the graph algorithms in the query editor: the services of the `algo:`
// namespace, the parameters and outputs that each one takes, and the IRIs that some
// parameters take as values. The table mirrors `Algo` in
// crates/sparkles-core/src/sparql/algosvc.rs, and the unit test compares the two.

export const ALGO_NS = 'urn:x-sparkles:algo#';

/** Local name → the text shown beside it. */
type Terms = Record<string, string>;

export type AlgoTerms = { about: string; outputs: string[]; params: Terms };

const SOURCE = 'start node, repeatable';
const GRAPHALYTICS = 'true or false';
const LOUVAIN: Terms = {
  resolution: 'number, default 1',
  maxLevels: 'integer, default 10',
  tolerance: 'number, default 1e-4',
  maxIterations: 'integer, default 100',
};

export const ALGO_SERVICES: Record<string, AlgoTerms> = {
  pageRank: {
    about: 'PageRank',
    outputs: ['score'],
    params: {
      dampingFactor: 'number, default 0.85',
      maxIterations: 'integer, default 20',
      tolerance: 'number, default 1e-7',
      source: SOURCE,
      graphalytics: GRAPHALYTICS,
    },
  },
  betweenness: {
    about: 'betweenness centrality',
    outputs: ['score'],
    params: { samples: 'integer, default all nodes', seed: 'integer, default 0' },
  },
  wcc: { about: 'weakly connected components', outputs: ['component'], params: {} },
  scc: { about: 'strongly connected components', outputs: ['component'], params: {} },
  labelPropagation: {
    about: 'communities by label propagation',
    outputs: ['community'],
    params: { maxIterations: 'integer, default 10' },
  },
  louvain: { about: 'Louvain communities', outputs: ['community', 'level'], params: LOUVAIN },
  leiden: {
    about: 'Leiden communities',
    outputs: ['community', 'level'],
    params: { ...LOUVAIN, randomness: 'number, default 0.01', seed: 'integer, default 0' },
  },
  nodeSimilarity: {
    about: 'similar node pairs',
    outputs: ['otherNode', 'similarity'],
    params: {
      metric: 'jaccard or overlap',
      topK: 'integer, default 10',
      similarityCutoff: 'number',
      degreeCutoff: 'integer, default 1',
      maxPairs: 'integer, default 10000000',
    },
  },
  triangleCount: { about: 'triangles per node', outputs: ['triangles'], params: {} },
  clustering: {
    about: 'local clustering coefficient',
    outputs: ['coefficient', 'triangles'],
    params: { graphalytics: GRAPHALYTICS },
  },
  kCore: { about: 'k-core decomposition', outputs: ['core'], params: {} },
  bfs: {
    about: 'breadth-first search',
    outputs: ['depth'],
    params: { source: SOURCE, graphalytics: GRAPHALYTICS },
  },
  sssp: {
    about: 'shortest path distances',
    outputs: ['distance'],
    params: { source: SOURCE, graphalytics: GRAPHALYTICS },
  },
  fastRP: {
    about: 'FastRP embeddings',
    outputs: ['embedding'],
    params: {
      dimension: 'integer, default 128',
      iterationWeights: 'list, default (0 1 1)',
      nodeSelfInfluence: 'number, default 0',
      normalizationStrength: 'number, default 0',
      seed: 'integer, default 0',
    },
  },
  node2vec: {
    about: 'node2vec embeddings',
    outputs: ['embedding'],
    params: {
      dimension: 'integer, default 128',
      walkLength: 'integer, default 80',
      walksPerNode: 'integer, default 10',
      windowSize: 'integer, default 10',
      returnFactor: 'number, default 1',
      inOutFactor: 'number, default 1',
      negativeSamples: 'integer, default 5',
      epochs: 'integer, default 1',
      learningRate: 'number, default 0.025',
      seed: 'integer, default 0',
    },
  },
};

/** The parameters of the projection, which every algorithm takes. */
export const PROJECTION_PARAMS: Terms = {
  predicate: 'edge predicate, repeatable',
  direction: 'forward, backward or undirected',
  nodeClass: 'class of the nodes, repeatable',
  weight: 'weight property of the reifiers',
  defaultWeight: 'number, default 1',
  aggregate: 'none, sum, max or count',
  start: 'variable of the nested pattern',
  end: 'variable of the nested pattern',
  edgeWeight: 'variable of the nested pattern',
  projection: 'name of a stored projection',
};

/** The execution parameters, which every algorithm takes. */
export const COMMON_PARAMS: Terms = {
  concurrency: 'threads',
  maxMemory: 'bytes',
  limit: 'rows',
};

/** The outputs of every algorithm. */
export const COMMON_OUTPUTS = ['node', 'summary'];

const DIRECTIONS = ['forward', 'backward', 'undirected'];
/** Parameters whose value is a term of the namespace. */
export const VALUES: Record<string, string[]> = {
  direction: DIRECTIONS,
  aggregate: ['none', 'sum', 'max', 'count'],
  metric: ['jaccard', 'overlap'],
};
/** The parameters that a call can give more than once. */
export const REPEATABLE = ['predicate', 'nodeClass', 'source'];

export type AlgoOption = {
  local: string;
  kind: 'algorithm' | 'param' | 'output' | 'value';
  detail: string;
};

type Frame = {
  /** The algorithm whose block this is. */
  algo: string | null;
  /** The parameters given in it so far. */
  used: Set<string>;
};

// strings, IRIs, comments, variables, prefixed names, words, and single characters
const TOKEN =
  /"""[\s\S]*?(?:"""|$)|'''[\s\S]*?(?:'''|$)|"(?:\\.|[^"\\\n])*"?|'(?:\\.|[^'\\\n])*'?|<[^<>"{}|^`\\\s]*>|#[^\n]*|[?$][\wÀ-￿]+|(?:[A-Za-zÀ-￿][\w.\-À-￿]*)?:[\wÀ-￿%\\.-]*|[A-Za-z_]\w*|\S/g;

/**
 * The `algo:` terms that fit at the end of `before`, the query text up to the name being
 * typed: the algorithms after `SERVICE` and outside of any call, and inside the block of a
 * call its parameters and outputs, or the values of the parameter just written. `ns` gives
 * the namespace of a prefix.
 */
export function algoOptions(
  before: string,
  ns: (prefix: string) => string | undefined,
): AlgoOption[] {
  /** The local name of a token in the namespace. */
  const local = (token: string | undefined): string | null => {
    if (!token) return null;
    if (token.startsWith('<')) {
      return token.startsWith(`<${ALGO_NS}`) ? token.slice(ALGO_NS.length + 1, -1) : null;
    }
    const colon = token.indexOf(':');
    if (colon < 0 || !/^[^"'#?$]/.test(token)) return null;
    return ns(token.slice(0, colon)) === ALGO_NS ? token.slice(colon + 1) : null;
  };
  const frames: Frame[] = [];
  const seen: string[] = [];
  for (const [token] of before.matchAll(TOKEN)) {
    if (token.startsWith('#')) continue;
    if (token === '{') {
      const silent = /^silent$/i.test(seen.at(-2) ?? '');
      const service = /^service$/i.test(seen.at(silent ? -3 : -2) ?? '');
      const name = service ? local(seen.at(-1)) : null;
      frames.push({
        algo: name && Object.hasOwn(ALGO_SERVICES, name) ? name : null,
        used: new Set(),
      });
    } else if (token === '}') {
      frames.pop();
    } else {
      const name = local(token);
      if (name) frames.at(-1)?.used.add(name);
    }
    seen.push(token);
  }

  const last = seen.at(-1);
  const frame = frames.at(-1);
  if (!frame?.algo) {
    return Object.entries(ALGO_SERVICES).map(([name, a]) => ({
      local: name,
      kind: 'algorithm',
      detail: a.about,
    }));
  }
  // `algo:predicate (ex:knows algo:backward)` gives one predicate its own direction
  const listed = seen.at(-2) === '(' && local(seen.at(-3)) === 'predicate';
  const param = local(last);
  if (listed || (param !== null && Object.hasOwn(VALUES, param))) {
    const values = listed ? DIRECTIONS : VALUES[param!];
    return values.map((v) => ({ local: v, kind: 'value', detail: 'value' }));
  }
  // directly after any other term of the namespace, no term of it fits
  if (param !== null) return [];
  const { outputs, params } = ALGO_SERVICES[frame.algo];
  const free = (name: string) => REPEATABLE.includes(name) || !frame.used.has(name);
  return [
    ...[...outputs, ...COMMON_OUTPUTS].map((name) => ({
      local: name,
      kind: 'output' as const,
      detail: 'output variable',
    })),
    ...Object.entries({ ...params, ...PROJECTION_PARAMS, ...COMMON_PARAMS }).map(
      ([name, detail]) => ({ local: name, kind: 'param' as const, detail }),
    ),
  ].filter((o) => free(o.local));
}
