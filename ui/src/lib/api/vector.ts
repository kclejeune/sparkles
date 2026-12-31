import { parsePoints, type Projection } from '../embedding';
import type { PollRetry } from '../poll';
import { enc, json, jsonBody, request, workspaceRead } from './client';
import type { Task } from './tasks';

export type VectorMetric = 'cosine' | 'dot' | 'euclidean';
export type VectorIndexState = 'ready' | 'building' | 'failed' | 'over-budget';

/** The HNSW settings of an index (the defaults are 16, 128 and 128). */
export type HnswConfig = {
  m?: number;
  efConstruction?: number;
  efSearch?: number;
};

/** The body of `PUT /api/v1/datasets/{ds}/indexes/vector/{name}`. */
export type VectorIndexConfig = {
  predicate: string;
  dimension: number;
  /** Default cosine. */
  metric?: VectorMetric;
  /** A label of the embedding model, not interpreted. */
  model?: string;
  /** `false` keeps only the packed vectors, which are searched exactly. */
  hnsw?: HnswConfig | false;
  /** Searches over at most this many rows are exact; default 10000. */
  exactThreshold?: number;
  /** Compute the vectors with an OpenAI-compatible embeddings endpoint. */
  embedding?: EmbeddingConfig;
};

/** Where an embedding request's bearer token comes from (the API accepts `secret`). */
export type EmbeddingApiKey = { secret: string } | { env: string } | { file: string };

/** `VectorIndexConfig.embedding`: which literals are embedded, and by which endpoint. */
export type EmbeddingConfig = {
  /** The endpoint, unless `provider` names one of the model configuration. */
  url?: string;
  /** A provider of the model configuration (`local`, `openai` or `ollama` kind). */
  provider?: string;
  model: string;
  apiKey?: EmbeddingApiKey;
  sendDimensions?: boolean;
  predicates?: string[];
  languages?: string[];
  classes?: string[];
  query?: string;
  combine?: boolean;
  inputPrefix?: string;
  queryPrefix?: string;
  queryText?: boolean;
  batchSize?: number;
  maxInputChars?: number;
  chunking?: { size: number; overlap?: number; unit?: 'chars' | 'tokens' };
  requestsPerMinute?: number;
  tokensPerMinute?: number;
  maxRetries?: number;
  timeoutSecs?: number;
};

export type EmbeddingState = 'idle' | 'scanning' | 'embedding' | 'backoff' | 'paused' | 'disabled';

/** The embedding worker of an index that computes its vectors. */
export type EmbeddingStatus = {
  state: EmbeddingState;
  model: string;
  /** The endpoint's URL without credentials or query. */
  endpoint: string;
  /** Subjects (per graph) waiting to be embedded. */
  backlog: number;
  /** A full pass in progress. */
  scan?: { done: number; total: number };
  /** Every commit up to this one has its text embedded. */
  appliedSeq: number;
  headSeq: number;
  /** Since the store was opened. */
  embedded: number;
  requests: number;
  failed: number;
  lastError?: { at: string; code?: string; message: string; subject?: string };
  /** When the worker tries again, in backoff. */
  retryAt?: string;
  lastBatch?: { at: string; inputs: number; ms: number };
  /** The index's embedding configuration (it names secrets, never holds keys). */
  config: EmbeddingConfig;
  /** The local model that `config.provider` names, when it is of the local kind. */
  local?: LocalModelStatus;
};

/** A model of a `local` provider and its state in the server (spec F12). */
export type LocalModelStatus = {
  provider: string;
  model: string;
  state: 'absent' | 'downloading' | 'present' | 'unloaded' | 'loading' | 'loaded';
  /** Whether this build has the local runtime (cargo feature embed-local). */
  runtime: boolean;
  repo?: string;
  revision?: string;
  path?: string;
  dtype: string;
  threads: number;
  idleUnloadSecs: number;
  arch?: string;
  dimension?: number;
  /** The weights' size in memory while loaded. */
  weightBytes?: number;
  texts?: number;
  queued?: number;
  lastError?: string;
  downloadError?: string;
};

export type VectorIndexStatus = {
  name: string;
  predicate: string;
  dimension: number;
  metric: VectorMetric;
  model?: string;
  state: VectorIndexState;
  /** Build progress (0–1) while building. */
  progress?: number;
  /** What went wrong: `index-failed` or `over-budget`. */
  code?: string;
  message?: string;
  /** The generation the index was built for. */
  generation: string;
  /** Vectors in the generation's base (the packed rows). */
  rows: number;
  /**
   * Changes since the base. Of the inserts, `indexed` are in the graph, which the server
   * adds them to in the background, and `pending` are still searched exactly.
   */
  overlay: {
    inserts: number;
    deletes: number;
    indexed?: number;
    pending?: number;
    overBudget?: boolean;
  };
  skipped: { malformed: number; wrongDimension: number; zeroNorm: number };
  /** `residency`: `heap` (built in this process) or `mmap` (read in place from the file). */
  memory: { segmentBytes: number; hnswBytes: number; residency: string };
  /** Null for an index that is searched exactly. */
  hnsw: {
    m: number;
    efConstruction: number;
    efSearch: number;
    nodes: number;
    layers: number;
  } | null;
  exactThreshold: number;
  /** The index file of a persistent store; `opened`: read from it, not built. */
  files?: { bytes: number; opened: boolean };
  /** `carried`: the graph was carried over from the previous generation. */
  lastBuild?: { at: string; ms: number; rows: number; carried?: boolean };
  /** The embedding worker, for an index that computes its vectors. */
  embedding?: EmbeddingStatus;
};

/** `GET /api/v1/datasets/{ds}/indexes/vector`. */
export type VectorStatus = {
  budgetBytes: number;
  usedBytes: number;
  generation: string;
  indexes: VectorIndexStatus[];
  /** Predicates packed without an index (on their first search). */
  predicates: {
    predicate: string;
    bytes: number;
    malformed: number;
    dimensions: { dimension: number; vectors: number }[];
  }[];
};

/** `POST /api/v1/datasets/{ds}/indexes/vector/{name}/recall`: recall@k of the graph against the exact search. */
export type VectorRecall = {
  k: number;
  samples: number;
  ef: number;
  /** 0–1. */
  recall: number;
  /** Mean milliseconds per search. */
  hnswMs: number;
  exactMs: number;
};

const vectorPath = (ds: string, name?: string) =>
  `/api/v1/datasets/${enc(ds)}/indexes/vector${name == null ? '' : `/${enc(name)}`}`;

/**
 * The vector indexes and packed predicates of a dataset. Servers that predate vector
 * indexes answer 404.
 */
export const vectorStatus = (ds: string, signal?: AbortSignal, retry?: PollRetry) =>
  json<VectorStatus>(vectorPath(ds), { signal, retry, cache: 'no-store' });

/** A vector index the caller can project, with the layouts open to it. */
export type ProjectableIndex = {
  name: string;
  predicate: string;
  dimension: number;
  metric: VectorMetric;
  methods: ('pca' | 'neighbours')[];
};

/**
 * The vector indexes the caller can map. `limited` says that the caller reads part of the
 * dataset, so its maps hold the vectors it may read and use PCA alone.
 */
export const vectorProjections = (ds: string, signal?: AbortSignal) =>
  json<{ limited: boolean; indexes: ProjectableIndex[] }>(
    `/api/v1/datasets/${enc(ds)}/indexes/vector-projections`,
    {
      ...workspaceRead(signal),
      cache: 'no-store',
    },
  );

/** Create or replace an index. Its build is the returned task, and `409` means another index has the predicate. */
export const putVectorIndex = (ds: string, name: string, config: VectorIndexConfig) =>
  json<{ index: VectorIndexStatus; task: Task }>(vectorPath(ds, name), {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(config),
  });

/** Drop an index and its files. */
export const dropVectorIndex = (ds: string, name: string) =>
  json<unknown>(vectorPath(ds, name), { method: 'DELETE' });

/** Build an index again from RDF. */
export const rebuildVectorIndex = (ds: string, name: string) =>
  json<Task>(`${vectorPath(ds, name)}/rebuild`, { method: 'POST' });

/** Embed every selected text of an index again (after its model changed). */
export const reembedVectorIndex = (ds: string, name: string) =>
  json<VectorIndexStatus>(`${vectorPath(ds, name)}/reembed`, {
    method: 'POST',
  });

/** Measure recall@k against the exact search, with stored vectors as the queries. */
export function vectorRecall(
  ds: string,
  name: string,
  opts: { samples?: number; k?: number; ef?: number } = {},
  signal?: AbortSignal,
) {
  const p = new URLSearchParams();
  if (opts.samples != null) p.set('samples', String(opts.samples));
  if (opts.k != null) p.set('k', String(opts.k));
  if (opts.ef != null) p.set('ef', String(opts.ef));
  const q = p.toString();
  return json<VectorRecall>(`${vectorPath(ds, name)}/recall${q ? `?${q}` : ''}`, {
    method: 'POST',
    signal,
  });
}

/** `POST /api/v1/datasets/{ds}/indexes/vector/{name}/projection`: compute a projection, or start its task. */
export async function computeProjection(
  ds: string,
  index: string,
  method: 'pca' | 'neighbours',
  opts: { seed?: number; iterations?: number; signal?: AbortSignal } = {},
): Promise<{ task: Task } | { head: Record<string, unknown> }> {
  const body: Record<string, number> = {};
  if (opts.seed != null) body.seed = opts.seed;
  if (opts.iterations != null) body.iterations = opts.iterations;
  const res = await request(
    `/api/v1/datasets/${enc(ds)}/indexes/vector/${enc(index)}/projection?method=${method}`,
    {
      ...jsonBody(body),
      signal: opts.signal,
    },
  );
  const j = await res.json();
  return res.status === 202 ? { task: j as Task } : { head: j };
}

/**
 * `GET /api/v1/datasets/{ds}/indexes/vector/{name}/projection` in the binary points format: the kept projection,
 * in a region and coloured by a predicate when given.
 */
export async function vectorProjection(
  ds: string,
  index: string,
  opts: {
    method?: 'pca' | 'neighbours';
    bbox?: [number, number, number, number];
    limit?: number;
    colour?: string;
    signal?: AbortSignal;
  } = {},
): Promise<Projection> {
  const p = new URLSearchParams();
  if (opts.method) p.set('method', opts.method);
  if (opts.bbox) p.set('bbox', opts.bbox.join(','));
  if (opts.limit != null) p.set('limit', String(opts.limit));
  if (opts.colour) p.set('colour', opts.colour);
  const q = p.size ? `?${p}` : '';
  const res = await request(
    `/api/v1/datasets/${enc(ds)}/indexes/vector/${enc(index)}/projection${q}`,
    {
      headers: { Accept: 'application/x-sparkles-points' },
      signal: opts.signal,
    },
  );
  return parsePoints(await res.arrayBuffer());
}
